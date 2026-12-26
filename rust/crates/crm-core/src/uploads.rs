//! Загрузка файла к записи: POST /api/attachments/:entity_type/:entity_id.
//! Здесь решения по снимку базы,
//! имя и тип файла, строка attachments и событие. Тело, пересохранение картинки и
//! запись на диск ведёт today-crm-server.
use crate::{
    access::{
        Policy, Record, Trash,
        catalog::{CONTACTS_EDIT, DEALS_EDIT, FILES_UPLOAD},
        route::{Declaration, Denial},
    },
    auth::{self, JsonResponse, Principal},
    response::{error, forbidden},
};
use http::{HeaderMap, Method};
use rusqlite::{Connection, Result, params};

pub const NOT_FOUND: &str = "Запись не найдена";
pub const EMPTY: &str = "Выберите непустой файл";
pub const BAD_NAME: &str = "Неверное имя файла";
pub const BAD_IMAGE: &str = "Картинка повреждена или слишком большая";
/// express.raw({ limit: '15mb' }).
pub const LIMIT: usize = 15 * 1024 * 1024;

/// Адрес загрузки: тип записи и номер. Не номер — такой записи нет.
pub fn route(path: &str) -> Option<(String, Option<i64>)> {
    let rest = path.strip_prefix("/api/attachments/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let (kind, id) = rest.split_once('/')?;
    if kind.is_empty() || id.is_empty() || id.contains('/') {
        return None;
    }
    let (kind, id) = (crate::media::decoded(kind)?, crate::media::decoded(id)?);
    // int(): Number.isSafeInteger и больше нуля, иначе null — запись «не найдена».
    Some((kind, crate::query::positive(&id)))
}

/// need('files.upload'): вход и право до приёма тела, как в Express.
pub fn admit(
    db: &Connection,
    headers: &HeaderMap,
    path: &str,
    ip: &str,
) -> Result<std::result::Result<Principal, JsonResponse>> {
    let principal = match auth::authenticate(db, headers, path, ip, auth::Route::SignedIn)?.outcome
    {
        Ok(p) => p,
        Err(r) => return Ok(Err(r)),
    };
    let policy = Policy::load(db, &principal)?;
    let route = Declaration::need(&[FILES_UPLOAD]).with_handler(());
    Ok(
        match route.authorize(&Method::POST, policy.as_ref(), None)? {
            Ok(()) => Ok(principal),
            Err(Denial::BrowserOnly) => Err(error(403, auth::manage::BROWSER)),
            Err(_) => Err(forbidden()),
        },
    )
}

/// Проверки обработчика после приёма тела: невидимая запись — как несуществующая (404),
/// право править запись — после видимости (403).
pub fn check(
    db: &Connection,
    principal: &Principal,
    kind: &str,
    id: Option<i64>,
) -> Result<std::result::Result<Author, JsonResponse>> {
    let p = Policy::load(db, principal)?.ok_or(rusqlite::Error::InvalidQuery)?;
    let record = match kind {
        "deal" => Record::Deal,
        "contact" => Record::Contact,
        "company" => Record::Company,
        _ => return Ok(Err(error(404, NOT_FOUND))),
    };
    let Some(id) = id else {
        return Ok(Err(error(404, NOT_FOUND)));
    };
    if !p.visible(record, id, Trash::Live)? {
        return Ok(Err(error(404, NOT_FOUND)));
    }
    let right = if record == Record::Deal {
        DEALS_EDIT
    } else {
        CONTACTS_EDIT
    };
    if !p.can(right) {
        return Ok(Err(forbidden()));
    }
    Ok(Ok(Author {
        kind: kind.to_owned(),
        id,
        user: p.me(),
        via: p.via(),
    }))
}

/// Кто и к какой записи прикрепляет файл. via — вид ключа, у браузера его нет.
pub struct Author {
    kind: String,
    id: i64,
    pub user: i64,
    via: Option<&'static str>,
}

pub struct Stored<'a> {
    pub author: &'a Author,
    pub filename: &'a str,
    pub mime: &'a str,
    pub size: usize,
    pub stored: &'a str,
}

/// insertAttachment и событие «Прикреплён файл».
pub fn insert(db: &Connection, s: &Stored<'_>) -> Result<i64> {
    let a = s.author;
    db.prepare_cached(
        "INSERT INTO attachments (entity_type,entity_id,user_id,filename,mime_type,byte_size,stored_name) VALUES (?,?,?,?,?,?,?)",
    )?
    .execute(params![a.kind, a.id, a.user, s.filename, s.mime, s.size as i64, s.stored])?;
    let file = db.last_insert_rowid();
    let text = format!("Прикреплён файл «{}»", s.filename);
    if a.kind == "deal" {
        db.prepare_cached("INSERT INTO activity (deal_id,user_id,event,via) VALUES (?,?,?,?)")?
            .execute(params![a.id, a.user, text, a.via])?;
    } else {
        db.prepare_cached(
            "INSERT INTO entity_activity (entity_type,entity_id,user_id,event,via) VALUES (?,?,?,?,?)",
        )?
        .execute(params![a.kind, a.id, a.user, text, a.via])?;
    }
    Ok(file)
}

// Строка заголовка в Node: байты как latin1, повторы через «, ».
pub fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    let mut values = headers.get_all(name).iter().peekable();
    values.peek()?;
    Some(
        values
            .map(|v| {
                v.as_bytes()
                    .iter()
                    .map(|&b| char::from(b))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join(", "),
    )
}

fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// decodeURIComponent: %XX — байты UTF-8, всё остальное как есть. Битая последовательность — URIError.
pub fn decode_uri_component(s: &str) -> Option<String> {
    let chars: Vec<char> = s.chars().collect();
    let hex = |i: usize| -> Option<u8> {
        if chars.get(i)? != &'%' {
            return None;
        }
        let h = chars.get(i + 1)?.to_digit(16)?;
        let l = chars.get(i + 2)?.to_digit(16)?;
        Some((h * 16 + l) as u8)
    };
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '%' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let b = hex(i)?;
        i += 3;
        if b < 0x80 {
            out.push(char::from(b));
            continue;
        }
        let n = match b {
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf7 => 4,
            _ => return None,
        };
        let mut bytes = vec![b];
        for _ in 1..n {
            let c = hex(i)?;
            if c & 0xc0 != 0x80 {
                return None;
            }
            bytes.push(c);
            i += 3;
        }
        // Лишняя длина, суррогаты и больше U+10FFFF — тоже URIError.
        out.push_str(std::str::from_utf8(&bytes).ok()?);
    }
    Some(out)
}

/// uploadName: последняя часть пути без управляющих символов, до 255 знаков.
pub fn upload_name(raw: Option<&str>) -> Option<String> {
    let name = decode_uri_component(raw.unwrap_or_default())?;
    let last = name.rsplit(['\\', '/']).next().unwrap_or_default();
    let clean: String = last
        .chars()
        .filter(|c| !matches!(*c, '\0'..='\x1f' | '\x7f'))
        .collect();
    let name = clean.trim_matches(crate::space);
    (!name.is_empty() && utf16_len(name) <= 255).then(|| name.to_owned())
}

/// value(req.get('x-file-type'), 120) и cleanUpload для не картинки: опасный тип — octet-stream.
pub fn plain_mime(hint: Option<&str>) -> String {
    let hint = hint.unwrap_or_default().trim_matches(crate::space);
    // Строка заголовка — знаки до U+00FF, срез по 120 знаков без суррогатов.
    let mime: String = hint.chars().take(120).collect();
    let mime = if mime.is_empty() {
        "application/octet-stream".to_owned()
    } else {
        mime
    };
    let lower = mime.to_ascii_lowercase();
    if lower.starts_with("image/")
        || lower.contains("html")
        || lower.contains("xml")
        || lower.contains("javascript")
    {
        return "application/octet-stream".into();
    }
    mime
}

/// Ответ 201: { id, filename, byte_size }.
pub fn created(id: i64, filename: &str, size: usize) -> JsonResponse {
    // Порядок полей — как в res.json Express.
    let name = serde_json::to_string(filename).unwrap_or_default();
    JsonResponse::new(
        201,
        format!(r#"{{"id":{id},"filename":{name},"byte_size":{size}}}"#),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_like_node() {
        assert_eq!(upload_name(Some("a%2Fb%5Cc.txt")).as_deref(), Some("c.txt"));
        assert_eq!(
            upload_name(Some("%D1%84%D0%B0%D0%B9%D0%BB.pdf")).as_deref(),
            Some("файл.pdf")
        );
        assert_eq!(upload_name(Some("%E0%A4%A")), None);
        assert_eq!(upload_name(Some("%ED%A0%80")), None);
        assert_eq!(upload_name(Some("%C0%AF")), None);
        assert_eq!(
            upload_name(Some(" \u{feff}x\u{85} ")).as_deref(),
            Some("x\u{85}")
        );
        assert_eq!(upload_name(Some("dir/")), None);
        assert_eq!(upload_name(None), None);
        assert_eq!(upload_name(Some(&"я".repeat(256))), None);
        assert_eq!(upload_name(Some("a\u{1}b")).as_deref(), Some("ab"));
        assert_eq!(plain_mime(Some(" Image/PNG ")), "application/octet-stream");
        assert_eq!(plain_mime(Some("text/HTML")), "application/octet-stream");
        assert_eq!(plain_mime(Some("application/pdf")), "application/pdf");
        assert_eq!(plain_mime(None), "application/octet-stream");
        assert_eq!(
            route("/api/attachments/deal/012/"),
            Some(("deal".into(), Some(12)))
        );
        assert_eq!(
            route("/api/attachments/deal/0"),
            Some(("deal".into(), None))
        );
        assert_eq!(
            route("/api/attachments/deal/99999999999999999999"),
            Some(("deal".into(), None))
        );
        assert_eq!(
            route("/api/attachments/de%61l/abc"),
            Some(("deal".into(), None))
        );
        assert_eq!(route("/api/attachments/deal"), None);
    }
}
