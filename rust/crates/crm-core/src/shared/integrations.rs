//! «Настройки → Интеграции»: общие ключи API, вебхуки и подключения звонков и
//! переписки. Проверку вебхука и повтор доставки
//! подхватывает очередь вебхуков (crm-server/src/hooks.rs).
use super::*;
use crate::{
    auth::{
        hash,
        manage::{hex, key_token, random},
    },
    entities::{LINK_SQL, link_view},
    records::values,
    response::object,
    sql::search::lower,
};
use rusqlite::OptionalExtension;

const SCOPES: [&str; 6] = [
    "leads:write",
    "deals:read",
    "deals:write",
    "crm:read",
    "fields:write",
    "comms:write",
];
const EVENTS: [&str; 5] = [
    "lead.created",
    "deal.created",
    "deal.stage_changed",
    "call.requested",
    "message.send",
];
const MAX_ACTIVE_KEYS: i64 = 50;
const MAX_WEBHOOKS: i64 = 20;
const MAX_URL: usize = 2048;
const LINKED: &str = "Это ключ или вебхук подключения: меняйте его в разделе «Звонки и переписка»";
const NOT_GUEST: &str =
    "NOT EXISTS (SELECT 1 FROM roles r WHERE r.id=u.role_id AND r.kind='guest')";

fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

// cleanText: строка без пробелов по краям, не длиннее max единиц UTF-16. От
// разорванной пары остаётся знак замены, как у better-sqlite3.
fn clean(v: &Value, max: usize) -> String {
    let s = v.as_str().unwrap_or_default().trim_matches(space);
    String::from_utf16_lossy(&s.encode_utf16().take(max).collect::<Vec<_>>())
}

// exactText: длиннее max — ошибка, а не обрезка.
fn exact(v: &Value, max: usize) -> Option<String> {
    let s = v.as_str()?.trim_matches(space);
    (!s.is_empty() && units(s) <= max).then(|| s.to_owned())
}

// validChoice: непустой список строк из разрешённых, без повторов.
fn choice(v: &Value, allowed: &[&str]) -> Option<Vec<String>> {
    let list = v.as_array()?;
    let mut out: Vec<String> = Vec::with_capacity(list.len());
    for item in list {
        let s = item.as_str().filter(|s| allowed.contains(s))?;
        if out.iter().any(|x| x == s) {
            return None;
        }
        out.push(s.to_owned());
    }
    (!out.is_empty()).then_some(out)
}

fn setting(name: &str) -> Option<String> {
    std::env::var(format!("TODAY_CRM_{name}"))
        .or_else(|_| std::env::var(format!("OPENCRM_{name}")))
        .ok()
}

pub fn local_host(host: &str) -> bool {
    setting("ALLOW_LOCAL_WEBHOOKS").as_deref() == Some("1")
        || setting("WEBHOOK_ALLOWED_HOSTS").is_some_and(|list| {
            list.split(',')
                .any(|h| lower(h.trim_matches(space)) == lower(host))
        })
}

pub fn public_v4(ip: std::net::Ipv4Addr) -> bool {
    const BLOCKED: [(u32, u32); 13] = [
        (0x0000_0000, 8),
        (0x0a00_0000, 8),
        (0x7f00_0000, 8),
        (0x6440_0000, 10),
        (0xa9fe_0000, 16),
        (0xac10_0000, 12),
        (0xc000_0000, 16),
        (0xc058_6300, 24),
        (0xc0a8_0000, 16),
        (0xc612_0000, 15),
        (0xc633_6400, 24),
        (0xcb00_7100, 24),
        (0xe000_0000, 3),
    ];
    let value = u32::from(ip) as u64;
    !BLOCKED
        .iter()
        .any(|&(base, bits)| value >= base as u64 && value < base as u64 + (1u64 << (32 - bits)))
}

// isAllowedWebhookUrl. Имена не из ASCII (пример.рф) приводит к punycode сам Url.
pub fn allowed_url(raw: &str) -> bool {
    allowed_url_with(raw, local_host)
}

// mediaHostAllowed: свой список внутренних имён у записи и вложений мостика
// (только для тестов). Список вебхуков их не открывает.
pub fn media_host(host: &str) -> bool {
    setting("COMMS_MEDIA_ALLOWED_HOSTS").is_some_and(|list| {
        list.split(',')
            .any(|h| lower(h.trim_matches(space)) == lower(host))
    })
}

// isAllowedMediaUrl: запись звонка и вложения мостика.
pub fn media_url(raw: &str) -> bool {
    allowed_url_with(raw, media_host)
}

// isAllowedOutboundUrl: local — разрешённое внутреннее имя (http и частные адреса).
fn allowed_url_with(raw: &str, local: impl Fn(&str) -> bool) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let local = local(host);
    let scheme_ok = url.scheme() == "https" || (local && url.scheme() == "http");
    if !scheme_ok
        || host.is_empty()
        || !url.username().is_empty()
        || url.password().is_some_and(|p| !p.is_empty())
        || url.fragment().is_some_and(|f| !f.is_empty())
        || host.contains(':')
    {
        return false;
    }
    let name = host.to_ascii_lowercase();
    if !local && (name == "localhost" || name.ends_with(".localhost")) {
        return false;
    }
    if !local
        && let Some(url::Host::Ipv4(ip)) = url.host()
        && !public_v4(ip)
    {
        return false;
    }
    units(raw) <= MAX_URL
}

fn secret() -> Result<String> {
    Ok(hex(&random::<32>()?))
}

fn count(db: &Connection, sql: &str) -> Result<i64> {
    db.query_row(sql, [], |r| r.get(0))
}

const ACTIVE_KEYS: &str =
    "SELECT COUNT(*) n FROM api_keys WHERE user_id IS NULL AND revoked_at IS NULL";

fn linked(db: &Connection, column: &str, id: i64) -> Result<bool> {
    db.prepare_cached(&format!("SELECT 1 FROM integration_links WHERE {column}=?"))?
        .exists([id])
}

pub(super) fn create_key(db: &Connection, b: &Value) -> Result<JsonResponse> {
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let name = clean(&b["name"], 120);
    let Some(scopes) = choice(&b["scopes"], &SCOPES).filter(|_| !name.is_empty()) else {
        return Ok(error(400, "Проверьте название и права ключа"));
    };
    if scopes.iter().any(|s| s == "comms:write") {
        return Ok(error(
            400,
            "Ключ для звонков и переписки выпускается в разделе «Звонки и переписка»",
        ));
    }
    if count(db, ACTIVE_KEYS)? >= MAX_ACTIVE_KEYS {
        return Ok(error(400, "Не больше 50 активных ключей"));
    }
    let token = key_token()?;
    let prefix = &token[..13];
    db.execute(
        "INSERT INTO api_keys (name,token_hash,prefix,scopes_json) VALUES (?,?,?,?)",
        params![name, hash(&token), prefix, stringify(json!(scopes))],
    )?;
    Ok(created(json!({
        "id": db.last_insert_rowid(),
        "name": name,
        "prefix": prefix,
        "scopes": scopes,
        "token": token,
    })))
}

pub(super) fn revoke_key(db: &Connection, id: i64) -> Result<JsonResponse> {
    if linked(db, "api_key_id", id)? {
        return Ok(error(409, LINKED));
    }
    let n = db.execute(
        "UPDATE api_keys SET revoked_at=CURRENT_TIMESTAMP WHERE id=? AND user_id IS NULL AND revoked_at IS NULL",
        [id],
    )?;
    if n == 0 {
        return Ok(error(404, "Ключ не найден"));
    }
    Ok(ok(json!({"ok":true})))
}

pub(super) fn create_hook(db: &Connection, b: &Value) -> Result<JsonResponse> {
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let name = clean(&b["name"], 120);
    let url = clean(&b["url"], MAX_URL);
    let events = choice(&b["events"], &EVENTS);
    let Some(events) = events.filter(|_| !name.is_empty() && allowed_url(&url)) else {
        return Ok(error(400, "Проверьте адрес и события webhook"));
    };
    if count(db, "SELECT COUNT(*) n FROM webhook_endpoints")? >= MAX_WEBHOOKS {
        return Ok(error(400, "Не больше 20 webhook-адресов"));
    }
    let secret = secret()?;
    db.execute(
        "INSERT INTO webhook_endpoints (name,url,secret,events_json) VALUES (?,?,?,?)",
        params![name, url, secret, stringify(json!(events))],
    )?;
    Ok(created(json!({
        "id": db.last_insert_rowid(),
        "name": name,
        "url": url,
        "events": events,
        "active": 1,
        "secret": secret,
    })))
}

pub(super) fn update_hook(db: &Connection, id: i64, b: &Value) -> Result<JsonResponse> {
    let old = db
        .query_row(
            "SELECT name,url,events_json,active FROM webhook_endpoints WHERE id=?",
            [id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((old_name, old_url, old_events, old_active)) = old else {
        return Ok(error(404, "Webhook не найден"));
    };
    if linked(db, "webhook_endpoint_id", id)? {
        return Ok(error(409, LINKED));
    }
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let name = b.get("name").map_or(old_name, |v| clean(v, 120));
    let url = b.get("url").map_or(old_url, |v| clean(v, MAX_URL));
    let events = match b.get("events") {
        None => list(&old_events),
        Some(v) => v.clone(),
    };
    let active = b
        .get("active")
        .cloned()
        .unwrap_or(Value::Bool(old_active != 0));
    let events = choice(&events, &EVENTS);
    let (Some(events), Some(active)) = (events, active.as_bool()) else {
        return Ok(error(400, "Проверьте настройки webhook"));
    };
    if name.is_empty() || !allowed_url(&url) {
        return Ok(error(400, "Проверьте настройки webhook"));
    }
    db.execute(
        "UPDATE webhook_endpoints SET name=?,url=?,events_json=?,active=? WHERE id=?",
        params![name, url, stringify(json!(events)), active as i64, id],
    )?;
    Ok(ok(
        json!({"id":id,"name":name,"url":url,"events":events,"active":active as i64}),
    ))
}

// parseJsonList: не список или испорченный JSON — пустой список.
fn list(raw: &str) -> Value {
    match serde_json::from_str::<Value>(raw) {
        Ok(v @ Value::Array(_)) => v,
        _ => json!([]),
    }
}

pub(super) fn delete_hook(db: &Connection, id: i64) -> Result<JsonResponse> {
    if linked(db, "webhook_endpoint_id", id)? {
        return Ok(error(409, LINKED));
    }
    if db.execute("DELETE FROM webhook_endpoints WHERE id=?", [id])? == 0 {
        return Ok(error(404, "Webhook не найден"));
    }
    Ok(ok(json!({"ok":true})))
}

pub(super) fn rotate_secret(db: &Connection, id: i64) -> Result<JsonResponse> {
    let secret = secret()?;
    if db.execute(
        "UPDATE webhook_endpoints SET secret=? WHERE id=?",
        params![secret, id],
    )? == 0
    {
        return Ok(error(404, "Webhook не найден"));
    }
    Ok(ok(json!({"id":id,"secret":secret})))
}

// «Проверить»: событие test.ping только этому адресу. Доставка — сразу после COMMIT
// (deliver будит очередь), как kick в Node.
pub(super) fn test_hook(db: &Connection, id: i64) -> Result<JsonResponse> {
    let active = db
        .query_row(
            "SELECT id FROM webhook_endpoints WHERE id=? AND active=1",
            [id],
            |_| Ok(()),
        )
        .optional()?;
    if active.is_none() {
        return Ok(error(404, "Webhook не найден"));
    }
    db.execute(
        "INSERT INTO webhook_events (event_type,payload_json) VALUES (?,?)",
        ["test.ping", r#"{"message":"today CRM webhook test"}"#],
    )?;
    let event = db.last_insert_rowid();
    db.execute(
        "INSERT INTO webhook_deliveries (endpoint_id,event_id) VALUES (?,?)",
        [id, event],
    )?;
    let mut r = ok(json!({"delivery_id": db.last_insert_rowid()}));
    r.status = 202;
    r.deliver = true;
    Ok(r)
}

// «Повторить» у недоставленного: снова в очередь с нуля попыток. Событие со сроком
// (call.requested) после срока не повторяется: звонок через час никому не нужен.
pub(super) fn retry_delivery(db: &Connection, hook: i64, delivery: i64) -> Result<JsonResponse> {
    let payload = db
        .query_row(
            "SELECT e.payload_json FROM webhook_deliveries d JOIN webhook_events e ON e.id=d.event_id WHERE d.id=? AND d.endpoint_id=? AND d.status='failed'",
            [delivery, hook],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    if payload
        .as_deref()
        .and_then(expires_at)
        .is_some_and(|at| crate::comms::now_ms() >= at)
    {
        return Ok(error(
            409,
            "Запрос устарел: повторить нельзя, нажмите «Позвонить» в сделке ещё раз",
        ));
    }
    let requeued = db.execute(
        "UPDATE webhook_deliveries SET status='pending',attempts=0,next_attempt_at=0,locked_until=NULL,last_error='' WHERE id=? AND endpoint_id=? AND status='failed'",
        [delivery, hook],
    )?;
    if requeued == 0 {
        return Ok(error(404, "Неуспешная доставка не найдена"));
    }
    Ok(ok(json!({"ok": true})))
}

/// Срок события в мс (expires_at в данных, ISO 8601) или None — бессрочное.
pub fn expires_at(payload: &str) -> Option<i64> {
    let data: Value = serde_json::from_str(payload).ok()?;
    let at = data["expires_at"].as_str()?;
    chrono::DateTime::parse_from_rfc3339(at)
        .ok()
        .map(|t| t.timestamp_millis())
}

// --- подключения звонков и переписки ---

fn find_link(db: &Connection, id: i64) -> Result<Option<Value>> {
    db.prepare_cached(&format!("{LINK_SQL} WHERE l.id=?"))?
        .query_row([id], object)
        .optional()
}

// channelsOf: строка из старых записей — код без подписи.
fn channels_of(link: &Value) -> Vec<Value> {
    let raw = list(link["channels_json"].as_str().unwrap_or_default());
    raw.as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let item = match item {
                Value::String(s) => json!({"code": s, "title": s}),
                other => other.clone(),
            };
            let code = item["code"].as_str().filter(|c| !c.is_empty())?.to_owned();
            let title = item["title"]
                .as_str()
                .filter(|t| !t.is_empty())
                .map_or_else(|| code.clone(), str::to_owned);
            let mut out = json!({"code": code, "title": title});
            if truthy(&item["status"]) && item["status_at"].is_string() {
                out["status"] = item["status"].clone();
                out["status_at"] = item["status_at"].clone();
            }
            Some(out)
        })
        .collect()
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn channel_code(code: &str) -> bool {
    (1..=32).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn channels_input(v: &Value) -> Option<Vec<Value>> {
    let list = if v.is_null() { &[][..] } else { v.as_array()? };
    if list.len() > 10 {
        return None;
    }
    let mut out: Vec<Value> = Vec::new();
    for item in list {
        if !item.is_object() && !item.is_array() {
            return None;
        }
        let code = item["code"]
            .as_str()
            .map(|s| s.trim_matches(space))
            .unwrap_or_default();
        let title = exact(&item["title"], 40)?;
        if !channel_code(code) || out.iter().any(|c| c["code"] == code) {
            return None;
        }
        out.push(json!({"code": code, "title": title}));
    }
    Some(out)
}

// Number.isSafeInteger для числа из JSON.
fn safe_integer(v: &Value) -> Option<i64> {
    let n = v.as_f64()?;
    (n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0).then_some(n as i64)
}

fn address(s: &str) -> bool {
    let banned = |c: char| space(c) || "@<>()\",;:\\[]".contains(c);
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    // Точка внутри домена, не первая и не последняя: [^…]+\.[^…]+.
    let inner = domain.len() > 2 && domain[1..domain.len() - 1].contains('.');
    let ok = |part: &str| !part.is_empty() && !part.chars().any(banned);
    units(s) <= 254 && ok(local) && units(local) <= 64 && ok(domain) && inner
}

struct Link {
    name: String,
    kind: String,
    channels: Vec<Value>,
    url: String,
    pipeline: i64,
    missed: bool,
    active: bool,
    daily: Option<i64>,
    senders: Option<Vec<i64>>,
    mailbox: Option<String>,
    personal: bool,
    owner: Option<i64>,
    inbox: bool,
}

fn flag(old: Option<&Value>, key: &str) -> Option<bool> {
    old.map(|o| truthy(&o[key]))
}

fn link_input(
    db: &Connection,
    b: &Value,
    old: Option<&Value>,
) -> Result<std::result::Result<Link, &'static str>> {
    let has = |key: &str| b.get(key).is_some();
    let kind = match old {
        Some(o) => o["kind"].as_str().unwrap_or_default().to_owned(),
        None => b["kind"].as_str().unwrap_or_default().to_owned(),
    };
    if !matches!(kind.as_str(), "telephony" | "messaging" | "mail") {
        return Ok(Err("Выберите вид: телефония, переписка или почта"));
    }
    if old.is_some() && has("kind") && b["kind"] != kind.as_str() {
        return Ok(Err("Вид подключения не меняется"));
    }
    let name = match old {
        Some(o) if !has("name") => o["name"].as_str().map(str::to_owned),
        _ => exact(&b["name"], 120),
    };
    let Some(name) = name else {
        return Ok(Err("Укажите название до 120 знаков"));
    };
    let mut channels = old.map(channels_of).unwrap_or_default();
    if kind == "mail" {
        channels = vec![json!({"code":"email","title":"Почта"})];
    } else if has("channels") || old.is_none() {
        let Some(input) = channels_input(&b["channels"]) else {
            return Ok(Err(
                "Проверьте каналы: код — латиница и цифры, подпись до 40 знаков, без повторов",
            ));
        };
        channels = input;
    }
    if kind == "telephony" && !channels.is_empty() {
        return Ok(Err("У телефонии каналов нет"));
    }
    if kind == "messaging" && channels.is_empty() {
        return Ok(Err("Добавьте хотя бы один канал"));
    }
    let mut daily = old.and_then(|o| o["daily_limit"].as_i64());
    let mut senders = None;
    if kind == "messaging" {
        if let Some(o) = old.filter(|_| has("channels")) {
            let previous = channels_of(o);
            for item in &mut channels {
                if let Some(prev) = previous.iter().find(|c| c["code"] == item["code"]) {
                    let mut merged = prev.clone();
                    merged["code"] = item["code"].clone();
                    merged["title"] = item["title"].clone();
                    *item = merged;
                }
            }
        }
        if has("daily_limit") {
            daily = match &b["daily_limit"] {
                Value::String(s) if s.is_empty() => None,
                Value::Null => None,
                v => match safe_integer(v).filter(|n| *n >= 1) {
                    Some(n) => Some(n),
                    None => return Ok(Err("Дневной лимит должен быть положительным целым числом")),
                },
            };
        }
        if has("sender_ids") {
            let bad = Err("Выберите сотрудников без повторов");
            let Some(list) = b["sender_ids"].as_array() else {
                return Ok(bad);
            };
            let ids: Option<Vec<i64>> = list
                .iter()
                .map(|v| safe_integer(v).filter(|n| *n > 0))
                .collect();
            let Some(ids) = ids else {
                return Ok(bad);
            };
            let found: i64 = db.query_row(
                &format!(
                    "SELECT count(*) FROM users u WHERE u.id IN (SELECT value FROM json_each(?))
          AND u.disabled_at IS NULL AND {NOT_GUEST}"
                ),
                [stringify(json!(ids))],
                |r| r.get(0),
            )?;
            if found != ids.len() as i64 {
                return Ok(bad);
            }
            senders = Some(ids);
        }
    }
    let mut url = old
        .map(|o| o["url"].as_str().unwrap_or_default().to_owned())
        .unwrap_or_default();
    if has("url") || old.is_none() {
        url = clean(&b["url"], MAX_URL + 1);
        if !allowed_url(&url) {
            return Ok(Err(
                "Проверьте адрес мостика: нужен https на публичный адрес",
            ));
        }
    }
    let mut pipeline = old
        .and_then(|o| o["pipeline_id"].as_i64())
        .unwrap_or_default();
    if has("pipeline_id") || old.is_none() {
        let n = values::number(&b["pipeline_id"]);
        let live = n.fract() == 0.0
            && n.abs() <= 9_007_199_254_740_991.0
            && db
                .prepare_cached("SELECT 1 FROM pipelines WHERE id=? AND archived_at IS NULL")?
                .exists([n as i64])?;
        if !live {
            return Ok(Err("Выберите рабочую воронку для заявок"));
        }
        pipeline = n as i64;
    }
    let pick = |key: &str, fallback: bool| {
        if has(key) {
            b[key].as_bool()
        } else {
            Some(fallback)
        }
    };
    let (Some(missed), Some(active)) = (
        pick("missed_task", flag(old, "missed_task").unwrap_or(true)),
        pick("active", flag(old, "active").unwrap_or(true)),
    ) else {
        return Ok(Err("Проверьте галочки подключения"));
    };
    let (mut mailbox, mut personal, mut owner, mut inbox) = (None, false, None, true);
    if kind == "mail" {
        let mut boxed = old
            .map(|o| o["mailbox"].as_str().unwrap_or_default().to_owned())
            .unwrap_or_default();
        if has("mailbox") || old.is_none() {
            boxed = lower(&clean(&b["mailbox"], 255));
            if !address(&boxed) {
                return Ok(Err("Проверьте адрес ящика"));
            }
        }
        let (Some(p), Some(i)) = (
            pick("personal", flag(old, "mail_personal").unwrap_or(false)),
            pick("inbox_unknown", flag(old, "mail_inbox").unwrap_or(true)),
        ) else {
            return Ok(Err("Проверьте галочки подключения"));
        };
        // owner_id: null снимает владельца, иначе Number(...) — целое у живого сотрудника.
        let mut who = old.map(|o| o["mail_owner_id"].as_f64()).unwrap_or_default();
        if has("owner_id") {
            who = if b["owner_id"].is_null() {
                None
            } else {
                Some(values::number(&b["owner_id"]))
            };
        }
        if !p {
            owner = None;
        } else {
            let valid = who.filter(|n| n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0);
            let Some(n) = valid else {
                return Ok(Err("Выберите сотрудника, чей это ящик"));
            };
            let live = db
                .prepare_cached(&format!(
                    "SELECT 1 FROM users u WHERE u.id=? AND u.disabled_at IS NULL AND {NOT_GUEST}"
                ))?
                .exists([n as i64])?;
            if !live {
                return Ok(Err("Выберите сотрудника, чей это ящик"));
            }
            owner = Some(n as i64);
        }
        mailbox = Some(boxed);
        personal = p;
        inbox = if p { false } else { i };
    }
    Ok(Ok(Link {
        name,
        kind,
        channels,
        url,
        pipeline,
        missed,
        active,
        daily,
        senders,
        mailbox,
        personal,
        owner,
        inbox,
    }))
}

// bodyOf: тело не объект — пустой объект.
fn body_of(b: &Value) -> Value {
    if b.is_object() { b.clone() } else { json!({}) }
}

fn event_of(kind: &str) -> &'static str {
    if kind == "telephony" {
        "call.requested"
    } else {
        "message.send"
    }
}

fn insert_hook(db: &Connection, l: &Link, secret: &str) -> Result<i64> {
    db.execute(
        "INSERT INTO webhook_endpoints (name,url,secret,events_json) VALUES (?,?,?,?)",
        params![l.name, l.url, secret, stringify(json!([event_of(&l.kind)]))],
    )?;
    Ok(db.last_insert_rowid())
}

fn insert_key(db: &Connection, name: &str, token: &str) -> Result<i64> {
    db.execute(
        "INSERT INTO api_keys (name,token_hash,prefix,scopes_json) VALUES (?,?,?,'[\"comms:write\"]')",
        params![name, hash(token), &token[..13]],
    )?;
    Ok(db.last_insert_rowid())
}

fn revoke(db: &Connection, id: &Value) -> Result<()> {
    if let Some(id) = id.as_i64() {
        db.execute(
            "UPDATE api_keys SET revoked_at=CURRENT_TIMESTAMP WHERE id=? AND revoked_at IS NULL",
            [id],
        )?;
    }
    Ok(())
}

fn save_senders(db: &Connection, id: i64, senders: &Option<Vec<i64>>) -> Result<()> {
    if let Some(ids) = senders {
        db.execute("DELETE FROM messenger_senders WHERE integration_id=?", [id])?;
        db.execute(
            "INSERT INTO messenger_senders (integration_id,user_id) SELECT ?,value FROM json_each(?)",
            params![id, stringify(json!(ids))],
        )?;
    }
    Ok(())
}

fn view(db: &Connection, id: i64) -> Result<Value> {
    Ok(find_link(db, id)?
        .as_ref()
        .map(link_view)
        .unwrap_or_default())
}

pub(super) fn create_link(db: &Connection, b: &Value) -> Result<JsonResponse> {
    let link = match link_input(db, &body_of(b), None)? {
        Ok(l) => l,
        Err(e) => return Ok(error(400, e)),
    };
    if count(db, "SELECT COUNT(*) n FROM webhook_endpoints")? >= MAX_WEBHOOKS {
        return Ok(error(400, "Не больше 20 webhook-адресов"));
    }
    if count(db, ACTIVE_KEYS)? >= MAX_ACTIVE_KEYS {
        return Ok(error(400, "Не больше 50 активных ключей"));
    }
    let token = key_token()?;
    let secret = secret()?;
    let hook = insert_hook(db, &link, &secret)?;
    let key = insert_key(db, &link.name, &token)?;
    db.execute(
        "INSERT INTO integration_links (name,kind,channels_json,pipeline_id,missed_task,webhook_endpoint_id,api_key_id,active,mailbox,mail_personal,mail_owner_id,mail_inbox,daily_limit) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![
            link.name,
            link.kind,
            stringify(json!(link.channels)),
            link.pipeline,
            link.missed as i64,
            hook,
            key,
            link.active as i64,
            link.mailbox,
            link.personal as i64,
            link.owner,
            link.inbox as i64,
            link.daily,
        ],
    )?;
    let id = db.last_insert_rowid();
    save_senders(db, id, &link.senders)?;
    let mut out = view(db, id)?;
    out["token"] = token.into();
    out["secret"] = secret.into();
    Ok(created(out))
}

pub(super) fn update_link(db: &Connection, id: i64, b: &Value) -> Result<JsonResponse> {
    let Some(old) = find_link(db, id)? else {
        return Ok(error(404, "Подключение не найдено"));
    };
    let body = body_of(b);
    let link = match link_input(db, &body, Some(&old))? {
        Ok(l) => l,
        Err(e) => return Ok(error(400, e)),
    };
    let mut hook = old["webhook_endpoint_id"].as_i64();
    if hook.is_none() {
        if body.get("url").is_none() {
            return Ok(error(400, "Вебхука подключения нет: укажите адрес мостика"));
        }
        if count(db, "SELECT COUNT(*) n FROM webhook_endpoints")? >= MAX_WEBHOOKS {
            return Ok(error(400, "Не больше 20 webhook-адресов"));
        }
    }
    let mut fresh = None;
    match hook {
        None => {
            let s = secret()?;
            hook = Some(insert_hook(db, &link, &s)?);
            fresh = Some(s);
        }
        Some(h) => {
            db.execute(
                "UPDATE webhook_endpoints SET name=?,url=? WHERE id=?",
                params![link.name, link.url, h],
            )?;
        }
    }
    if body.get("active").is_some() || fresh.is_some() {
        db.execute(
            "UPDATE webhook_endpoints SET active=? WHERE id=?",
            params![link.active as i64, hook],
        )?;
    }
    if let Some(key) = old["api_key_id"].as_i64() {
        db.execute(
            "UPDATE api_keys SET name=? WHERE id=?",
            params![link.name, key],
        )?;
    }
    db.execute(
        "UPDATE integration_links SET name=?,channels_json=?,pipeline_id=?,missed_task=?,active=?,webhook_endpoint_id=?,mailbox=?,mail_personal=?,mail_owner_id=?,mail_inbox=?,daily_limit=? WHERE id=?",
        params![
            link.name,
            stringify(json!(link.channels)),
            link.pipeline,
            link.missed as i64,
            link.active as i64,
            hook,
            link.mailbox,
            link.personal as i64,
            link.owner,
            link.inbox as i64,
            link.daily,
            id,
        ],
    )?;
    save_senders(db, id, &link.senders)?;
    let mut out = view(db, id)?;
    if let Some(s) = fresh {
        out["secret"] = s.into();
    }
    Ok(ok(out))
}

pub(super) fn delete_link(db: &Connection, id: i64) -> Result<JsonResponse> {
    let Some(old) = find_link(db, id)? else {
        return Ok(error(404, "Подключение не найдено"));
    };
    if db
        .prepare_cached("SELECT 1 FROM deal_communications WHERE integration_id=? LIMIT 1")?
        .exists([id])?
    {
        return Ok(error(
            409,
            "У подключения есть звонки и сообщения, его нельзя удалить. Выключите его: снимите «Включено» и сохраните",
        ));
    }
    db.execute("DELETE FROM integration_links WHERE id=?", [id])?;
    if let Some(h) = old["webhook_endpoint_id"].as_i64() {
        db.execute("DELETE FROM webhook_endpoints WHERE id=?", [h])?;
    }
    revoke(db, &old["api_key_id"])?;
    Ok(ok(json!({"ok":true})))
}

pub(super) fn rotate_key(db: &Connection, id: i64) -> Result<JsonResponse> {
    let Some(old) = find_link(db, id)? else {
        return Ok(error(404, "Подключение не найдено"));
    };
    let token = key_token()?;
    let key = insert_key(db, old["name"].as_str().unwrap_or_default(), &token)?;
    revoke(db, &old["api_key_id"])?;
    db.execute(
        "UPDATE integration_links SET api_key_id=? WHERE id=?",
        [key, id],
    )?;
    Ok(ok(json!({"id":id,"key_prefix":&token[..13],"token":token})))
}
