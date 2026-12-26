//! Куда привязать звонок или сообщение подключения:
//! к сделке, к заявке «Входящих» и к менеджеру по его номеру.
//! Права здесь не считаются: событие приходит от подключения, ключ проверил маршрут.
use super::{bridge::Stop, peer_key, peer_phones, thread_key};
use crate::{query::truncate, records::values, space};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, named_params, params};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

type Result<T> = std::result::Result<T, Stop>;

pub(super) struct Link {
    pub id: i64,
    pub name: Option<String>,
    pub pipeline: Option<i64>,
}

#[derive(Default)]
pub(super) struct Target {
    pub deal: Option<i64>,
    pub lead: Option<i64>,
    pub chat: Option<i64>,
    pub contact: Option<i64>,
}

pub(super) struct Event<'a> {
    pub peer: &'a str,
    pub channel: Option<&'a str>,
    pub deal: &'a Value,
    pub contact: &'a Value,
    pub peer_name: &'a Value,
}

// Запись контакта или компании: только поля, которые читает заявка.
#[derive(Default)]
struct Card {
    id: i64,
    name: Option<String>,
    phone: Option<String>,
    email: Option<String>,
}

// validId: Number(v) — безопасное целое больше нуля.
fn valid_id(v: &Value) -> Option<i64> {
    let n = values::number(v);
    (n > 0. && n.fract() == 0. && n <= 9_007_199_254_740_991.).then_some(n as i64)
}

// JavaScript: a || b для строк из базы.
fn or(a: &Option<String>) -> Option<&str> {
    a.as_deref().filter(|s| !s.is_empty())
}

fn clean(s: &str, max: usize) -> String {
    truncate(s.trim_matches(space), max)
}

const CONTACT_DEAL_SQL: &str = "SELECT d.id, dc.contact_id contact_id
  FROM deal_contacts dc INDEXED BY idx_deal_contacts_contact
  JOIN deals d ON d.id=dc.deal_id
  JOIN stages s ON s.id=d.stage_id
  JOIN pipelines p ON p.id=s.pipeline_id
  WHERE dc.contact_id IN (SELECT value FROM json_each(@ids)) AND d.deleted_at IS NULL
  ORDER BY (s.kind='active' AND p.archived_at IS NULL) DESC, d.updated_at DESC, d.id DESC LIMIT 1";
const COMPANY_DEAL_SQL: &str = "SELECT d.id
  FROM deals d INDEXED BY idx_deals_company_live
  JOIN stages s ON s.id=d.stage_id
  JOIN pipelines p ON p.id=s.pipeline_id
  WHERE d.company_id IN (SELECT value FROM json_each(@ids)) AND d.deleted_at IS NULL
  ORDER BY (s.kind='active' AND p.archived_at IS NULL) DESC, d.updated_at DESC, d.id DESC LIMIT 1";
const PENDING_LEAD_SQL: &str = "SELECT id FROM inbox_leads INDEXED BY idx_inbox_peer_pending
  WHERE peer_key=@key AND status='pending' ORDER BY id DESC LIMIT 1";

pub(super) const LEADS_PER_MINUTE: usize = 60;
pub(super) const FLOOD_MARK: &str =
    "Много звонков подряд: события с новых номеров сверх 60 в минуту собраны в этой заявке";
const NO_LINK_PIPELINE: &str = " (воронка подключения не найдена)";

// Поток звонков с незнакомых номеров: время новых заявок подключения за минуту и
// номер последней. В памяти процесса, как в Node: после перезапуска счёт заново.
// Подключение → (время новых заявок за минуту, последняя заявка).
type Flood = HashMap<i64, (Vec<i64>, Option<i64>)>;
static FLOOD: LazyLock<Mutex<Flood>> = LazyLock::new(Mutex::default);

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn live(db: &Connection, table: &str, id: Option<i64>) -> rusqlite::Result<Option<Card>> {
    let Some(id) = id else { return Ok(None) };
    let (name, phone, email) = if table == "deals" {
        ("name", "NULL", "NULL")
    } else {
        ("name", "phone", "email")
    };
    db.prepare_cached(&format!(
        "SELECT id,{name},{phone},{email} FROM {table} WHERE id=? AND deleted_at IS NULL"
    ))?
    .query_row([id], |r| {
        Ok(Card {
            id: r.get(0)?,
            name: r.get(1)?,
            phone: r.get(2)?,
            email: r.get(3)?,
        })
    })
    .optional()
}

pub(super) fn key_hits(db: &Connection, kind: &str, keys: &[String]) -> rusqlite::Result<Vec<i64>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    db.prepare_cached(
        "SELECT DISTINCT k.entity_id FROM json_each(@keys) j
  CROSS JOIN entity_keys k ON k.kind=@kind AND k.key=j.value
  ORDER BY k.entity_id",
    )?
    .query_map(
        named_params! {"@keys": serde_json::to_string(keys).unwrap_or_default(), "@kind": kind},
        |r| r.get(0),
    )?
    .collect()
}

// peerKeys: ключи дублей собеседника. У почты это адрес, у остальных — телефоны.
fn peer_keys(channel: Option<&str>, peer: &str, phones: &[String]) -> Vec<String> {
    if channel == Some("email") {
        return crate::sql::duplicates::emails(&peer.to_lowercase())
            .map(|a| format!("email:{a}"))
            .collect();
    }
    phones.iter().map(|p| format!("phone:{p}")).collect()
}

// Контакты собеседника: channel_peers, затем телефон, у почты — адрес.
fn peer_contacts(
    db: &Connection,
    link: i64,
    channel: Option<&str>,
    peer: &str,
    phones: &[String],
) -> rusqlite::Result<Vec<i64>> {
    if let Some(channel) = channel.filter(|c| !c.is_empty())
        && !peer.is_empty()
        && let Some(known) = db
            .prepare_cached(
                "SELECT cp.contact_id FROM channel_peers cp
  JOIN contacts c ON c.id=cp.contact_id AND c.deleted_at IS NULL
  WHERE cp.integration_id=@link AND cp.channel=@channel AND cp.peer=@peer",
            )?
            .query_row(
                named_params! {"@link": link, "@channel": channel, "@peer": peer},
                |r| r.get(0),
            )
            .optional()?
    {
        return Ok(vec![known]);
    }
    key_hits(db, "contact", &peer_keys(channel, peer, phones))
}

// Воронка заявки: воронка подключения; удалена или в архиве — первая рабочая
// и пометка в источнике, чтобы это было видно во «Входящих».
fn lead_pipeline(db: &Connection, link: &Link) -> rusqlite::Result<(Option<i64>, Option<String>)> {
    if let Some(id) = link.pipeline.filter(|p| *p != 0)
        && let Some(own) = db
            .prepare_cached("SELECT id FROM pipelines WHERE id=? AND archived_at IS NULL")?
            .query_row([id], |r| r.get::<_, i64>(0))
            .optional()?
    {
        return Ok((Some(own), link.name.clone()));
    }
    let first = db
        .prepare_cached(
            "SELECT id FROM pipelines WHERE archived_at IS NULL ORDER BY sort_order, id LIMIT 1",
        )?
        .query_row([], |r| r.get(0))
        .optional()?;
    let name = link.name.as_deref().unwrap_or("").trim_matches(space);
    let room = 255 - NO_LINK_PIPELINE.encode_utf16().count();
    Ok((first, Some(truncate(name, room) + NO_LINK_PIPELINE)))
}

fn flood_lead(db: &Connection, link: i64) -> rusqlite::Result<Option<i64>> {
    let now = now_ms();
    let last = {
        let mut flood = FLOOD.lock().unwrap();
        let Some(entry) = flood.get_mut(&link) else {
            return Ok(None);
        };
        entry.0.retain(|at| now - at < 60_000);
        if entry.0.len() < LEADS_PER_MINUTE {
            return Ok(None);
        }
        entry.1
    };
    let changed = db.execute(
        "UPDATE inbox_leads SET message=CASE WHEN instr(message,@mark)>0 THEN message
  WHEN message='' THEN @mark ELSE message || char(10) || @mark END WHERE id=@id AND status='pending'",
        named_params! {"@id": last, "@mark": FLOOD_MARK},
    )?;
    Ok(if changed > 0 { last } else { None })
}

fn count_lead(link: i64, id: i64) {
    let mut flood = FLOOD.lock().unwrap();
    let entry = flood.entry(link).or_default();
    entry.0.push(now_ms());
    let extra = entry.0.len().saturating_sub(LEADS_PER_MINUTE);
    entry.0.drain(..extra);
    entry.1 = Some(id);
}

// leadFields + insertInboxLead.
fn insert_lead(db: &Connection, f: &Value) -> rusqlite::Result<i64> {
    let text = |k: &str, max| clean(f[k].as_str().unwrap_or(""), max);
    let title = text("title", 255);
    let source = text("source", 255);
    db.execute(
        "INSERT INTO inbox_leads (pipeline_id,title,contact_name,company_name,phone,email,website,source,message,peer_key,contact_id)
         VALUES (?,?,?,?,?,?,?,?,?,?,?)",
        params![
            valid_id(&f["pipeline_id"]),
            if title.is_empty() { "Заявка".into() } else { title },
            text("contact_name", 255),
            text("company_name", 255),
            text("phone", 80),
            crate::sql::search::lower(&text("email", 254)),
            "",
            if source.is_empty() { f["default"].as_str().unwrap_or("").into() } else { source },
            "",
            f["peer_key"].as_str(),
            f["contact_id"].as_i64(),
        ],
    )?;
    Ok(db.last_insert_rowid())
}

// Неразобранная заявка этого собеседника или новая (сверх предела подключения — его последняя).
fn inbox_lead(
    db: &Connection,
    link: &Link,
    channel: Option<&str>,
    peer: &str,
    phones: &[String],
    who: (Option<&Card>, Option<&Card>, &str),
) -> Result<i64> {
    let (contact, company, name) = who;
    let handle = peer.trim_matches(space);
    let key = peer_key(link.id, channel, peer, contact.map(|c| c.id));
    let pending: Option<i64> = db
        .prepare_cached(PENDING_LEAD_SQL)?
        .query_row(named_params! {"@key": key}, |r| r.get(0))
        .optional()?;
    if let Some(id) = pending {
        // Контакт появился, пока заявка ждала: заявка его запоминает.
        if let Some(c) = contact {
            db.execute(
                "UPDATE inbox_leads SET contact_id=? WHERE id=? AND contact_id IS NULL",
                (c.id, id),
            )?;
        }
        return Ok(id);
    }
    if let Some(id) = flood_lead(db, link.id)? {
        return Ok(id);
    }
    let (pipeline, source) = lead_pipeline(db, link)?;
    let Some(pipeline) = pipeline else {
        return Err(Stop::refuse(400, "Нет воронки для заявки"));
    };
    let phone = match phones.first() {
        Some(p) => format!("+{p}"),
        None => contact
            .and_then(|c| or(&c.phone))
            .or_else(|| company.and_then(|c| or(&c.phone)))
            .unwrap_or("")
            .to_owned(),
    };
    let who = contact
        .and_then(|c| or(&c.name))
        .or_else(|| company.and_then(|c| or(&c.name)))
        .or(Some(name).filter(|s| !s.is_empty()))
        .or(Some(phone.as_str()).filter(|s| !s.is_empty()))
        .unwrap_or(handle);
    let kind = match channel {
        Some("email") => "Письмо",
        Some(c) if !c.is_empty() => "Сообщение",
        _ => "Звонок",
    };
    let email = contact
        .and_then(|c| or(&c.email))
        .or_else(|| company.and_then(|c| or(&c.email)))
        .unwrap_or(if channel == Some("email") { handle } else { "" });
    let id = insert_lead(
        db,
        &json!({
            "pipeline_id": pipeline,
            "title": format!("{kind}: {who}"),
            "contact_name": contact.and_then(|c| or(&c.name)).unwrap_or(if company.is_some() { "" } else { name }),
            "company_name": if contact.is_some() { "" } else { company.and_then(|c| or(&c.name)).unwrap_or("") },
            "phone": phone,
            "email": email,
            "source": source,
            "default": "Подключение",
            "peer_key": key,
            "contact_id": contact.map(|c| c.id),
        }),
    )?;
    count_lead(link.id, id);
    Ok(id)
}

pub(super) fn resolve(db: &Connection, link: &Link, e: &Event<'_>) -> Result<Target> {
    let phones = peer_phones(e.channel, e.peer);
    let name = e.peer_name.as_str().map_or("", |s| s.trim_matches(space));
    let mut contact = None;
    if !e.contact.is_null() {
        contact = live(db, "contacts", valid_id(e.contact))?;
        if contact.is_none() {
            return Err(Stop::refuse(400, "Контакт не найден"));
        }
    }
    if !e.deal.is_null() {
        let Some(deal) = live(db, "deals", valid_id(e.deal))? else {
            return Err(Stop::refuse(400, "Сделка не найдена"));
        };
        let known = match &contact {
            Some(c) => Some(c.id),
            None => peer_contacts(db, link.id, e.channel, e.peer, &phones)?
                .first()
                .copied(),
        };
        return Ok(Target {
            deal: Some(deal.id),
            contact: known,
            ..Target::default()
        });
    }
    if contact.is_none() && e.peer.trim_matches(space).is_empty() {
        return Err(Stop::refuse(400, "Не указан собеседник"));
    }
    // Диалог Telegram до ручного создания заявки. Старые заявки продолжают получать свою переписку.
    static TG_CHANNEL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(tg_personal|telegram)(_\d+)?$").unwrap());
    static TG_PEER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^tg@\d+\.[gs]?\d+$").unwrap());
    let standalone = TG_CHANNEL.is_match(e.channel.unwrap_or("null")) && TG_PEER.is_match(e.peer);
    let conv = if standalone {
        thread_key(db, link.id, e.channel, e.peer)?
    } else {
        None
    };
    let key = peer_key(link.id, e.channel, e.peer, None);
    if let Some(conv) = &conv
        && let Some((room, person)) = db
            .prepare_cached("SELECT id,contact_id FROM chat_rooms WHERE conv_key=?")?
            .query_row([conv], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?))
            })
            .optional()?
    {
        return Ok(Target {
            chat: Some(room),
            contact: person,
            ..Target::default()
        });
    }
    let contact_ids = match &contact {
        Some(c) => vec![c.id],
        None => peer_contacts(db, link.id, e.channel, e.peer, &phones)?,
    };
    let ids = serde_json::to_string(&contact_ids).unwrap_or_default();
    let contact_deal = |db: &Connection| -> rusqlite::Result<Option<(i64, Option<i64>)>> {
        db.prepare_cached(CONTACT_DEAL_SQL)?
            .query_row(named_params! {"@ids": ids}, |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
    };
    if let Some(conv) = conv
        && !db
            .prepare_cached(PENDING_LEAD_SQL)?
            .exists(named_params! {"@key": key})?
    {
        if !contact_ids.is_empty()
            && let Some((deal, person)) = contact_deal(db)?
        {
            return Ok(Target {
                deal: Some(deal),
                contact: person,
                ..Target::default()
            });
        }
        let (pipeline, source) = lead_pipeline(db, link)?;
        let Some(pipeline) = pipeline else {
            return Err(Stop::refuse(400, "Нет доступной воронки для диалога"));
        };
        let person = match contact {
            Some(c) => Some(c),
            None => live(db, "contacts", contact_ids.first().copied())?,
        };
        let label = person
            .as_ref()
            .and_then(|p| or(&p.name))
            .or(Some(name).filter(|s| !s.is_empty()))
            .unwrap_or("Telegram")
            .to_owned();
        let source = source
            .filter(|s| !s.is_empty())
            .unwrap_or("Telegram".into());
        let source = match source.strip_prefix("Telegram Personal") {
            Some(rest) => format!("Telegram{rest}"),
            None => source,
        };
        let title = clean(&format!("Сообщение: {label}"), 255);
        let source = clean(&source, 255);
        db.execute(
            "INSERT INTO chat_rooms(conv_key,peer_key,pipeline_id,title,contact_name,source,contact_id)
      VALUES (?,?,?,?,?,?,?)",
            params![
                conv,
                key,
                pipeline,
                if title.is_empty() { "Заявка".into() } else { title },
                clean(&label, 255),
                if source.is_empty() { "Telegram".into() } else { source },
                person.as_ref().map(|p| p.id)
            ],
        )?;
        return Ok(Target {
            chat: Some(db.last_insert_rowid()),
            contact: person.map(|p| p.id),
            ..Target::default()
        });
    }
    if !contact_ids.is_empty() {
        if let Some((deal, person)) = contact_deal(db)? {
            return Ok(Target {
                deal: Some(deal),
                contact: person,
                ..Target::default()
            });
        }
        let person = match contact {
            Some(c) => c,
            // Ключи дублей есть только у живых записей.
            None => live(db, "contacts", contact_ids.first().copied())?
                .ok_or(Stop::Sql(rusqlite::Error::QueryReturnedNoRows))?,
        };
        let lead = inbox_lead(
            db,
            link,
            e.channel,
            e.peer,
            &phones,
            (Some(&person), None, name),
        )?;
        return Ok(Target {
            lead: Some(lead),
            contact: Some(person.id),
            ..Target::default()
        });
    }
    let companies = key_hits(db, "company", &peer_keys(e.channel, e.peer, &phones))?;
    if !companies.is_empty() {
        let found: Option<i64> = db
            .prepare_cached(COMPANY_DEAL_SQL)?
            .query_row(
                named_params! {"@ids": serde_json::to_string(&companies).unwrap_or_default()},
                |r| r.get(0),
            )
            .optional()?;
        if let Some(deal) = found {
            return Ok(Target {
                deal: Some(deal),
                ..Target::default()
            });
        }
        let company = live(db, "companies", companies.first().copied())?;
        let lead = inbox_lead(
            db,
            link,
            e.channel,
            e.peer,
            &phones,
            (None, company.as_ref(), name),
        )?;
        return Ok(Target {
            lead: Some(lead),
            ..Target::default()
        });
    }
    let lead = inbox_lead(db, link, e.channel, e.peer, &phones, (None, None, name))?;
    Ok(Target {
        lead: Some(lead),
        ..Target::default()
    })
}

// Автор записи: включённый сотрудник (не гость) по почте или номеру; иначе «Система».
pub(super) fn find_manager(db: &Connection, manager: &Value) -> rusqlite::Result<Option<i64>> {
    const ENABLED: &str =
        "u.disabled_at IS NULL AND (u.access_until IS NULL OR u.access_until>@now)
  AND NOT EXISTS (SELECT 1 FROM roles r WHERE r.id=u.role_id AND r.kind='guest')";
    let now = now_ms() / 1000;
    let text = manager.as_str().map_or("", |s| s.trim_matches(space));
    if text.contains('@') {
        return db
            .prepare_cached(&format!(
                "SELECT u.id FROM users u WHERE lower(u.email)=@email AND {ENABLED}"
            ))?
            .query_row(
                named_params! {"@email": crate::sql::search::lower(text), "@now": now},
                |r| r.get(0),
            )
            .optional();
    }
    let id =
        if manager.is_number() || (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())) {
            valid_id(manager)
        } else {
            None
        };
    let Some(id) = id else { return Ok(None) };
    db.prepare_cached(&format!(
        "SELECT u.id FROM users u WHERE u.id=@id AND {ENABLED}"
    ))?
    .query_row(named_params! {"@id": id, "@now": now}, |r| r.get(0))
    .optional()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Сам предел и пометку на настоящем потоке звонков проверяет tests/comms-load.test.js.
    #[test]
    fn flood_counts_one_minute() -> rusqlite::Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE inbox_leads (id INTEGER PRIMARY KEY, message TEXT, status TEXT);
             INSERT INTO inbox_leads VALUES (7, '', 'pending')",
        )?;
        // Счёт общий на процесс тестов: номер подключения берём свой.
        let link = -61;
        let start = |ago: i64| {
            let entry = (vec![now_ms() - ago; LEADS_PER_MINUTE], Some(7));
            FLOOD.lock().unwrap().insert(link, entry);
        };
        start(50_000);
        assert_eq!(flood_lead(&db, link)?, Some(7));
        start(61_000);
        assert_eq!(flood_lead(&db, link)?, None);
        // Старые отметки забыты: новая заявка начинает счёт с единицы.
        count_lead(link, 8);
        let flood = FLOOD.lock().unwrap();
        assert_eq!((flood[&link].0.len(), flood[&link].1), (1, Some(8)));
        Ok(())
    }
}
