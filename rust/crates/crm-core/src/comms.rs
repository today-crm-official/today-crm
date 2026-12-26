//! Звонки и сообщения подключений (мостик к телефонии и мессенджерам).
//! Приём событий мостика — bridge.rs, привязка к сделке — resolve.rs, автоответ — autoreply.rs.
//! Почта: mail.rs (письма мостика) и mail_files.rs (их вложения).
//! Рассылки по перепискам — comms/mailings.rs.
pub mod autoreply;
pub mod bridge;
pub(crate) mod mail;
pub mod mail_files;
pub mod mailings;
mod resolve;
pub use bridge::Bridge;

use crate::{space, sql::duplicates::phone as phone_key};
use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, Result};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

// HMAC-SHA256 (RFC 2104) без отдельного крейта: ключ разговора и подпись вебхука.
pub fn hmac_sha256(secret: &[u8], message: &[u8]) -> [u8; 32] {
    let mut key = [0u8; 64];
    if secret.len() > 64 {
        key[..32].copy_from_slice(&Sha256::digest(secret));
    } else {
        key[..secret.len()].copy_from_slice(secret);
    }
    let pad = |byte: u8| key.map(|k| k ^ byte);
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(message)
        .finalize();
    Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize()
        .into()
}

// peerPhones: телефоны собеседника. У telegram и email без «+» номера нет;
// суффикс мостика WhatsApp («79161234567@c.us») к номеру не относится.
pub(crate) fn peer_phones(channel: Option<&str>, peer: &str) -> Vec<String> {
    static SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"@[A-Za-z0-9_.-]+$").unwrap());
    let text = peer.trim_matches(space);
    if text.is_empty() || (matches!(channel, Some("telegram" | "email")) && !text.starts_with('+'))
    {
        return Vec::new();
    }
    SUFFIX
        .replace(text, "")
        .split([',', ';', '/', '\n'])
        .filter_map(phone_key)
        .collect()
}

// peerKeyOf: ключ собеседника заявки (inbox_leads.peer_key).
pub(crate) fn peer_key(
    link: i64,
    channel: Option<&str>,
    peer: &str,
    contact: Option<i64>,
) -> String {
    let handle = peer.trim_matches(space);
    match peer_phones(channel, peer).first() {
        Some(p) => format!("phone:{p}"),
        None if !handle.is_empty() => format!("{link}:{}:{handle}", channel.unwrap_or("")),
        None => format!(
            "contact:{}",
            contact.map_or_else(|| "null".into(), |c| c.to_string())
        ),
    }
}

// threadKey: непрозрачный ключ разговора «подключение, канал, собеседник».
// Секрет хранится в app_settings; нет секрета — нет ключа.
pub(crate) fn thread_key(
    db: &Connection,
    link: i64,
    channel: Option<&str>,
    peer: &str,
) -> Result<Option<String>> {
    let Some(channel) = channel.filter(|c| !c.is_empty()) else {
        return Ok(None);
    };
    if peer.is_empty() {
        return Ok(None);
    }
    let secret: Option<String> = db
        .prepare_cached("SELECT value FROM app_settings WHERE key='comms_thread_secret'")?
        .query_row([], |r| r.get(0))
        .optional()?;
    let Some(secret) = secret.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let identity = match peer_phones(Some(channel), peer).first() {
        Some(p) => format!("phone:{p}"),
        None => peer.trim_matches(space).to_owned(),
    };
    let mac = hmac_sha256(
        secret.as_bytes(),
        format!("{link}\n{channel}\n{identity}").as_bytes(),
    );
    Ok(Some(BASE64_URL_SAFE_NO_PAD.encode(mac)[..22].to_owned()))
}

// Коды каналов строками или { code, title, status }.
pub(crate) fn channels_of(raw: &str) -> Vec<Map<String, Value>> {
    let Ok(Value::Array(list)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    list.into_iter()
        .filter_map(|item| {
            let item = match item {
                Value::String(code) => {
                    let mut m = Map::new();
                    m.insert("code".into(), Value::String(code.clone()));
                    m.insert("title".into(), Value::String(code));
                    m
                }
                Value::Object(m) => m,
                _ => return None,
            };
            let code = item
                .get("code")?
                .as_str()
                .filter(|c| !c.is_empty())?
                .to_owned();
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .map_or_else(|| code.clone(), str::to_owned);
            let mut out = Map::new();
            out.insert("code".into(), code.into());
            out.insert("title".into(), title.into());
            let status = item
                .get("status")
                .filter(|s| crate::comms::bridge::truthy(s));
            if let (Some(status), Some(at)) =
                (status, item.get("status_at").filter(|v| v.is_string()))
            {
                out.insert("status".into(), status.clone());
                out.insert("status_at".into(), at.clone());
            }
            Some(out)
        })
        .collect()
}

// Коды каналов подключения: строки или { code }.
pub(crate) fn link_channels(raw: Option<&str>) -> Vec<String> {
    let Some(Value::Array(list)) = raw.and_then(|r| serde_json::from_str(r).ok()) else {
        return Vec::new();
    };
    list.into_iter()
        .filter_map(|item| match item {
            Value::String(s) => Some(s),
            Value::Object(mut m) => match m.remove("code") {
                Some(Value::String(s)) => Some(s),
                _ => None,
            },
            _ => None,
        })
        .filter(|s| !s.is_empty())
        .collect()
}

pub(crate) const DAILY_LIMIT: &str =
    "Дневной лимит сообщений аккаунта исчерпан. Он обновится в 00:00 по Москве.";

// Дневной предел: день — по Москве, расход считается и без предела.
// Отказ — 429, вызывающий откатывает свою запись.
pub(crate) fn reserve(
    db: &Connection,
    link: i64,
    count: i64,
    at_ms: i64,
) -> std::result::Result<(), bridge::Stop> {
    let at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(at_ms)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let sql = "INSERT INTO messenger_daily (integration_id,day,sent)
    SELECT id,date(@at,'+3 hours'),@count FROM integration_links
    WHERE id=@id AND kind='messaging' AND (daily_limit IS NULL OR @count<=daily_limit)
    ON CONFLICT(integration_id,day) DO UPDATE SET sent=sent+excluded.sent
    WHERE NOT EXISTS (SELECT 1 FROM integration_links WHERE id=@id AND daily_limit<sent+excluded.sent)";
    let changed = db
        .prepare_cached(sql)?
        .execute(rusqlite::named_params! {"@id": link, "@count": count, "@at": at})?;
    if changed == 0 {
        return Err(bridge::Stop::refuse(429, DAILY_LIMIT));
    }
    Ok(())
}

// Событие только вебхуку подключения. Триггер базы
// раскладывает событие по всем подписанным адресам, лишние доставки удаляем.
pub(crate) fn enqueue(db: &Connection, kind: &str, payload: &Value, endpoint: i64) -> Result<i64> {
    db.prepare_cached("INSERT INTO webhook_events (event_type,payload_json) VALUES (?,?)")?
        .execute((kind, crate::response::stringify(payload)))?;
    let event = db.last_insert_rowid();
    db.prepare_cached(
        "DELETE FROM webhook_deliveries WHERE id IN (SELECT d.id FROM webhook_endpoints w
  CROSS JOIN webhook_deliveries d ON d.endpoint_id=w.id AND d.event_id=@event WHERE w.id<>@endpoint)",
    )?
    .execute(rusqlite::named_params! {"@event": event, "@endpoint": endpoint})?;
    Ok(event)
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

// Демо только читает: звонки, отправка и автоответы выключены.
pub(crate) fn public_demo() -> bool {
    std::env::var("VITE_PUBLIC_DEMO").as_deref() == Ok("1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daily_limit_takes_whole_batch_and_turns_at_moscow_midnight() {
        let db = Connection::open_in_memory().unwrap();
        crate::sql::register(&db, crate::sql::Mode::Main).unwrap();
        crate::schema::prepare(&db).unwrap();
        db.execute_batch(
            "INSERT INTO integration_links (id,name,kind,channels_json,daily_limit)
             VALUES (5,'Мессенджер','messaging','[\"telegram\"]',3)",
        )
        .unwrap();
        let ms = |text: &str| {
            chrono::DateTime::parse_from_rfc3339(text)
                .unwrap()
                .timestamp_millis()
        };
        let last = ms("2025-12-31T20:59:59.999Z");
        let midnight = ms("2025-12-31T21:00:00Z");
        assert!(reserve(&db, 5, 2, last).is_ok());
        assert!(
            reserve(&db, 5, 2, last).is_err(),
            "два не влезают — не берём ни одного"
        );
        assert!(reserve(&db, 5, 3, midnight).is_ok());
        db.execute_batch("SAVEPOINT s").unwrap();
        assert!(reserve(&db, 5, 1, last).is_ok());
        db.execute_batch("ROLLBACK TO s; RELEASE s").unwrap();
        let days = db
            .prepare("SELECT day,sent FROM messenger_daily WHERE integration_id=5 ORDER BY day")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<(String, i64)>>>()
            .unwrap();
        assert_eq!(
            days,
            [("2025-12-31".to_owned(), 2), ("2026-01-01".to_owned(), 3)]
        );
    }

    #[test]
    fn hmac_matches_rfc4231_case_two() {
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn peers_follow_thread_key_js() {
        assert_eq!(
            peer_phones(Some("whatsapp"), "79161234567@c.us"),
            ["79161234567"]
        );
        assert!(peer_phones(Some("telegram"), "ivan").is_empty());
        // адреса мостика Telegram: цифры в них — номер пользователя, а не телефон
        for channel in ["telegram_1234567", "tg_personal_12345"] {
            assert!(peer_phones(Some(channel), "tg@12345.1234567890").is_empty());
        }
        assert_eq!(
            peer_key(3, Some("tg_personal"), "tg@1.2", None),
            "3:tg_personal:tg@1.2"
        );
        assert_eq!(peer_key(3, None, " ", Some(9)), "contact:9");
        let list = channels_of(
            r#"["whatsapp",{"code":"tg","title":"","status":"online","status_at":"x"},{"code":5},7]"#,
        );
        assert_eq!(list.len(), 2);
        assert_eq!(
            serde_json::to_string(&list[1]).unwrap(),
            r#"{"code":"tg","title":"tg","status":"online","status_at":"x"}"#
        );
    }
}
