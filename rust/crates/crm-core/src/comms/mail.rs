//! Почта через мостик. Письмо приходит в
//! POST /api/v1/messages с channel 'email' и только в подключение вида mail.
//! Рассылки и автоответы не сохраняются (202 { ignored }), ответ в цепочку
//! ложится в её сделку или заявку, остальное — по адресу контакта или компании.
//! HTML письма CRM не показывает: без текстовой части текст собирается из него.
use super::{
    bridge::{Row, Stop, bad, comms_event, direction, event_ms, sql_now, sql_time},
    now_ms,
    resolve::{self, Event, Link},
    thread_key,
};
use crate::{
    auth::JsonResponse,
    response::{error, stringify},
    space,
};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, named_params, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::HashSet, sync::LazyLock};

type Result<T> = std::result::Result<T, Stop>;

pub(crate) const MAX_ADDRESSES: usize = 50;
const MAX_REFERENCES: usize = 20;
pub(crate) const MAX_SUBJECT: usize = 255;
pub(crate) const MAX_TEXT: usize = 60_000;
// Часы отправителя могут спешить: письмо из будущего ложится текущим временем с этим запасом.
const FUTURE_SLACK_MS: f64 = 10. * 60. * 1000.;

const MAIL_BY_ID_SQL: &str =
    "SELECT id,kind,direction,status,deal_id,inbox_lead_id,contact_id,thread_key
  FROM deal_communications WHERE integration_id=@link AND external_id=@external";
const THREAD_ROW_SQL: &str =
    "SELECT id,kind,direction,status,deal_id,inbox_lead_id,contact_id,thread_key
  FROM deal_communications
  WHERE integration_id=@link AND thread_key=@external ORDER BY id DESC LIMIT 1";
const INSERT_SQL: &str = "INSERT INTO deal_communications
  (deal_id,inbox_lead_id,user_id,kind,direction,subject,body,created_at,source,integration_id,external_id,channel,peer,
   conv_key,contact_id,status,thread_key,meta_json,reply_to_id,seen_at,error_text)
  VALUES (@deal_id,@inbox_lead_id,@user_id,'email',@direction,@subject,@body,@created_at,'integration',@integration_id,
   @external_id,'email',@peer,@conv_key,@contact_id,@status,@thread_key,@meta_json,@reply_to_id,@seen_at,@error_text)";

// --- адреса и номера писем ---

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Person {
    pub name: String,
    pub address: String,
}

fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

/// slice(0, max) JavaScript без половины суррогатной пары на границе. Node пишет на её
/// месте знак замены (docs/dev/rust-port.md, «Чем ответы Rust отличаются от Node»).
pub(crate) fn cut(s: &str, max: usize) -> &str {
    let mut left = max;
    for (at, c) in s.char_indices() {
        if c.len_utf16() > left {
            return &s[..at];
        }
        left -= c.len_utf16();
    }
    s
}

// cleanText: строка без пробелов по краям; не строка — пустая.
fn clean(v: &Value, max: usize) -> String {
    let text = v.as_str().unwrap_or_default().trim_matches(space);
    cut(text, max).to_owned()
}

/// value.replace(/\s+/g, ' ')
pub(crate) fn one_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut gap = false;
    for c in s.chars() {
        if !space(c) {
            out.push(c);
        } else if !gap {
            out.push(' ');
        }
        gap = space(c);
    }
    out
}

fn is_address(s: &str) -> bool {
    let odd = |c: char| space(c) || "@<>()\",;:\\[]".contains(c);
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    units(s) <= 254
        && (1..=64).contains(&units(local))
        && !local.contains(odd)
        && !domain.contains(odd)
        // Точка с хотя бы одним знаком до и после неё.
        && domain
            .char_indices()
            .any(|(i, c)| c == '.' && i > 0 && i + 1 < domain.len())
}

/// «Ирина <irina@firma.ru>», «irina@firma.ru» или { name, address }; адрес строчными.
fn parse_address(value: &Value) -> Option<Person> {
    let (name, address) = match value {
        Value::Object(_) => (clean(&value["name"], 200), clean(&value["address"], 300)),
        Value::String(raw) => {
            let text = cut(raw.trim_matches(space), 600);
            let angle = text
                .trim_end_matches(space)
                .strip_suffix('>')
                .and_then(|s| s.rsplit_once('<'))
                .filter(|(name, inner)| {
                    !inner.contains('>') && !name.contains(['\n', '\r', '\u{2028}', '\u{2029}'])
                });
            match angle {
                Some((name, inner)) => {
                    let name = name.trim_matches(space);
                    let bare = name
                        .strip_prefix('"')
                        .and_then(|n| n.strip_suffix('"'))
                        .unwrap_or(name);
                    (
                        bare.trim_matches(space).to_owned(),
                        inner.trim_matches(space).to_owned(),
                    )
                }
                None => (String::new(), text.to_owned()),
            }
        }
        _ => return None,
    };
    let address = address.to_lowercase();
    if !is_address(&address) {
        return None;
    }
    let name: String = name
        .chars()
        .filter(|c| !matches!(c, '\0'..='\x1f' | '\x7f'))
        .collect();
    Some(Person {
        name: cut(&name, 200).to_owned(),
        address,
    })
}

// Разделители «,» и «;» вне кавычек: после такого знака в строке чётное число кавычек.
fn split_list(s: &str) -> Vec<&str> {
    let mut after = s.matches('"').count();
    let mut out = Vec::new();
    let mut start = 0;
    for (i, b) in s.bytes().enumerate() {
        match b {
            b'"' => after -= 1,
            b',' | b';' if after.is_multiple_of(2) => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// Список адресов поля: массив строк или { name, address }, строка — один адрес или
/// несколько через запятую.
pub(crate) fn address_list(value: &Value, field: &str, max: usize) -> Result<Vec<Person>> {
    let items = match value {
        Value::Null => return Ok(Vec::new()),
        Value::String(s) if s.is_empty() => return Ok(Vec::new()),
        Value::String(s) => split_list(s).into_iter().map(Value::from).collect(),
        Value::Array(list) => list.clone(),
        _ => Vec::new(),
    };
    if !(value.is_string() || value.is_array()) || items.len() > max {
        return bad(&format!("{field}: список до {max} адресов"));
    }
    let mut out: Vec<Person> = Vec::new();
    for item in &items {
        if item
            .as_str()
            .is_some_and(|s| s.trim_matches(space).is_empty())
        {
            continue;
        }
        let Some(person) = parse_address(item) else {
            return bad(&format!("{field}: проверьте адрес"));
        };
        if !out.iter().any(|p| p.address == person.address) {
            out.push(person);
        }
    }
    Ok(out)
}

/// Message-ID без угловых скобок.
pub(crate) fn message_id(value: &Value) -> Option<String> {
    let text = value.as_str()?.trim_matches(space);
    let text = text
        .strip_prefix('<')
        .and_then(|t| t.strip_suffix('>'))
        .unwrap_or(text)
        .trim_matches(space);
    let valid = (1..=250).contains(&units(text))
        && !text.contains(|c: char| space(c) || matches!(c, '<' | '>'));
    valid.then(|| text.to_owned())
}

/// References: массив номеров или строка «<a@x> <b@y>». Длинная цепочка — первое письмо
/// и последние: первым находится цепочка, последними — письмо, на которое ответили.
pub(crate) fn id_list(value: &Value) -> Vec<String> {
    static IDS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"<[^<>\s\x{feff}]+>").expect("Выражение"));
    let raw = match value {
        Value::Array(list) => list.iter().take(500).cloned().collect::<Vec<_>>(),
        Value::String(s) => {
            let found = IDS
                .find_iter(s)
                .take(500)
                .map(|m| Value::from(m.as_str()))
                .collect::<Vec<_>>();
            if found.is_empty() {
                s.split(space).take(500).map(Value::from).collect()
            } else {
                found
            }
        }
        _ => Vec::new(),
    };
    let mut out: Vec<String> = Vec::new();
    for id in raw.iter().filter_map(message_id) {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    if out.len() > MAX_REFERENCES {
        out.drain(1..out.len() - (MAX_REFERENCES - 1));
    }
    out
}

/// Тема ответа (src/mail-subject.ts): «Re:» один раз, пустая тема остаётся пустой.
pub(crate) fn reply_subject(subject: &str) -> String {
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(re|ответ|отв|aw) *(\[[0-9]+\])? *:").expect("Выражение")
    });
    let line = one_line(subject);
    let value = line.trim_matches(space);
    if value.is_empty() || PREFIX.is_match(value) {
        return cut(value, MAX_SUBJECT).to_owned();
    }
    cut(&format!("Re: {value}"), MAX_SUBJECT).to_owned()
}

// --- рассылки и автоответы ---

// Заголовок письма без учёта регистра имени; не строка — пусто.
fn header<'a>(headers: &'a Value, name: &str) -> &'a str {
    headers
        .as_object()
        .and_then(|h| h.iter().find(|(k, _)| k.to_lowercase() == name))
        .and_then(|(_, v)| v.as_str())
        .map_or("", |s| s.trim_matches(space))
}

fn robot(address: &str) -> bool {
    static ROBOT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?s)^(no-?reply|do-?not-?reply|mailer-daemon|postmaster|bounces?)([+._-].*)?$")
            .expect("Выражение")
    });
    ROBOT.is_match(address.split('@').next().unwrap_or_default())
}

// Причина отказа. Своё письмо из ящика («Отправленные») рассылкой не считается.
fn ignore_reason(direction: &str, from: &Person, headers: &Value) -> Option<&'static str> {
    if direction == "outgoing" {
        return None;
    }
    let has = |name: &str| !header(headers, name).is_empty();
    if has("list-id") || has("list-unsubscribe") {
        return Some("list");
    }
    let auto = header(headers, "auto-submitted");
    if (!auto.is_empty() && !auto.eq_ignore_ascii_case("no"))
        || has("x-autoreply")
        || has("x-autorespond")
    {
        return Some("auto");
    }
    if ["bulk", "list", "junk", "auto_reply"]
        .iter()
        .any(|p| header(headers, "precedence").eq_ignore_ascii_case(p))
    {
        return Some("bulk");
    }
    robot(&from.address).then_some("noreply")
}

// --- текст ---

fn decode_entities(text: &str) -> String {
    static ENTITY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"&(?:#[xX]([0-9a-fA-F]{1,6})|#([0-9]{1,7})|([a-zA-Z]{2,8}));")
            .expect("Выражение")
    });
    ENTITY
        .replace_all(text, |c: &regex::Captures<'_>| {
            if let Some(name) = c.get(3) {
                return match name.as_str().to_ascii_lowercase().as_str() {
                    "amp" => "&",
                    "lt" => "<",
                    "gt" => ">",
                    "quot" => "\"",
                    "apos" => "'",
                    "nbsp" => "\u{a0}",
                    "laquo" => "«",
                    "raquo" => "»",
                    "mdash" => "—",
                    _ => &c[0],
                }
                .to_owned();
            }
            let code = match c.get(1) {
                Some(hex) => u32::from_str_radix(hex.as_str(), 16),
                None => c[2].parse(),
            };
            // Ноль, половины суррогатных пар и числа вне Юникода выбрасываются.
            code.ok()
                .filter(|n| *n > 0)
                .and_then(char::from_u32)
                .map_or_else(String::new, String::from)
        })
        .into_owned()
}

// Блоки <script>, <style>, <head> и <title> вместе с содержимым. Выражений с обратной
// ссылкой в regex нет, а закрывающий тег ищем один раз на имя: разбор остаётся линейным.
fn drop_blocks(html: &str) -> String {
    static OPEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"<(?i-u:(script|style|head|title))(?-u:\b)").expect("Выражение")
    });
    static CLOSE: LazyLock<[(&str, Regex); 4]> = LazyLock::new(|| {
        ["script", "style", "head", "title"].map(|name| {
            let close = format!(r"</(?i-u:{name})[\s\x{{feff}}]*>");
            (name, Regex::new(&close).expect("Выражение"))
        })
    });
    let mut out = String::with_capacity(html.len());
    let (mut copied, mut at) = (0, 0);
    let mut missing = HashSet::new();
    while let Some(open) = OPEN.captures_at(html, at) {
        let whole = open.get(0).expect("Совпадение");
        let (name, close) = CLOSE
            .iter()
            .find(|(name, _)| open[1].eq_ignore_ascii_case(name))
            .expect("Имя из выражения");
        at = whole.end();
        if missing.contains(name) {
            continue;
        }
        match close.find_at(html, at) {
            Some(end) => {
                out.push_str(&html[copied..whole.start()]);
                at = end.end();
                copied = at;
            }
            None => {
                missing.insert(*name);
            }
        }
    }
    out.push_str(&html[copied..]);
    out
}

// HTML письма → простой текст. Разметку CRM не показывает никогда.
fn html_to_text(html: &str) -> String {
    static STEPS: LazyLock<[(Regex, &str); 4]> = LazyLock::new(|| {
        [
            (r"<(?i-u:br)[\s\x{feff}]*/?>", "\n"),
            (
                r"</(?i-u:p|div|li|tr|h[1-6]|blockquote|table)[\s\x{feff}]*>",
                "\n",
            ),
            (r"<(?i-u:li)(?-u:\b)[^>]*>", "• "),
            (r"<[^>]*>", ""),
        ]
        .map(|(re, to)| (Regex::new(re).expect("Выражение"), to))
    });
    static COMMENT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<!--.*?-->").expect("Выражение"));
    static TAIL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[ \t\x{a0}]+\n").expect("Выражение"));
    static LINES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").expect("Выражение"));
    let mut text = drop_blocks(&COMMENT.replace_all(html, ""));
    for (re, to) in STEPS.iter() {
        text = re.replace_all(&text, *to).into_owned();
    }
    let text = decode_entities(&text);
    let text = TAIL.replace_all(&text, "\n");
    LINES
        .replace_all(&text, "\n\n")
        .trim_matches(space)
        .to_owned()
}

/// \r\n и \r — в \n.
pub(crate) fn unix_lines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

// Текстовая часть, без неё — из HTML; управляющие символы, кроме \n и \t, убираются.
fn mail_text(text: &Value, html: &Value) -> String {
    let plain = match text.as_str() {
        Some(s) if !s.trim_matches(space).is_empty() => unix_lines(s),
        _ => unix_lines(&html_to_text(html.as_str().unwrap_or_default())),
    };
    let shown: String = plain
        .chars()
        .filter(|c| !matches!(c, '\0'..='\x08' | '\x0b'..='\x1f' | '\x7f'))
        .collect();
    cut(shown.trim_matches(space), MAX_TEXT).to_owned()
}

// --- событие мостика ---

fn sent_at(value: &Value) -> Result<Option<String>> {
    let Some(ms) = event_ms(value, "sent_at")? else {
        return Ok(None);
    };
    sql_time(ms.min(now_ms() as f64 + FUTURE_SLACK_MS)).map(Some)
}

struct Input {
    id: String,
    direction: &'static str,
    status: Option<&'static str>,
    created_at: Option<String>,
    subject: String,
    text: String,
    in_reply_to: Option<String>,
    references: Vec<String>,
    from: Person,
    to: Vec<Person>,
    cc: Vec<Person>,
    // Второй адрес письма: у входящего — отправитель, у исходящего — получатели.
    others: Vec<String>,
    error_text: Option<String>,
}

fn input(link: &Row, b: &Value) -> Result<Input> {
    let direction = direction(&b["direction"])?;
    let Some(id) = message_id(&b["message_id"]) else {
        return bad("Укажите message_id письма");
    };
    let from = if b["from"].is_null() {
        Vec::new()
    } else {
        address_list(&json!([b["from"]]), "from", MAX_ADDRESSES)?
    };
    let to = address_list(&b["to"], "to", MAX_ADDRESSES)?;
    let cc = address_list(&b["cc"], "cc", MAX_ADDRESSES)?;
    let Some(from) = from.into_iter().next() else {
        return bad("Укажите from");
    };
    for field in ["text", "html"] {
        if !b[field].is_null() && !b[field].is_string() {
            return bad(&format!("{field} — строка"));
        }
    }
    let status = match (direction, &b["status"]) {
        ("incoming", _) => None,
        (_, Value::Null) => Some("sent"),
        (_, s) if s == "" || s == "sent" => Some("sent"),
        (_, s) if s == "failed" => Some("failed"),
        _ => return bad("status письма — sent или failed"),
    };
    let own = link.mailbox.as_deref().unwrap_or_default().to_lowercase();
    let mut others = if direction == "incoming" {
        vec![from.address.clone()]
    } else {
        to.iter().chain(&cc).map(|p| p.address.clone()).collect()
    };
    others.retain(|a| *a != own);
    Ok(Input {
        id,
        direction,
        status,
        created_at: sent_at(&b["sent_at"])?,
        subject: b["subject"].as_str().map_or_else(String::new, |s| {
            cut(one_line(s).trim_matches(space), MAX_SUBJECT).to_owned()
        }),
        text: mail_text(&b["text"], &b["html"]),
        in_reply_to: message_id(&b["in_reply_to"]),
        references: id_list(&b["references"]),
        from,
        to,
        cc,
        others,
        error_text: (status == Some("failed"))
            .then(|| clean(&b["error"], 1000))
            .filter(|s| !s.is_empty()),
    })
}

/// Ключ «разговора» почты в окне чата: одна вкладка «Почта» на ящик подключения.
pub(crate) fn conv_key(
    db: &Connection,
    link: i64,
    mailbox: &str,
) -> rusqlite::Result<Option<String>> {
    let mailbox = if mailbox.is_empty() { "mail" } else { mailbox };
    thread_key(db, link, Some("email"), &mailbox.to_lowercase())
}

struct Known {
    id: i64,
    kind: String,
    direction: Option<String>,
    status: Option<String>,
    deal: Option<i64>,
    lead: Option<i64>,
    contact: Option<i64>,
    thread: Option<String>,
}

fn row(db: &Connection, sql: &str, link: i64, key: &str) -> rusqlite::Result<Option<Known>> {
    db.prepare_cached(sql)?
        .query_row(named_params! {"@link": link, "@external": key}, |r| {
            Ok(Known {
                id: r.get(0)?,
                kind: r.get(1)?,
                direction: r.get(2)?,
                status: r.get(3)?,
                deal: r.get(4)?,
                lead: r.get(5)?,
                contact: r.get(6)?,
                thread: r.get(7)?,
            })
        })
        .optional()
}

fn key_hit(db: &Connection, kind: &str, address: &str) -> rusqlite::Result<Option<i64>> {
    let hits = resolve::key_hits(db, kind, &[format!("email:{address}")])?;
    Ok(hits.first().copied())
}

// Первый адрес, который есть у контакта, затем у компании CRM.
fn known_address<'a>(db: &Connection, all: &'a [String]) -> rusqlite::Result<Option<&'a String>> {
    for kind in ["contact", "company"] {
        for address in all {
            if key_hit(db, kind, address)?.is_some() {
                return Ok(Some(address));
            }
        }
    }
    Ok(None)
}

// Цепочка письма: по номерам писем, на которые ответили (свежие первыми), затем по
// номеру цепочки. Второе в паре — письмо, на которое ответили.
fn find_thread(
    db: &Connection,
    link: i64,
    input: &Input,
) -> rusqlite::Result<Option<(Known, Option<i64>)>> {
    let mut ids: Vec<&String> = Vec::new();
    for id in input
        .in_reply_to
        .iter()
        .chain(input.references.iter().rev())
    {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    for id in ids {
        if let Some(found) = row(db, MAIL_BY_ID_SQL, link, id)?
            && found.kind == "email"
            && found.thread.as_deref().is_some_and(|t| !t.is_empty())
        {
            let reply = found.id;
            return Ok(Some((found, Some(reply))));
        }
    }
    let Some(root) = input.references.first().or(input.in_reply_to.as_ref()) else {
        return Ok(None);
    };
    Ok(row(db, THREAD_ROW_SQL, link, root)?.map(|found| (found, None)))
}

fn respond(status: u16, id: i64, deal: Option<i64>, lead: Option<i64>) -> JsonResponse {
    let body = match deal {
        Some(deal) => json!({"id": id, "deal_id": deal}),
        None => json!({"id": id, "inbox_lead_id": lead}),
    };
    JsonResponse::new(status, stringify(body))
}

fn ignored(reason: &str) -> JsonResponse {
    JsonResponse::new(202, stringify(json!({"ignored": reason})))
}

// Запись письма внутри точки сохранения Bridge::run.
pub(super) fn save(db: &Connection, link: &Row, b: &Value) -> Result<JsonResponse> {
    let input = input(link, b)?;
    if let Some(reason) = ignore_reason(input.direction, &input.from, &b["headers"]) {
        return Ok(ignored(reason));
    }
    if let Some(old) = row(db, MAIL_BY_ID_SQL, link.id, &input.id)? {
        return repeat(db, &input, &old);
    }
    let named = !b["deal_id"].is_null() || !b["contact_id"].is_null();
    // Цепочка годится, пока её сделка не в корзине.
    let thread = match if named {
        None
    } else {
        find_thread(db, link.id, &input)?
    } {
        Some(found)
            if found.0.lead.is_some()
                || db
                    .prepare_cached("SELECT 1 FROM deals WHERE id=? AND deleted_at IS NULL")?
                    .exists([found.0.deal])? =>
        {
            Some(found)
        }
        _ => None,
    };
    let known = known_address(db, &input.others)?;
    let peer = known.or(input.others.first());
    let (deal, lead, contact) = if let Some((thread, _)) = &thread {
        // Ответ в цепочку: та же сделка или заявка, контакт — по адресу, иначе контакт цепочки.
        let contact = match known {
            Some(address) => key_hit(db, "contact", address)?,
            None => None,
        };
        (thread.deal, thread.lead, contact.or(thread.contact))
    } else {
        // Незнакомый адрес: личный ящик не сохраняет, общий — заявка, если так настроено подключение.
        if known.is_none()
            && !named
            && (link.mail_personal
                || !link.mail_inbox
                || input.direction == "outgoing"
                || input.others.is_empty())
        {
            return Ok(ignored("unknown"));
        }
        let target = resolve::resolve(
            db,
            &Link {
                id: link.id,
                name: link.name.clone(),
                pipeline: link.pipeline,
            },
            &Event {
                peer: peer.map_or("", String::as_str),
                channel: Some("email"),
                deal: &b["deal_id"],
                contact: &b["contact_id"],
                peer_name: &Value::Null,
            },
        )?;
        (target.deal, target.lead, target.contact)
    };
    let created_at = input.created_at.clone().unwrap_or_else(sql_now);
    let key = thread
        .as_ref()
        .and_then(|(t, _)| t.thread.as_ref().filter(|t| !t.is_empty()))
        .or(input.references.first())
        .or(input.in_reply_to.as_ref())
        .unwrap_or(&input.id);
    let mut user = resolve::find_manager(db, &b["manager"])?;
    if user.is_none() && input.direction == "outgoing" && link.mail_personal {
        user = resolve::find_manager(db, &json!(link.mail_owner))?;
    }
    let meta = json!({
        "from": input.from,
        "to": input.to,
        "cc": input.cc,
        "message_id": input.id,
        "in_reply_to": input.in_reply_to,
        "references": input.references,
    });
    db.prepare_cached(INSERT_SQL)?.execute(named_params! {
        "@deal_id": deal,
        "@inbox_lead_id": lead,
        "@user_id": user,
        "@direction": input.direction,
        "@subject": input.subject,
        "@body": input.text,
        "@created_at": created_at,
        "@integration_id": link.id,
        "@external_id": input.id,
        "@peer": peer,
        "@conv_key": conv_key(db, link.id, link.mailbox.as_deref().unwrap_or_default())?,
        "@contact_id": contact,
        "@status": input.status,
        "@thread_key": key,
        "@meta_json": stringify(meta),
        "@reply_to_id": thread.as_ref().and_then(|(_, reply)| *reply),
        // Новое — только входящее письмо.
        "@seen_at": (input.direction != "incoming").then_some(&created_at),
        "@error_text": input.error_text,
    })?;
    let id = db.last_insert_rowid();
    let mut response = respond(201, id, deal, lead);
    response.comms = vec![comms_event("new", id, deal, lead, None)];
    Ok(response)
}

// Тот же Message-ID ещё раз: копия своего письма из ящика поднимает статус до «отправлено».
fn repeat(db: &Connection, input: &Input, old: &Known) -> Result<JsonResponse> {
    if old.kind != "email" {
        return Ok(error(409, "message_id уже занят событием другого вида"));
    }
    let mut response = respond(200, old.id, old.deal, old.lead);
    if old.direction.as_deref() == Some("outgoing")
        && input.status == Some("sent")
        && old.status.as_deref() != Some("sent")
    {
        db.prepare_cached("UPDATE deal_communications SET status=?,error_text=NULL WHERE id=?")?
            .execute(params![input.status, old.id])?;
        response.comms = vec![comms_event("status", old.id, old.deal, old.lead, None)];
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_follow_node() {
        let one = |v: Value| parse_address(&v).map(|p| (p.name, p.address));
        let pair = |a: &str, b: &str| Some((a.to_owned(), b.to_owned()));
        assert_eq!(
            one(json!("Ирина <Irina@Firma.ru> ")),
            pair("Ирина", "irina@firma.ru")
        );
        assert_eq!(one(json!("\" И. \" <a@b.c>")), pair("И.", "a@b.c"));
        assert_eq!(one(json!("\" <a@b.c>")), pair("\"", "a@b.c"));
        assert_eq!(one(json!("a@b.c")), pair("", "a@b.c"));
        assert_eq!(
            one(json!({"name": "И\u{1}", "address": " A@b.c "})),
            pair("И", "a@b.c")
        );
        for wrong in [
            "a@b",
            "a@.b",
            "a@b.",
            "a b@c.d",
            "a@b@c.d",
            "<a@b.c",
            "x\ny <a@b.c>",
        ] {
            assert_eq!(one(json!(wrong)), None, "{wrong}");
        }
        assert!(is_address("a@b..c"));
        assert!(!is_address(&format!("{}@b.c", "a".repeat(65))));
        let list = address_list(&json!("\"Петров, И\" <a@b.c>; A@b.c,,d@e.f"), "to", 50).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "Петров, И");
        assert!(address_list(&json!(5), "to", 50).is_err());
        assert!(address_list(&json!([null]), "to", 50).is_err());
        assert!(address_list(&json!("a@b.c,,"), "to", 2).is_err());
    }

    #[test]
    fn ids_follow_node() {
        assert_eq!(message_id(&json!(" < a@b > ")).as_deref(), Some("a@b"));
        assert_eq!(message_id(&json!("a b")), None);
        assert_eq!(message_id(&json!("<a")), None);
        assert_eq!(id_list(&json!("<a@x><b@y> мусор <a@x>")), ["a@x", "b@y"]);
        assert_eq!(id_list(&json!("a@x  b@y")), ["a@x", "b@y"]);
        let long = (0..30).map(|n| n.to_string()).collect::<Vec<_>>();
        let short = id_list(&json!(long));
        assert_eq!(short.len(), MAX_REFERENCES);
        assert_eq!((short[0].as_str(), short[1].as_str()), ("0", "11"));
    }

    #[test]
    fn html_becomes_text() {
        let text = |s: &str| html_to_text(s);
        assert_eq!(
            text("<style>a{}</STYLE ><p>Раз&nbsp;два</p><br/>&lt;b&gt;<li class=x>п</li>"),
            "Раз\u{a0}два\n\n<b>• п"
        );
        assert_eq!(text("<header>x</header><head>y</head>z"), "xz");
        assert_eq!(text("<script>1<script>2</script>3</script>4"), "34");
        assert_eq!(text("<title>a<style>b"), "ab");
        assert_eq!(text("&#x41;&#0;&#xd800;&#1114112;&foo;&AMP;"), "A&foo;&");
        assert_eq!(text("a<!-- <b> -->b<!-- c"), "ab<!-- c");
        // Незакрытые теги не делают разбор квадратичным.
        let start = std::time::Instant::now();
        text(&"<script".repeat(200_000));
        assert!(start.elapsed().as_secs() < 5);
    }

    #[test]
    fn subjects_and_cuts() {
        // Правило темы одно с браузером: те же примеры у src/mail-subject.js (tests/mail-view.test.js).
        let examples = include_str!("../../fixtures/reply-subjects.json");
        for (subject, expected) in serde_json::from_str::<Vec<(String, String)>>(examples).unwrap()
        {
            assert_eq!(reply_subject(&subject), expected);
        }
        assert_eq!(cut("аб😀в", 3), "аб");
        assert_eq!(cut("аб😀в", 4), "аб😀");
        assert!(robot("no-reply+x@y.z") && robot("bounce@y.z") && !robot("noreplyx@y.z"));
    }
}
