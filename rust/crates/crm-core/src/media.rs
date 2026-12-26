//! Файлы через API: вложения записей, запись звонка и вложения
//! сервиса, файл сообщения по подписанной ссылке.
//! Здесь только решение по снимку базы: что видно, что отдать
//! и с каким отказом. Сам файл, поток от сервиса и превью готовит today-crm-server.
use crate::{
    access::{Action, Decision, Media, Policy, Record},
    auth::JsonResponse,
    query::Query,
    response::error,
};
use rusqlite::{Connection, OptionalExtension, Result, types::Value as Sql};
use serde_json::Value;
use subtle::ConstantTimeEq;

pub const NOT_FOUND_FILE: &str = "Файл не найден";
pub const NOT_FOUND_RECORDING: &str = "Запись не найдена";
pub const NO_PREVIEW: &str = "Превью нет";
// Срок подписанной ссылки (FILE_LINK_SEC), как у записи в records/comms.rs.
const FILE_LINK_SEC: i64 = 3600;
// Просмотр и превью только у PNG и JPEG.
const VIEWABLE: [&str; 2] = ["image/png", "image/jpeg"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Upload {
    View,
    Preview,
    Download,
    // Файл сообщения для мостика по подписанной ссылке.
    Public,
    // Картинка своего скина: uploads/skins/<сотрудник>/<файл>.
    Skin,
}

#[derive(Debug)]
pub enum Plan {
    Reply(JsonResponse),
    // Файл из папки загрузок: stored — имя в папке.
    Upload {
        kind: Upload,
        stored: String,
        mime: String,
        filename: String,
    },
    // Адрес записи у сервиса или demo:<файл>; user — чьё место потока.
    Recording {
        url: String,
        user: i64,
    },
    // Вложение сервиса: адрес, тип в нижнем регистре и имя, сохранённые при приёме.
    File {
        url: String,
        mime: String,
        name: String,
        user: i64,
    },
    // Превью фото: номер строки ленты и номер файла для имени на диске.
    Preview {
        url: String,
        id: i64,
        n: usize,
    },
}

// decodeURIComponent параметра Express. None — битая последовательность.
pub(crate) fn decoded(part: &str) -> Option<String> {
    if part.split('%').skip(1).any(|s| {
        !s.get(..2)
            .is_some_and(|x| x.bytes().all(|c| c.is_ascii_hexdigit()))
    }) {
        return None;
    }
    percent_encoding::percent_decode_str(part)
        .decode_utf8()
        .ok()
        .map(Into::into)
}

// FILE_NUMBER: «0» или номер без ведущих нулей, до трёх цифр.
fn file_number(part: &str) -> Option<usize> {
    let ok = part == "0"
        || (!part.is_empty()
            && part.len() <= 3
            && !part.starts_with('0')
            && part.bytes().all(|b| b.is_ascii_digit()));
    ok.then(|| part.parse().ok()).flatten()
}

pub fn plan(
    db: &Connection,
    policy: Option<&Policy<'_>>,
    path: &str,
    query: &Query,
    now: i64,
) -> Result<Plan> {
    let path = path.strip_prefix("/api/").unwrap_or(path);
    let path = path.strip_suffix('/').unwrap_or(path);
    let parts = path.split('/').collect::<Vec<_>>();
    if let ["public", "comms-files", raw] = parts.as_slice() {
        let raw = decoded(raw).ok_or(rusqlite::Error::InvalidQuery)?;
        return signed(db, &raw, query, now);
    }
    let p = policy.ok_or(rusqlite::Error::InvalidQuery)?;
    let id = |n: &str| crate::routes::id(n).unwrap_or_default();
    match parts.as_slice() {
        ["me", "custom-skin", "files", raw] => {
            let name = decoded(raw).ok_or(rusqlite::Error::InvalidQuery)?;
            Ok(match crate::skins::file(db, p.me(), &name)? {
                crate::skins::File::Found(file) => Plan::Upload {
                    kind: Upload::Skin,
                    stored: format!("skins/{}/{file}", p.me()),
                    mime: if crate::skins::image_name(&name) {
                        "image/png"
                    } else {
                        "image/jpeg"
                    }
                    .into(),
                    filename: String::new(),
                },
                crate::skins::File::Missing => Plan::Reply(error(404, NOT_FOUND_FILE)),
            })
        }
        ["attachments", n, action] => attachment(db, p, id(n), action),
        ["communications", n, "recording"] => {
            let Some(row) = row(db, id(n))? else {
                return Ok(Plan::Reply(error(404, NOT_FOUND_RECORDING)));
            };
            let url = match &row.recording {
                Sql::Null => None,
                Sql::Text(s) if s.is_empty() => None,
                Sql::Text(s) => Some(s.clone()),
                // Адрес пишет только приём событий, и всегда строкой.
                _ => None,
            };
            match url {
                Some(url) if p.see_media(Media::Recording, row.deal, row.lead)? => {
                    Ok(Plan::Recording { url, user: p.me() })
                }
                _ => Ok(Plan::Reply(error(404, NOT_FOUND_RECORDING))),
            }
        }
        ["communications", n, "files", k, rest @ ..] => {
            let k = decoded(k).ok_or(rusqlite::Error::InvalidQuery)?;
            let found = match (row(db, id(n))?, file_number(&k)) {
                (Some(row), Some(k)) => Some((row, k)),
                _ => None,
            };
            let Some((row, k)) = found else {
                return Ok(Plan::Reply(error(404, NOT_FOUND_FILE)));
            };
            let file = parse_list(&row.files).into_iter().nth(k);
            let url = match file.as_ref().and_then(|f| f.as_object()?.get("url")) {
                Some(Value::String(s)) if !s.is_empty() => s.clone(),
                _ => return Ok(Plan::Reply(error(404, NOT_FOUND_FILE))),
            };
            if !p.see_media(Media::File, row.deal, row.lead)? {
                return Ok(Plan::Reply(error(404, NOT_FOUND_FILE)));
            }
            let text = |key| {
                file.as_ref()
                    .and_then(|f| f.get(key)?.as_str())
                    .unwrap_or_default()
                    .to_owned()
            };
            let mime = text("mime").to_lowercase();
            if rest == ["preview"] {
                if !matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/jpg") {
                    return Ok(Plan::Reply(error(404, NO_PREVIEW)));
                }
                return Ok(Plan::Preview {
                    url,
                    id: row.id,
                    n: k,
                });
            }
            Ok(Plan::File {
                url,
                mime,
                name: text("name"),
                user: p.me(),
            })
        }
        _ => Err(rusqlite::Error::InvalidQuery),
    }
}

// shownFile: запись файла видна, роль видит файлы; скачивание — ещё и право выгрузки.
fn attachment(db: &Connection, p: &Policy<'_>, id: i64, action: &str) -> Result<Plan> {
    let kind = match action {
        "view" => Upload::View,
        "preview" => Upload::Preview,
        _ => Upload::Download,
    };
    let action = if kind == Upload::Download {
        Action::Download
    } else {
        Action::Read
    };
    match p.decide(Record::Attachment, id, action)? {
        Decision::Allowed => (),
        Decision::NotVisible => return Ok(Plan::Reply(error(404, NOT_FOUND_FILE))),
        Decision::Forbidden => return Ok(Plan::Reply(crate::response::forbidden())),
    }
    let (mime, filename, stored): (String, String, String) = db
        .prepare_cached("SELECT mime_type,filename,stored_name FROM attachments WHERE id=?")?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    if kind != Upload::Download && !VIEWABLE.contains(&mime.as_str()) {
        return Ok(Plan::Reply(error(415, "Это не картинка для просмотра")));
    }
    Ok(Plan::Upload {
        kind,
        stored,
        mime,
        filename,
    })
}

struct Row {
    id: i64,
    deal: Option<i64>,
    lead: Option<i64>,
    recording: Sql,
    files: String,
}

// ROW_SQL: строка ленты по первичному ключу.
fn row(db: &Connection, id: i64) -> Result<Option<Row>> {
    if id <= 0 {
        return Ok(None);
    }
    db.prepare_cached(
        "SELECT id,deal_id,inbox_lead_id,recording_url,external_files_json FROM deal_communications WHERE id=?",
    )?
    .query_row([id], |r| {
        Ok(Row {
            id: r.get(0)?,
            deal: r.get::<_, Option<i64>>(1)?.filter(|&n| n != 0),
            lead: r.get::<_, Option<i64>>(2)?.filter(|&n| n != 0),
            recording: r.get(3)?,
            files: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
        })
    })
    .optional()
}

// parseJsonList: не список или испорченный JSON — пустой список.
fn parse_list(raw: &str) -> Vec<Value> {
    match serde_json::from_str(raw) {
        Ok(Value::Array(list)) => list,
        _ => Vec::new(),
    }
}

// Номер сообщения и подпись ссылки.
fn number(s: &str) -> Option<i64> {
    let ok =
        (1..=16).contains(&s.len()) && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit());
    ok.then(|| s.parse().ok()).flatten()
}

// signedFile: подпись верна, срок не вышел и не дальше часа, файл среди файлов исходящего
// сообщения и вложение его сделки. Любая неудача — 404 без подсказки, что не так.
fn signed(db: &Connection, raw: &str, q: &Query, now: i64) -> Result<Plan> {
    let missing = || Ok(Plan::Reply(error(404, NOT_FOUND_FILE)));
    let (m, exp, sig) = (q.single("m"), q.single("exp"), q.single("sig"));
    let (Some(file), Some(message), Some(until)) = (number(raw), number(m), number(exp)) else {
        return missing();
    };
    if sig.len() != 64 || !sig.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return missing();
    }
    if until < now || until > now + FILE_LINK_SEC {
        return missing();
    }
    // Секрета ещё нет: ни одной ссылки не подписано.
    let Some(secret) = db
        .prepare_cached("SELECT value FROM app_settings WHERE key='comms_file_secret'")?
        .query_row([], |r| r.get::<_, Option<String>>(0))
        .optional()?
        .flatten()
    else {
        return missing();
    };
    let expected =
        crate::comms::hmac_sha256(secret.as_bytes(), format!("{m}.{raw}.{exp}").as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
    if !bool::from(expected.as_bytes().ct_eq(sig.as_bytes())) {
        return missing();
    }
    let found = db
        .prepare_cached(
            "SELECT deal_id,kind,direction,attachments_json FROM deal_communications WHERE id=?",
        )?
        .query_row([message], |r| {
            Ok((
                r.get::<_, Option<i64>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })
        .optional()?;
    let Some((Some(deal), kind, direction, files)) = found else {
        return missing();
    };
    // includes сравнивает числа: 5 и 5.0 совпадают, строка «5» — нет.
    let listed = parse_list(files.as_deref().unwrap_or_default())
        .iter()
        .any(|v| v.as_f64() == Some(file as f64));
    if deal == 0
        || !matches!(kind.as_str(), "message" | "email")
        || direction != "outgoing"
        || !listed
    {
        return missing();
    }
    let stored = db
        .prepare_cached(
            "SELECT filename,mime_type,stored_name FROM attachments WHERE id=? AND entity_type='deal' AND entity_id=?",
        )?
        .query_row([file, deal], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((filename, mime, stored)) = stored else {
        return missing();
    };
    // Тип без «/» или со знаками вне ASCII в заголовок не годится.
    let good = mime.contains('/') && mime.bytes().all(|b| (0x20..0x7f).contains(&b));
    let mime = if mime.is_empty() || good {
        mime
    } else {
        "application/octet-stream".into()
    };
    Ok(Plan::Upload {
        kind: Upload::Public,
        stored,
        mime,
        filename,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_follow_node_patterns() {
        assert_eq!(file_number("0"), Some(0));
        assert_eq!(file_number("999"), Some(999));
        for bad in ["", "00", "01", "1000", "-1", "1e2", "preview"] {
            assert_eq!(file_number(bad), None, "{bad}");
        }
        assert_eq!(number("1234567890123456"), Some(1_234_567_890_123_456));
        for bad in ["", "0", "012", "12345678901234567", "1.0"] {
            assert_eq!(number(bad), None, "{bad}");
        }
        assert_eq!(decoded("%31"), Some("1".into()));
        assert_eq!(decoded("%3"), None);
    }
}
