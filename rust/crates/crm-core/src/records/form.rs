//! Форма заявки с сайта: /api/public/forms/:token.
//! GET отдаёт название формы и подписанную отметку
//! времени, POST заводит заявку во «Входящих».
//! Пока загрузка таблицы держит базу, заявку принимает файл входного сервера
//! (crm-server/src/leads.rs), после загрузки она проходит те же проверки (replay).
use super::values::{js, value};
use crate::{
    auth::JsonResponse,
    comms::{bridge::truthy, hmac_sha256, now_ms},
    response::{error, ok},
};
use rusqlite::{Connection, OptionalExtension, Result, params};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

const NOT_FOUND: &str = "Форма не найдена";
// 300 заявок в час на форму — не отказ, а пометка «Под подозрением».
const HOUR_LIMIT: i64 = 300;
// Предел частоты: 20 отправок в минуту с адреса на форму.
const PER_MINUTE: usize = 20;
const MINUTE_MS: i64 = 60_000;

// Отправки по «адрес:форма» за последнюю минуту.
static RATES: LazyLock<Mutex<HashMap<String, Vec<i64>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Секрет подписи форм. Его ставит подготовка базы при запуске.
pub(crate) fn create_secret(db: &Connection) -> Result<()> {
    let fresh = crate::auth::manage::hex(&crate::auth::manage::random::<32>()?);
    db.execute(
        "INSERT INTO app_settings (key,value) VALUES ('form_secret',?)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value WHERE coalesce(value,'')=''",
        [fresh],
    )?;
    Ok(())
}

fn secret(db: &Connection) -> Result<String> {
    db.query_row(
        "SELECT value FROM app_settings WHERE key='form_secret'",
        [],
        |r| r.get(0),
    )
}

fn sign(secret: &str, token: &str, ts: &str) -> String {
    let mac = hmac_sha256(secret.as_bytes(), format!("{token}.{ts}").as_bytes());
    crate::auth::manage::hex(&mac)[..32].to_owned()
}

/// GET: название и отметка «время.подпись».
pub(crate) fn read(db: &Connection, token: &str) -> Result<JsonResponse> {
    let title = db
        .query_row(
            "SELECT title FROM lead_forms WHERE token=? AND active=1",
            [token],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?;
    let Some(title) = title else {
        return Ok(error(404, NOT_FOUND));
    };
    let secret = secret(db)?;
    let ts = now_ms().to_string();
    let stamp = format!("{ts}.{}", sign(&secret, token, &ts));
    Ok(ok(json!({"title": title, "stamp": stamp})))
}

// Возраст отметки в мс; None — отметки нет или подпись не сходится.
// В Node подпись той же длины в UTF-16, но с не-ASCII знаками, роняет
// timingSafeEqual (разная длина в байтах) и даёт 500. Здесь это просто
// неверная отметка: заявка уходит «Под подозрение» (см. docs/dev/rust-port.md).
fn stamp_age(db: &Connection, token: &str, stamp: &Value) -> Result<Option<i64>> {
    let raw = if truthy(stamp) {
        js(stamp)
    } else {
        String::new()
    };
    let mut parts = raw.split('.');
    let ts = parts.next().unwrap_or_default();
    let mac = parts.next().unwrap_or_default();
    if ts.len() != 13 || !ts.bytes().all(|b| b.is_ascii_digit()) || mac.is_empty() {
        return Ok(None);
    }
    let secret = secret(db)?;
    let expected = sign(&secret, token, ts);
    let same: bool = subtle::ConstantTimeEq::ct_eq(mac.as_bytes(), expected.as_bytes()).into();
    Ok(same.then(|| now_ms() - ts.parse::<i64>().unwrap_or_default()))
}

// Место в пределе частоты: false — 20 отправок за минуту уже было.
fn take(key: String) -> bool {
    let now = now_ms();
    let mut rates = RATES.lock().unwrap_or_else(|e| e.into_inner());
    // Node чистит карту таймером раз в минуту; здесь — при росте карты.
    if rates.len() > 10_000 {
        rates.retain(|_, times| times.iter().any(|t| now - t < MINUTE_MS));
    }
    let times = rates.entry(key).or_default();
    times.retain(|t| now - t < MINUTE_MS);
    if times.len() >= PER_MINUTE {
        return false;
    }
    times.push(now);
    true
}

/// POST: заявка с формы. Порядок проверок — как в Node: форма, предел
/// частоты, ловушка бота, повтор за 10 минут, пометки подозрения, запись.
pub(crate) fn submit(db: &Connection, token: &str, ip: &str, body: &Value) -> Result<JsonResponse> {
    accept(db, token, Some(ip), body)
}

/// Пока загрузка держит базу, заявка уходит в файл. До постановки те же проверки,
/// что в маршруте. None — заявку можно ставить в очередь.
pub fn divert(
    db: &Connection,
    token: &str,
    ip: &str,
    body: &Value,
) -> Result<Option<JsonResponse>> {
    let id: Option<i64> = db
        .query_row(
            "SELECT id FROM lead_forms WHERE token=? AND active=1",
            [token],
            |r| r.get(0),
        )
        .optional()?;
    let Some(id) = id else {
        return Ok(Some(error(404, NOT_FOUND)));
    };
    if truthy(&body["website_hidden"]) {
        let mut r = ok(json!({"ok": true}));
        r.status = 201;
        return Ok(Some(r));
    }
    if !take(format!("{ip}:{id}")) {
        return Ok(Some(error(429, "Слишком много отправок. Повторите позже")));
    }
    Ok(None)
}

/// Возврат заявки из файла: предел частоты уже посчитан при постановке.
pub fn replay(db: &Connection, path: &str, body: &Value) -> Result<JsonResponse> {
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let token = path
        .strip_prefix("/api/public/forms/")
        .map(|t| t.strip_suffix('/').unwrap_or(t))
        .unwrap_or_default();
    let token = percent_encoding::percent_decode_str(token).decode_utf8_lossy();
    accept(db, &token, None, body)
}

fn accept(db: &Connection, token: &str, ip: Option<&str>, body: &Value) -> Result<JsonResponse> {
    let form = db
        .query_row(
            "SELECT id,pipeline_id,title FROM lead_forms WHERE token=? AND active=1",
            [token],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                ))
            },
        )
        .optional()?;
    let Some((id, pipeline, title)) = form else {
        return Ok(error(404, NOT_FOUND));
    };
    if let Some(ip) = ip
        && !take(format!("{ip}:{id}"))
    {
        return Ok(error(429, "Слишком много отправок. Повторите позже"));
    }
    // Без JSON у Express нет req.body: чтение поля бросает исключение.
    let (Value::Object(_) | Value::Array(_)) = body else {
        return Ok(error(500, "Ошибка сервера"));
    };
    let created = |lead: i64| {
        let mut r = ok(json!({"ok": true, "id": lead}));
        r.status = 201;
        r
    };
    if truthy(&body["website_hidden"]) {
        let mut r = ok(json!({"ok": true}));
        r.status = 201;
        return Ok(r);
    }
    let text = |key: &str, max| value(&body[key], max);
    let (contact, company, phone, email) = (
        text("contact_name", 255),
        text("company_name", 255),
        text("phone", 80),
        text("email", 254),
    );
    let lead_title = match text("title", 255) {
        t if t.is_empty() => format!("Заявка: {title}"),
        t => t,
    };
    let email_lower = crate::sql::search::lower(&email);
    let digits = phone
        .chars()
        .filter(char::is_ascii_digit)
        .collect::<String>();
    let tail = &digits[digits.len().saturating_sub(10)..];
    let repeat = db
        .query_row(
            "SELECT id FROM inbox_leads WHERE form_id=? AND status='pending' AND created_at>=datetime('now','-10 minutes')
          AND ((?<>'' AND lower(email)=?) OR (length(?)>=6 AND replace(replace(replace(replace(replace(phone,' ',''),'-',''),'(',''),')',''),'+','') LIKE '%' || ?))
          ORDER BY id DESC LIMIT 1",
            params![id, email, email_lower, digits, tail],
            |r| r.get::<_, i64>(0),
        )
        .optional()?;
    if let Some(lead) = repeat {
        db.execute(
            "UPDATE inbox_leads SET repeats=repeats+1,last_repeat_at=CURRENT_TIMESTAMP WHERE id=?",
            [lead],
        )?;
        return Ok(created(lead));
    }
    let mut reasons = Vec::new();
    match stamp_age(db, token, &body["stamp"])? {
        None => reasons.push("без отметки формы".to_owned()),
        Some(age) if age < 2000 => reasons.push("заполнена быстрее 2 секунд".to_owned()),
        Some(age) if age > 86_400_000 => {
            reasons.push("форма открыта больше суток назад".to_owned())
        }
        Some(_) => (),
    }
    let last_hour: i64 = db.query_row(
        "SELECT COUNT(*) n FROM inbox_leads WHERE form_id=? AND created_at>=datetime('now','-1 hour')",
        [id],
        |r| r.get(0),
    )?;
    if last_hour >= HOUR_LIMIT {
        reasons.push(format!("больше {HOUR_LIMIT} заявок с формы за час"));
    }
    let source = crate::query::truncate(&format!("Форма: {title}"), 255);
    db.execute(
        "INSERT INTO inbox_leads (pipeline_id,title,contact_name,company_name,phone,email,website,source,message,form_id,suspicious) VALUES (?,?,?,?,?,?,?,?,?,?,?)",
        params![
            pipeline,
            lead_title,
            contact,
            company,
            phone,
            email_lower,
            text("website", 255),
            source,
            text("message", 10000),
            id,
            reasons.join("; "),
        ],
    )?;
    Ok(created(db.last_insert_rowid()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rate_is_per_address_and_form() {
        let key = |n: i32| format!("test-{n}:1");
        for _ in 0..PER_MINUTE {
            assert!(take(key(1)));
        }
        assert!(!take(key(1)));
        assert!(take(key(2)));
    }
    #[test]
    fn stamp_needs_thirteen_digits_and_a_signature() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT)")?;
        for bad in [
            json!(null),
            json!(false),
            json!(0),
            json!("123.abc"),
            json!("1234567890123"),
        ] {
            assert_eq!(stamp_age(&db, "t", &bad)?, None);
        }
        create_secret(&db)?;
        let secret = secret(&db)?;
        let ts = (now_ms() - 5000).to_string();
        let good = json!(format!("{ts}.{}", sign(&secret, "t", &ts)));
        assert!(stamp_age(&db, "t", &good)?.is_some_and(|age| age >= 5000));
        assert_eq!(stamp_age(&db, "other", &good)?, None);
        // Подпись из 32 знаков UTF-16 с кириллицей: в Node это 500, здесь — нет отметки.
        let odd = json!(format!("{ts}.{}", "ж".repeat(32)));
        assert_eq!(stamp_age(&db, "t", &odd)?, None);
        Ok(())
    }
}
