//! API мостика: звонки, сообщения, состояние канала и
//! статус отправленного. Ключ подключения проверяет объявление маршрута,
//! подключение ключа — здесь. Письма (канал email, подключение mail) сохраняет
//! mail.rs, их вложения — mail_files.rs.
use super::{
    autoreply, link_channels, mail,
    resolve::{self, Event, Link},
    thread_key,
};
use crate::{
    access::{Policy, route::Declaration},
    auth::JsonResponse,
    query::truncate,
    response::{error, stringify},
    space,
};
use chrono::{DateTime, NaiveDate, Utc};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, named_params, params};
use serde_json::{Value, json};
use std::sync::LazyLock;

// Отказ с ответом мостику или ошибка базы (её ответ — общий обработчик).
#[derive(Debug)]
pub(crate) enum Stop {
    Sql(rusqlite::Error),
    Refuse(u16, String),
}
impl Stop {
    pub(crate) fn refuse(status: u16, message: &str) -> Self {
        Self::Refuse(status, message.into())
    }
}
impl From<rusqlite::Error> for Stop {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sql(e)
    }
}
type Result<T> = std::result::Result<T, Stop>;

pub(super) fn bad<T>(message: &str) -> Result<T> {
    Err(Stop::refuse(400, message))
}

// Истинность значения в JavaScript.
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0. && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

pub const CALLBACK_TITLE: &str = "Перезвонить: пропущенный звонок";
const CALLBACK_TYPE: &str = "Связаться";
const DUPLICATE_EXTERNAL: &str = "external_id уже занят другим событием подключения";
const NO_LINK: &str = "Ключ не привязан к подключению";
const MAX_ATTACHMENTS: usize = 20;
// Предел тела событий мостика (COMMS_BODY_LIMIT в Node). Больше — 413.
pub const BODY_LIMIT: usize = 64 * 1024;
// Часы мостика могут спешить. Дальше этого запаса время события — ошибка мостика.
const FUTURE_SLACK_MS: f64 = 10. * 60. * 1000.;
// Пределы Date в JavaScript: время за ними — Invalid Date.
const DATE_LIMIT_MS: f64 = 8.64e15;

const LINK_SQL: &str = "SELECT id,name,kind,active,channels_json,missed_task,pipeline_id,
  mailbox,mail_personal,mail_owner_id,mail_inbox
  FROM integration_links WHERE api_key_id=@key ORDER BY id LIMIT 1";
const EXISTING_SQL: &str =
    "SELECT id,kind,direction,status,deal_id,inbox_lead_id,chat_id FROM deal_communications
  WHERE integration_id=@link AND external_id=@external";
const OPEN_CALLBACK_SQL: &str = "SELECT id FROM tasks
  WHERE deal_id=@deal AND completed_at IS NULL AND deleted_at IS NULL AND title=@title LIMIT 1";
const OWN_MESSAGE_SQL: &str =
    "SELECT id,kind,status,external_id,deal_id,inbox_lead_id,chat_id FROM deal_communications
  WHERE id=@id AND integration_id=@link AND kind IN ('message','email') AND direction='outgoing'";
const INSERT_SQL: &str = "INSERT INTO deal_communications
  (deal_id,inbox_lead_id,chat_id,user_id,kind,direction,subject,body,created_at,source,integration_id,external_id,channel,peer,
   conv_key,contact_id,status,duration_sec,recording_url,reply_to_id,external_files_json,seen_at,error_text)
  VALUES (@deal_id,@inbox_lead_id,@chat_id,@user_id,@kind,@direction,'',@body,@created_at,'integration',@integration_id,
   @external_id,@channel,@peer,@conv_key,@contact_id,@status,@duration_sec,@recording_url,@reply_to_id,
   @external_files_json,@seen_at,@error_text)";
const UPDATE_CALL_SQL: &str = "UPDATE deal_communications SET status=COALESCE(@status,status),
  duration_sec=COALESCE(@duration_sec,duration_sec), recording_url=COALESCE(@recording_url,recording_url),
  user_id=COALESCE(user_id,@user_id) WHERE id=@id";

#[derive(Debug, Clone, Copy)]
pub enum Bridge {
    Call,
    Message,
    ChannelStatus,
    // 0 — номер не число: Node всё равно проверит тело и ответит 404.
    Patch(i64),
}

impl Bridge {
    pub(crate) fn parse(method: &http::Method, parts: &[&str]) -> Option<(Declaration, Self)> {
        let route = match (method.as_str(), parts) {
            ("POST", ["v1", "calls"]) => Self::Call,
            ("POST", ["v1", "messages"]) => Self::Message,
            ("POST", ["v1", "channel-status"]) => Self::ChannelStatus,
            ("PATCH", ["v1", "messages", id]) => Self::Patch(crate::routes::id(id)?),
            _ => return None,
        };
        Some((Declaration::api_key("comms:write", &[]), route))
    }

    pub(crate) fn run(
        &self,
        db: &Connection,
        p: &Policy<'_>,
        body: &Value,
        key: i64,
    ) -> rusqlite::Result<JsonResponse> {
        // Ключ без подключения (личный ключ сотрудника) проходит объявление, но подключения у него нет.
        let link = match link_of(db, p, key)? {
            Ok(link) => link,
            Err(refusal) => return Ok(refusal),
        };
        let empty = json!({});
        let body = if body.is_object() { body } else { &empty };
        db.execute_batch("SAVEPOINT bridge")?;
        let result = match self {
            Self::Call => call_input(body).and_then(|input| save(db, &link, input)),
            Self::Message => message(db, &link, body),
            Self::ChannelStatus => channel_status(db, &link, body),
            Self::Patch(id) => patch(db, &link, body, *id),
        };
        let duplicate = |e: &rusqlite::Error| {
            e.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation)
                && matches!(e, rusqlite::Error::SqliteFailure(f, Some(m))
                    if f.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
                        && m.contains("deal_communications.external_id"))
        };
        let refusal = match result {
            Ok(response) => {
                db.execute_batch("RELEASE bridge")?;
                return Ok(response);
            }
            Err(Stop::Refuse(status, message)) => error(status, &message),
            Err(Stop::Sql(e)) if duplicate(&e) => error(409, DUPLICATE_EXTERNAL),
            Err(Stop::Sql(e)) => return Err(e),
        };
        // Заявка из resolve и задача не остаются при отказе: как откат транзакции в Node.
        db.execute_batch("ROLLBACK TO bridge; RELEASE bridge")?;
        Ok(refusal)
    }
}

// linkOf: подключение ключа. Выключенное и чужое — 403.
pub(super) fn link_of(
    db: &Connection,
    p: &Policy<'_>,
    key: i64,
) -> rusqlite::Result<std::result::Result<Row, JsonResponse>> {
    if !p.key_feeds_comms() {
        return Ok(Err(error(403, NO_LINK)));
    }
    let link = db
        .prepare_cached(LINK_SQL)?
        .query_row(named_params! {"@key": key}, |r| {
            let flag = |i: usize| -> rusqlite::Result<bool> {
                Ok(r.get::<_, Option<i64>>(i)?.is_some_and(|a| a != 0))
            };
            Ok(Row {
                id: r.get(0)?,
                name: r.get(1)?,
                kind: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                active: flag(3)?,
                channels: r.get(4)?,
                missed_task: flag(5)?,
                pipeline: r.get(6)?,
                mailbox: r.get(7)?,
                mail_personal: flag(8)?,
                mail_owner: r.get(9)?,
                mail_inbox: flag(10)?,
            })
        })
        .optional()?;
    Ok(match link {
        None => Err(error(403, NO_LINK)),
        Some(link) if !link.active => Err(error(403, "Подключение выключено")),
        Some(link) => Ok(link),
    })
}

pub(super) struct Row {
    pub id: i64,
    pub name: Option<String>,
    pub kind: String,
    active: bool,
    channels: Option<String>,
    missed_task: bool,
    pub pipeline: Option<i64>,
    pub mailbox: Option<String>,
    pub mail_personal: bool,
    pub mail_owner: Option<i64>,
    pub mail_inbox: bool,
}

// cleanText: строка без пробелов по краям, не длиннее max знаков UTF-16; не строка — пустая.
fn clean(v: &Value, max: usize) -> String {
    v.as_str()
        .map_or_else(String::new, |s| truncate(s.trim_matches(space), max))
}

fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0., |d| d.as_millis() as f64)
}

// Безопасное целое JavaScript.
fn safe_integer(v: &Value) -> Option<i64> {
    let x = v.as_f64().filter(|_| v.is_number())?;
    (x.fract() == 0. && x.abs() <= 9_007_199_254_740_991.).then_some(x as i64)
}

// toISOString: у Invalid Date в JavaScript бросает RangeError, в Node это «Ошибка сервера».
pub(super) fn sql_time(ms: f64) -> Result<String> {
    if ms.trunc() < -DATE_LIMIT_MS {
        return Err(Stop::refuse(500, "Ошибка сервера"));
    }
    Ok(format_time(ms))
}

fn format_time(ms: f64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms as i64)
        .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

pub(super) fn sql_now() -> String {
    format_time(now_ms())
}

// Date.parse для строки, прошедшей ISO_WITH_ZONE: правила V8 для ISO 8601.
// День до 31 переходит в следующий месяц (30 февраля — 1 марта), 24:00 — только ровно.
pub(super) fn iso_ms(c: &regex::Captures<'_>) -> Option<f64> {
    let n = |i: usize| c.get(i).map_or(Some(0), |m| m.as_str().parse::<i64>().ok());
    let (y, mo, d, h, mi, s) = (n(1)?, n(2)?, n(3)?, n(4)?, n(5)?, n(6)?);
    let ms = c.get(7).map_or(0, |m| {
        format!("{:0<3}", &m.as_str()[..m.len().min(3)])
            .parse()
            .unwrap_or(0)
    });
    if !(1..=12).contains(&mo)
        || !(1..=31).contains(&d)
        || h > 24
        || (h == 24 && (mi, s, ms) != (0, 0, 0))
        || mi > 59
        || s > 59
    {
        return None;
    }
    let zone = c.get(8)?.as_str();
    let offset = if zone.eq_ignore_ascii_case("z") {
        0
    } else {
        let digits = zone[1..].replace(':', "");
        let (zh, zm) = (
            digits[..2].parse::<i64>().ok()?,
            digits[2..].parse::<i64>().ok()?,
        );
        if zh > 23 || zm > 59 {
            return None;
        }
        let sign = if zone.starts_with('-') { -1 } else { 1 };
        sign * (zh * 60 + zm)
    };
    let first = NaiveDate::from_ymd_opt(y as i32, mo as u32, 1)?;
    let days = first.and_hms_opt(0, 0, 0)?.and_utc().timestamp() / 86400 + d - 1;
    Some(((days * 86400 + h * 3600 + mi * 60 + s - offset * 60) * 1000 + ms) as f64)
}

// eventTime: время события, не позже сейчас с запасом на спешащие часы.
fn event_time(value: &Value, field: &str) -> Result<Option<String>> {
    let Some(ms) = event_ms(value, field)? else {
        return Ok(None);
    };
    if ms > now_ms() + FUTURE_SLACK_MS {
        return bad(&format!("{field} в будущем: проверьте часы мостика"));
    }
    sql_time(ms).map(Some)
}

// Unix-секунды или ISO 8601 с явным поясом, в миллисекундах; нет значения — None.
pub(super) fn event_ms(value: &Value, field: &str) -> Result<Option<f64>> {
    static ISO_WITH_ZONE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2})(?::([0-9]{2})(?:\.([0-9]+))?)?(Z|[+-][0-9]{2}:?[0-9]{2})$").unwrap()
    });
    if value.is_null() || value == "" {
        return Ok(None);
    }
    let text = value.as_str().map_or("", |s| s.trim_matches(space));
    let ms = if value.is_number() {
        value.as_f64().unwrap_or(f64::NAN) * 1000.
    } else if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        text.parse::<f64>().unwrap_or(f64::NAN) * 1000.
    } else if let Some(c) = ISO_WITH_ZONE.captures(text) {
        iso_ms(&c).unwrap_or(f64::NAN)
    } else {
        return bad(&format!(
            "{field}: unix-секунды или ISO 8601 с поясом (Z или +03:00)"
        ));
    };
    let time = ms.trunc();
    let year =
        DateTime::<Utc>::from_timestamp_millis(time as i64).map(|d| chrono::Datelike::year(&d));
    if !ms.is_finite() || (time.abs() <= DATE_LIMIT_MS && year.is_some_and(|y| y < 2000)) {
        return bad(&format!("Неверное время {field}"));
    }
    Ok(Some(ms))
}

fn external_id(v: &Value) -> Result<String> {
    let text = match safe_integer(v) {
        Some(n) => n.to_string(),
        None => clean(v, 256),
    };
    if text.is_empty() || units(&text) > 255 {
        return bad("Укажите external_id (до 255 знаков)");
    }
    Ok(text)
}

pub(super) fn direction(v: &Value) -> Result<&'static str> {
    match v.as_str() {
        Some("incoming") => Ok("incoming"),
        Some("outgoing") => Ok("outgoing"),
        _ => bad("direction — incoming или outgoing"),
    }
}

// Адрес записи или вложения: как у вебхука, но со своим списком внутренних имён.
fn safe_url(v: &Value, what: &str) -> Result<String> {
    match v.as_str().map(|s| s.trim_matches(space)) {
        Some(url) if crate::shared::media_url(url) => Ok(url.into()),
        _ => bad(&format!(
            "{what}: только https на публичный адрес, без логина"
        )),
    }
}

fn optional_count(v: &Value, what: &str) -> Result<Option<i64>> {
    if v.is_null() {
        return Ok(None);
    }
    match safe_integer(v) {
        Some(n) if n >= 0 => Ok(Some(n)),
        _ => bad(&format!("{what} — целое число от 0")),
    }
}

fn blank(v: &Value) -> bool {
    v.is_null() || v == ""
}

struct Input {
    kind: &'static str,
    external: String,
    direction: &'static str,
    channel: Option<String>,
    peer: String,
    peer_name: Option<String>,
    status: Option<String>,
    created_at: Option<String>,
    history: bool,
    duration: Option<i64>,
    recording: Option<String>,
    manager: Value,
    deal: Value,
    contact: Value,
    body: String,
    files: Vec<Value>,
    reply_to: Option<String>,
    error_text: Option<String>,
}

fn call_input(b: &Value) -> Result<Input> {
    let dir = direction(&b["direction"])?;
    let status = if blank(&b["status"]) {
        None
    } else {
        match b["status"].as_str() {
            Some(s @ ("answered" | "missed" | "busy" | "failed")) => Some(s.to_owned()),
            _ => return bad("status звонка — answered, missed, busy или failed"),
        }
    };
    let external = external_id(&b["external_id"])?;
    let peer = clean(&b[if dir == "incoming" { "from" } else { "to" }], 255);
    let created_at = event_time(&b["started_at"], "started_at")?;
    let duration = optional_count(&b["duration_sec"], "duration_sec")?;
    let recording = if blank(&b["recording_url"]) {
        None
    } else {
        Some(safe_url(&b["recording_url"], "recording_url")?)
    };
    Ok(Input {
        kind: "call",
        external,
        direction: dir,
        channel: None,
        peer,
        peer_name: None,
        status,
        created_at,
        history: false,
        duration,
        recording,
        manager: b["manager"].clone(),
        deal: b["deal_id"].clone(),
        contact: b["contact_id"].clone(),
        body: String::new(),
        files: Vec::new(),
        reply_to: None,
        error_text: None,
    })
}

// Вложения сообщения: ссылки сервиса { url, name, mime, size }.
fn external_files(v: &Value) -> Result<Vec<Value>> {
    if v.is_null() {
        return Ok(Vec::new());
    }
    let Some(list) = v.as_array().filter(|l| l.len() <= MAX_ATTACHMENTS) else {
        return bad("attachments — список до 20 ссылок");
    };
    list.iter()
        .map(|item| {
            // В JavaScript массив — тоже объект: у него просто нет url.
            if !item.is_object() && !item.is_array() {
                return bad("Вложение — { url, name, mime, size }");
            }
            Ok(json!({
                "url": safe_url(&item["url"], "Адрес вложения")?,
                "name": clean(&item["name"], 255),
                "mime": clean(&item["mime"], 127),
                "size": optional_count(&item["size"], "size")?,
            }))
        })
        .collect()
}

fn message(db: &Connection, link: &Row, b: &Value) -> Result<JsonResponse> {
    // Письмо — только в подключении почты, подключение почты принимает только письма.
    match (b["channel"] == "email", link.kind == "mail") {
        (true, true) => return mail::save(db, link, b),
        (false, false) => {}
        _ => return bad("Канала нет в подключении"),
    }
    let input = message_input(link, b)?;
    save(db, link, input)
}

fn message_input(link: &Row, b: &Value) -> Result<Input> {
    static CHANNEL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9_.-]{1,32}$").unwrap());
    let channel = b["channel"].as_str().map_or("", |s| s.trim_matches(space));
    if !CHANNEL.is_match(channel) {
        return bad("Укажите channel");
    }
    if channel == "email"
        || !link_channels(link.channels.as_deref())
            .iter()
            .any(|c| c == channel)
    {
        return bad("Канала нет в подключении");
    }
    let dir = direction(&b["direction"])?;
    let mut status = None;
    if dir == "outgoing" {
        status = match b["status"].as_str() {
            _ if blank(&b["status"]) => Some("sent".to_owned()),
            Some(s @ ("pending" | "sent" | "delivered" | "read" | "failed")) => Some(s.to_owned()),
            _ => return bad("status — pending, sent, delivered, read или failed"),
        };
    }
    let text = b["text"]
        .as_str()
        .map_or("", |s| s.trim_matches(space))
        .to_owned();
    if !b["text"].is_null() && !b["text"].is_string() {
        return bad("text — строка");
    }
    let files = external_files(&b["attachments"])?;
    if text.is_empty() && files.is_empty() {
        return bad("Пустое сообщение");
    }
    let reply_to = match &b["reply_to"] {
        v if blank(v) => None,
        Value::Number(n) => Some(crate::records::values::js(&Value::Number(n.clone()))),
        v => Some(clean(v, 255)).filter(|s| !s.is_empty()),
    };
    let external = external_id(&b["external_id"])?;
    let peer = clean(&b["peer"], 255);
    // Имя собеседника у сервиса: им называется заявка незнакомого собеседника.
    let peer_name = clean(&b["peer_name"], 120);
    let created_at = event_time(&b["sent_at"], "sent_at")?;
    let error_text = if status.as_deref() == Some("failed") {
        Some(clean(&b["error"], 1000)).filter(|s| !s.is_empty())
    } else {
        None
    };
    Ok(Input {
        kind: "message",
        external,
        direction: dir,
        channel: Some(channel.to_owned()),
        peer,
        peer_name: Some(peer_name),
        status,
        created_at,
        // Импорт старой переписки не помечается новым и не получает автоответ.
        history: b["history"] == true,
        duration: None,
        recording: None,
        manager: b["manager"].clone(),
        deal: b["deal_id"].clone(),
        contact: b["contact_id"].clone(),
        body: text,
        files,
        reply_to,
        error_text,
    })
}

// Порядок статусов отправленного: поздний «доставлено» после «прочитано» не понижает.
fn rank(s: &str) -> Option<u8> {
    match s {
        "pending" | "failed" => Some(0),
        "sent" => Some(1),
        "delivered" => Some(2),
        "read" => Some(3),
        _ => None,
    }
}

fn raises(current: Option<&str>, next: &str) -> bool {
    if next == "failed" {
        return current.is_none_or(|c| matches!(c, "pending" | "sent" | "failed"));
    }
    matches!((rank(next), rank(current.unwrap_or("pending"))), (Some(a), Some(b)) if a > b)
}

// Поднять статус исходящего; текст ошибки — только у failed. Ответ — статус после правки.
fn raise_status(
    db: &Connection,
    id: i64,
    current: Option<String>,
    next: Option<&str>,
    error: Option<&str>,
) -> rusqlite::Result<Option<String>> {
    let Some(next) = next.filter(|n| raises(current.as_deref(), n)) else {
        return Ok(current);
    };
    db.prepare_cached("UPDATE deal_communications SET status=?,error_text=? WHERE id=?")?
        .execute(params![
            next,
            if next == "failed" { error } else { None },
            id
        ])?;
    Ok(Some(next.to_owned()))
}

struct Existing {
    id: i64,
    kind: String,
    direction: Option<String>,
    status: Option<String>,
    deal: Option<i64>,
    lead: Option<i64>,
    chat: Option<i64>,
}

fn existing(db: &Connection, link: i64, external: &str) -> rusqlite::Result<Option<Existing>> {
    db.prepare_cached(EXISTING_SQL)?
        .query_row(named_params! {"@link": link, "@external": external}, |r| {
            Ok(Existing {
                id: r.get(0)?,
                kind: r.get(1)?,
                direction: r.get(2)?,
                status: r.get(3)?,
                deal: r.get(4)?,
                lead: r.get(5)?,
                chat: r.get(6)?,
            })
        })
        .optional()
}

pub(super) fn comms_event(
    what: &str,
    id: i64,
    deal: Option<i64>,
    lead: Option<i64>,
    chat: Option<i64>,
) -> Value {
    json!({"what": what, "communication_id": id, "deal_id": deal, "inbox_lead_id": lead, "chat_id": chat})
}

// Важная задача «Перезвонить» ответственному сделки на сейчас; открытая такая уже есть — новой нет.
fn callback_task(db: &Connection, deal: i64, manager: Option<i64>) -> rusqlite::Result<()> {
    if db
        .prepare_cached(OPEN_CALLBACK_SQL)?
        .exists(named_params! {"@deal": deal, "@title": CALLBACK_TITLE})?
    {
        return Ok(());
    }
    let Some(owner) = db
        .prepare_cached("SELECT owner_id FROM deals WHERE id=? AND deleted_at IS NULL")?
        .query_row([deal], |r| r.get::<_, Option<i64>>(0))
        .optional()?
    else {
        return Ok(());
    };
    let owner = match owner {
        Some(o) => resolve::find_manager(db, &Value::from(o))?,
        None => None,
    }
    .or(manager);
    let Some(owner) = owner else { return Ok(()) };
    db.prepare_cached(
        "INSERT INTO tasks (title,task_type,due_at,duration_minutes,all_day,deal_id,owner_id,created_by,important) VALUES (?,?,?,?,?,?,?,?,?)",
    )?
    .execute(params![
        CALLBACK_TITLE,
        CALLBACK_TYPE,
        crate::records::schedule::now_iso(),
        0,
        0,
        deal,
        owner,
        None::<i64>,
        1
    ])?;
    let name: Option<String> = db
        .prepare_cached("SELECT name FROM users WHERE id=?")?
        .query_row([owner], |r| r.get(0))
        .optional()?
        .flatten();
    db.prepare_cached("INSERT INTO activity (deal_id,user_id,event,via) VALUES (?,NULL,?,NULL)")?
        .execute(params![
            deal,
            format!(
                "Поставлена важная задача «{CALLBACK_TITLE}» — {}",
                name.unwrap_or_default()
            )
        ])?;
    Ok(())
}

// saveCommunication: привязка, строка ленты и задача «Перезвонить» — внутри точки сохранения run.
fn save(db: &Connection, link: &Row, input: Input) -> Result<JsonResponse> {
    let user = resolve::find_manager(db, &input.manager)?;
    let mut comms = Vec::new();
    let (id, deal, lead, chat, created) = if let Some(old) = existing(db, link.id, &input.external)?
    {
        if old.kind != input.kind {
            return Err(Stop::refuse(
                409,
                "external_id уже занят событием другого вида",
            ));
        }
        let changed = if input.kind == "call" {
            db.prepare_cached(UPDATE_CALL_SQL)?.execute(named_params! {
                "@id": old.id,
                "@status": input.status,
                "@duration_sec": input.duration,
                "@recording_url": input.recording,
                "@user_id": user,
            })?;
            // Задача — когда звонок стал пропущенным; повтор «пропущен» её не ставит.
            if link.missed_task
                && let Some(deal) = old.deal
                && old.direction.as_deref() == Some("incoming")
                && old.status.as_deref() != Some("missed")
                && input.status.as_deref() == Some("missed")
            {
                callback_task(db, deal, user)?;
            }
            true
        } else {
            old.direction.as_deref() == Some("outgoing")
                && input.direction == "outgoing"
                && raise_status(
                    db,
                    old.id,
                    old.status.clone(),
                    input.status.as_deref(),
                    input.error_text.as_deref(),
                )? != old.status
        };
        if changed {
            comms.push(comms_event("status", old.id, old.deal, old.lead, old.chat));
        }
        (old.id, old.deal, old.lead, old.chat, false)
    } else {
        let target = resolve::resolve(
            db,
            &Link {
                id: link.id,
                name: link.name.clone(),
                pipeline: link.pipeline,
            },
            &Event {
                peer: &input.peer,
                channel: input.channel.as_deref(),
                deal: &input.deal,
                contact: &input.contact,
                peer_name: &input.peer_name.clone().map_or(Value::Null, Value::String),
            },
        )?;
        let created_at = input.created_at.clone().unwrap_or_else(sql_now);
        let reply_to = match &input.reply_to {
            Some(r) => existing(db, link.id, r)?.map(|e| e.id),
            None => None,
        };
        // Новое — только входящее сообщение; звонки и исходящие сразу просмотрены.
        let unseen = !input.history && input.kind == "message" && input.direction == "incoming";
        db.prepare_cached(INSERT_SQL)?.execute(named_params! {
            "@deal_id": target.deal,
            "@inbox_lead_id": target.lead,
            "@chat_id": target.chat,
            "@user_id": user,
            "@kind": input.kind,
            "@direction": input.direction,
            "@body": input.body,
            "@created_at": created_at,
            "@integration_id": link.id,
            "@external_id": input.external,
            "@channel": input.channel,
            "@peer": Some(&input.peer).filter(|p| !p.is_empty()),
            // Ключ разговора окна чата: заявка «Входящих» уносит его в сделку при принятии.
            "@conv_key": thread_key(db, link.id, input.channel.as_deref(), &input.peer)?,
            "@contact_id": target.contact,
            "@status": input.status,
            "@duration_sec": input.duration,
            "@recording_url": input.recording,
            "@reply_to_id": reply_to,
            "@external_files_json": stringify(&input.files),
            "@seen_at": if unseen { None } else { Some(&created_at) },
            "@error_text": input.error_text,
        })?;
        let id = db.last_insert_rowid();
        if link.missed_task
            && let Some(deal) = target.deal
            && input.kind == "call"
            && input.direction == "incoming"
            && input.status.as_deref() == Some("missed")
        {
            callback_task(db, deal, user)?;
        }
        comms.push(comms_event(
            "new",
            id,
            target.deal,
            target.lead,
            target.chat,
        ));
        (id, target.deal, target.lead, target.chat, true)
    };
    let body = match (chat, deal) {
        (Some(chat), _) if chat != 0 => json!({"id": id, "chat_id": chat}),
        (_, Some(deal)) if deal != 0 => json!({"id": id, "deal_id": deal}),
        _ => json!({"id": id, "inbox_lead_id": lead}),
    };
    let mut response = JsonResponse::new(if created { 201 } else { 200 }, stringify(body));
    response.comms = comms;
    static TG_GROUP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^tg@\d+\.[gs]\d+$").unwrap());
    if created
        && !input.history
        && link.kind == "messaging"
        && input.kind == "message"
        && input.direction == "incoming"
        && !input.peer.is_empty()
        && !TG_GROUP.is_match(&input.peer)
    {
        let received = now_ms() as i64;
        let sent = input
            .created_at
            .as_deref()
            .and_then(|t| chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M:%S").ok())
            .map_or(received, |t| t.and_utc().timestamp_millis());
        response.autoreply = Some(Box::new(autoreply::Request {
            id,
            link: link.id,
            external: input.external,
            name: input.peer_name.unwrap_or_default(),
            received,
            expires: sent.div_euclid(1000) + 600,
        }));
    }
    Ok(response)
}

fn channel_status(db: &Connection, link: &Row, b: &Value) -> Result<JsonResponse> {
    let mut channels = super::channels_of(link.channels.as_deref().unwrap_or(""));
    let item = channels
        .iter()
        .position(|c| b["channel"].is_string() && c.get("code") == Some(&b["channel"]));
    let Some(item) = item.filter(|_| link.kind == "messaging") else {
        return bad("Канала нет в подключении");
    };
    let Some(status) = b["status"]
        .as_str()
        .filter(|s| matches!(*s, "online" | "offline" | "reauth"))
    else {
        return bad("Проверьте состояние канала");
    };
    // Время ставит CRM. Тексты ошибок и сведения о собеседниках не сохраняем.
    let at = sql_now();
    channels[item].insert("status".into(), status.into());
    channels[item].insert("status_at".into(), at.clone().into());
    db.prepare_cached("UPDATE integration_links SET channels_json=? WHERE id=?")?
        .execute(params![stringify(&channels), link.id])?;
    Ok(JsonResponse::new(
        200,
        stringify(json!({"channel": b["channel"], "status": status, "status_at": at})),
    ))
}

// Статус и (необязательно) номер сообщения у сервиса: external_id пишется, только пока его нет.
fn patch(db: &Connection, link: &Row, b: &Value, id: i64) -> Result<JsonResponse> {
    let has_status = !b["status"].is_null();
    let has_external = !b["external_id"].is_null();
    let status = b["status"]
        .as_str()
        .filter(|s| matches!(*s, "sent" | "delivered" | "read" | "failed"));
    if (has_status && status.is_none()) || (!has_status && !has_external) {
        return bad("status — sent, delivered, read или failed");
    }
    let external = if has_external {
        Some(external_id(&b["external_id"])?)
    } else {
        None
    };
    let message = if id > 0 {
        db.prepare_cached(OWN_MESSAGE_SQL)?
            .query_row(named_params! {"@id": id, "@link": link.id}, |r| {
                Ok((
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    (
                        r.get::<_, Option<i64>>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                        r.get::<_, Option<i64>>(6)?,
                    ),
                ))
            })
            .optional()?
    } else {
        None
    };
    let Some((kind, current, known, (deal, lead, chat))) = message else {
        return Err(Stop::refuse(404, "Сообщение не найдено"));
    };
    // У почты нет «доставлено» и «прочитано»: только отправлено или ошибка.
    if kind == "email" && has_status && !matches!(status, Some("sent" | "failed")) {
        return bad("status письма — sent или failed");
    }
    if let Some(external) = external
        && known.is_none()
    {
        if existing(db, link.id, &external)?.is_some() {
            return Err(Stop::refuse(409, DUPLICATE_EXTERNAL));
        }
        db.prepare_cached("UPDATE deal_communications SET external_id=? WHERE id=?")?
            .execute(params![external, id])?;
    }
    let error = Some(clean(&b["error"], 1000)).filter(|s| !s.is_empty());
    let next = raise_status(db, id, current.clone(), status, error.as_deref())?;
    let mut response = JsonResponse::new(200, stringify(json!({"id": id, "status": next})));
    if next != current {
        response
            .comms
            .push(comms_event("status", id, deal, lead, chat));
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn time(v: Value) -> std::result::Result<Option<String>, String> {
        event_time(&v, "sent_at").map_err(|e| match e {
            Stop::Refuse(s, m) => format!("{s} {m}"),
            Stop::Sql(e) => e.to_string(),
        })
    }

    #[test]
    fn event_time_follows_v8() {
        assert_eq!(time(json!(null)), Ok(None));
        assert_eq!(
            time(json!(1_700_000_000)),
            Ok(Some("2023-11-14 22:13:20".into()))
        );
        assert_eq!(
            time(json!(" 1700000000 ")),
            Ok(Some("2023-11-14 22:13:20".into()))
        );
        assert_eq!(
            time(json!("2024-02-30T10:00+03:00")),
            Ok(Some("2024-03-01 07:00:00".into()))
        );
        assert_eq!(
            time(json!("2024-01-01t00:00:00.9999z")),
            Ok(Some("2024-01-01 00:00:00".into()))
        );
        assert_eq!(
            time(json!("2024-01-01T24:00:00Z")),
            Ok(Some("2024-01-02 00:00:00".into()))
        );
        assert_eq!(
            time(json!("2024-01-01T10:00-0130")),
            Ok(Some("2024-01-01 11:30:00".into()))
        );
        for bad in [
            "2024-13-01T00:00Z",
            "2024-01-32T00:00Z",
            "2024-01-01T24:01Z",
            "2024-01-01T00:00+24:00",
        ] {
            assert_eq!(
                time(json!(bad)),
                Err("400 Неверное время sent_at".into()),
                "{bad}"
            );
        }
        assert_eq!(time(json!(5)), Err("400 Неверное время sent_at".into()));
        assert!(
            time(json!("2024-01-01 10:00Z"))
                .unwrap_err()
                .contains("unix-секунды")
        );
        assert!(time(json!(true)).unwrap_err().contains("unix-секунды"));
        assert!(time(json!(9e12)).unwrap_err().contains("в будущем"));
        assert_eq!(time(json!(-9e12)), Err("500 Ошибка сервера".into()));
    }

    #[test]
    fn statuses_only_rise() {
        assert!(raises(None, "sent"));
        assert!(!raises(Some("read"), "delivered"));
        assert!(raises(Some("failed"), "sent"));
        assert!(raises(Some("sent"), "failed"));
        assert!(!raises(Some("delivered"), "failed"));
        assert!(!raises(Some("odd"), "read"));
    }

    #[test]
    fn external_ids_match_js() {
        assert_eq!(external_id(&json!(12.0)).ok(), Some("12".into()));
        assert_eq!(external_id(&json!(" a ")).ok(), Some("a".into()));
        assert!(external_id(&json!(1.5)).is_err());
        assert!(external_id(&json!("x".repeat(256))).is_err());
    }
}
