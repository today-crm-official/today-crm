//! Вложения письма от почтового мостика: POST /api/v1/messages/:id/files.
//! Здесь решения по базе: своё ли это письмо, есть ли у него
//! такой файл и строка вложения со ссылкой в письме. Тело, пересохранение картинки и
//! запись на диск ведёт today-crm-server (native/mail_files.rs).
use super::bridge::{comms_event, link_of};
use crate::{access::Policy, auth::JsonResponse, response::error};
use rusqlite::{Connection, OptionalExtension, Result, named_params, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub const NOT_FOUND: &str = "Письмо не найдено";
pub const EMPTY: &str = "Пустой файл";
pub const TOO_LARGE: &str = "Файл больше 15 МБ";
pub const BUSY: &str = "Сервер принимает другие большие файлы, повторите позже";
const IN_INBOX: &str = "Письмо во «Входящих»: файл ляжет в сделку только после принятия заявки";
const MAX_FILES: usize = 20;

// Письмо сделки в корзине не найдено: файлу некуда лечь.
const MAIL_ROW_SQL: &str =
    "SELECT c.deal_id,c.attachments_json,c.meta_json FROM deal_communications c
  LEFT JOIN deals d ON d.id=c.deal_id
  WHERE c.id=@id AND c.integration_id=@link AND c.kind='email' AND (c.deal_id IS NULL OR d.deleted_at IS NULL)";
const FILES_SQL: &str = "SELECT id,filename,byte_size,mime_type FROM attachments WHERE id IN (SELECT value FROM json_each(?))";
const RAW_FILE_SQL: &str = "UPDATE deal_communications
  SET meta_json=json_set(coalesce(meta_json,'{}'),'$.raw_files.' || json_quote(@key),CAST(@file AS INTEGER)) WHERE id=@id";
const LINK_FILE_SQL: &str = "UPDATE deal_communications SET attachments_json=json_insert(attachments_json,'$[#]',CAST(@file AS INTEGER))
  WHERE id=@id";

/// Адрес маршрута: номер письма. 0 — номер не число, такого письма нет.
pub fn route(path: &str) -> Option<i64> {
    let rest = path.strip_prefix("/api/v1/messages/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let id = rest.strip_suffix("/files")?;
    if id.contains('/') {
        return None;
    }
    crate::routes::id(id)
}

/// Подключение ключа до приёма тела: номер и почтовое ли оно.
pub(crate) fn admit(
    db: &Connection,
    p: &Policy<'_>,
    key: i64,
) -> Result<std::result::Result<Mailbox, JsonResponse>> {
    Ok(link_of(db, p, key)?.map(|link| Mailbox {
        id: link.id,
        mail: link.kind == "mail",
    }))
}

#[derive(Clone, Copy)]
pub struct Mailbox {
    pub(crate) id: i64,
    pub(crate) mail: bool,
}

/// Отпечаток сырого файла с именем: PNG и JPEG хранятся пересохранёнными, и повтор по
/// размеру не узнать.
pub fn raw_key(filename: &str, body: &[u8]) -> String {
    let digest = Sha256::new()
        .chain_update(filename)
        .chain_update([0])
        .chain_update(body)
        .finalize();
    format!("{digest:x}")
}

/// Файл, который прислал мостик.
#[derive(Clone)]
pub struct Raw {
    pub letter: i64,
    pub link: Mailbox,
    pub filename: String,
    pub key: String,
    pub size: usize,
}

pub enum Check {
    /// Файла ещё нет.
    New,
    /// Файл уже у письма. true — его отпечаток надо дописать (remember).
    Known(JsonResponse, Option<i64>),
    Refused(JsonResponse),
}

struct Letter {
    deal: Option<i64>,
    files: String,
    meta: Option<String>,
}

fn letter(db: &Connection, id: i64, link: Mailbox) -> Result<Option<Letter>> {
    if !link.mail || id <= 0 {
        return Ok(None);
    }
    db.prepare_cached(MAIL_ROW_SQL)?
        .query_row(named_params! {"@id": id, "@link": link.id}, |r| {
            Ok(Letter {
                deal: r.get(0)?,
                files: r.get(1)?,
                meta: r.get(2)?,
            })
        })
        .optional()
}

/// Письмо подключения: проверка до разбора файла.
pub fn find(db: &Connection, id: i64, link: Mailbox) -> Result<Option<JsonResponse>> {
    Ok(match letter(db, id, link)? {
        None => Some(error(404, NOT_FOUND)),
        Some(l) if l.deal.is_none() => Some(error(409, IN_INBOX)),
        Some(_) => None,
    })
}

/// Есть ли у письма этот файл и найдётся ли место новому.
pub fn check(db: &Connection, raw: &Raw) -> Result<Check> {
    let found = letter(db, raw.letter, raw.link)?;
    let Some(l) = found.filter(|l| l.deal.is_some()) else {
        return Ok(Check::Refused(error(404, NOT_FOUND)));
    };
    let prints = l
        .meta
        .and_then(|m| serde_json::from_str::<Value>(&m).ok())
        .and_then(|m| m["raw_files"].as_object().cloned())
        .unwrap_or_default();
    let files = db
        .prepare_cached(FILES_SQL)?
        .query_map([&l.files], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>>>()?;
    let known = |id: i64, size: i64, print| {
        let mut r = crate::uploads::created(id, &raw.filename, size as usize);
        r.status = 200;
        Ok(Check::Known(r, print))
    };
    if let Some(id) = prints.get(&raw.key).and_then(Value::as_i64) {
        // Файл с этим отпечатком могли удалить: тогда он ложится заново.
        if let Some(f) = files.iter().find(|f| f.0 == id) {
            return known(f.0, f.2, None);
        }
    } else {
        // Файл лёг до отпечатков: сверяем по имени и размеру, а у пересохранённой картинки —
        // только по имени, сырых байтов у неё уже нет.
        let printed = prints
            .values()
            .filter_map(Value::as_i64)
            .collect::<HashSet<_>>();
        let legacy = files.iter().find(|(id, name, size, mime)| {
            !printed.contains(id)
                && *name == raw.filename
                && (*size == raw.size as i64
                    || matches!(mime.as_deref(), Some("image/png" | "image/jpeg")))
        });
        if let Some(f) = legacy {
            return known(f.0, f.2, Some(f.0));
        }
    }
    let count = serde_json::from_str::<Vec<Value>>(&l.files).map_or(0, |list| list.len());
    if count >= MAX_FILES {
        return Ok(Check::Refused(error(
            400,
            &format!("У письма не больше {MAX_FILES} файлов"),
        )));
    }
    Ok(Check::New)
}

/// Дописать отпечаток файлу, который лёг до отпечатков.
pub fn remember(db: &Connection, raw: &Raw, file: i64) -> Result<()> {
    db.prepare_cached(RAW_FILE_SQL)?
        .execute(named_params! {"@id": raw.letter, "@key": raw.key, "@file": file})?;
    Ok(())
}

pub struct Stored<'a> {
    pub mime: &'a str,
    pub size: usize,
    pub name: &'a str,
}

/// Строка вложения, ссылка и отпечаток в письме. Пока файл чистился, письмо могло уйти
/// в корзину, а тот же файл — прийти другим запросом: проверяем ещё раз в транзакции.
/// false — файл на диске не нужен.
pub fn attach(db: &Connection, raw: &Raw, stored: &Stored<'_>) -> Result<(JsonResponse, bool)> {
    match check(db, raw)? {
        Check::Refused(r) => return Ok((r, false)),
        Check::Known(r, print) => {
            if let Some(file) = print {
                remember(db, raw, file)?;
            }
            return Ok((r, false));
        }
        Check::New => {}
    }
    let deal: i64 = db
        .prepare_cached("SELECT deal_id FROM deal_communications WHERE id=?")?
        .query_row([raw.letter], |r| r.get(0))?;
    db.prepare_cached(
        "INSERT INTO attachments (entity_type,entity_id,user_id,filename,mime_type,byte_size,stored_name) VALUES ('deal',?,NULL,?,?,?,?)",
    )?
    .execute(params![deal, raw.filename, stored.mime, stored.size as i64, stored.name])?;
    let file = db.last_insert_rowid();
    db.prepare_cached(LINK_FILE_SQL)?
        .execute(named_params! {"@id": raw.letter, "@file": file})?;
    remember(db, raw, file)?;
    let mut r = crate::uploads::created(file, &raw.filename, stored.size);
    r.comms = vec![comms_event("status", raw.letter, Some(deal), None, None)];
    Ok((r, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_takes_plain_numbers() {
        assert_eq!(route("/api/v1/messages/12/files"), Some(12));
        assert_eq!(route("/api/v1/messages/12/files/"), Some(12));
        assert_eq!(route("/api/v1/messages/abc/files"), Some(0));
        assert_eq!(route("/api/v1/messages/%31/files"), Some(1));
        assert_eq!(route("/api/v1/messages//files"), None);
        assert_eq!(route("/api/v1/messages/1/2/files"), None);
        assert_eq!(route("/api/v1/messages/1"), None);
        // sha256 от «a», нуля и «b».
        assert_eq!(raw_key("a", b"b"), format!("{:x}", Sha256::digest(b"a\0b")));
    }
}
