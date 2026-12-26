//! Очистка переписки отключённого рабочего аккаунта Telegram внутри одной CRM. Сеансы и сам Telegram не меняются.
//! Применение требует отпечаток из предпросмотра: оно сработает, только если
//! состав переписки с тех пор не изменился.
use super::{Result, open};
use crate::response::{object, stringify};
use rusqlite::{
    Connection,
    TransactionBehavior::{Deferred, Immediate},
    named_params,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, path::Path};

fn check(ok: bool, reason: &str) -> Result<()> {
    ok.then_some(()).ok_or_else(|| reason.into())
}

fn account(channel: &str) -> bool {
    channel.strip_prefix("tg_personal_").is_some_and(|id| {
        (1..=16).contains(&id.len())
            && !id.starts_with('0')
            && id.bytes().all(|c| c.is_ascii_digit())
    })
}

struct Preview {
    ids: String,
    leads: String,
    rooms: String,
    messages: usize,
    in_deals: usize,
    lead_count: usize,
    room_count: usize,
    dialogs: i64,
    other: i64,
    fingerprint: String,
}

impl Preview {
    fn report(&self) -> Value {
        json!({
            "dialogs": self.dialogs,
            "other": self.other,
            "messages": self.messages,
            "dealMessages": self.in_deals,
            "autoLeads": self.lead_count,
            "rooms": self.room_count,
            "fingerprint": self.fingerprint,
        })
    }
}

fn preview(db: &Connection, channel: &str) -> Result<Preview> {
    check(account(channel), "Нужен канал рабочего аккаунта")?;
    let links: Vec<(i64, bool)> = db
        .prepare(
            "SELECT id,active FROM integration_links l WHERE kind='messaging' AND EXISTS (
               SELECT 1 FROM json_each(l.channels_json) j
               WHERE CASE WHEN j.type='text' THEN j.value ELSE j.value->>'code' END=?)",
        )?
        .query_map([channel], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let [(link, false)] = links[..] else {
        return Err("Нужно одно отключённое подключение этого канала".into());
    };
    let messages: Vec<Value> = db
        .prepare(
            "SELECT id,chat_id,inbox_lead_id,deal_id,conv_key FROM deal_communications
             WHERE integration_id=? AND channel=? AND kind='message' AND source='integration' ORDER BY id",
        )?
        .query_map((link, channel), object)?
        .collect::<rusqlite::Result<_>>()?;
    let ids = stringify(messages.iter().map(|m| &m["id"]).collect::<Vec<_>>());
    // Заявки, которые CRM завела сама из первого сообщения и которых никто не касался.
    let leads: Vec<i64> = db
        .prepare(
            "SELECT id FROM inbox_leads l
             WHERE id IN (SELECT inbox_lead_id FROM deal_communications WHERE id IN (SELECT value FROM json_each(@ids)))
             AND l.status='pending' AND l.created_by IS NULL AND l.form_id IS NULL AND l.deal_id IS NULL
             AND l.contact_id IS NULL AND l.resolved_by IS NULL AND l.message='' AND l.repeats=0
             AND l.phone='' AND l.website='' AND l.email='' AND l.company_name='' AND l.title LIKE 'Сообщение:%'
             AND l.peer_key GLOB @prefix
             AND NOT EXISTS(SELECT 1 FROM deal_communications c WHERE c.inbox_lead_id=l.id
               AND c.id NOT IN (SELECT value FROM json_each(@ids)))
             AND NOT EXISTS(SELECT 1 FROM api_idempotency WHERE lead_id=l.id) ORDER BY l.id",
        )?
        .query_map(
            named_params! {"@ids": ids, "@prefix": format!("{link}:{channel}:tg@*")},
            |r| r.get(0),
        )?
        .collect::<rusqlite::Result<_>>()?;
    let mut seen = HashSet::new();
    let rooms: Vec<i64> = messages
        .iter()
        .filter_map(|m| m["chat_id"].as_i64())
        .filter(|id| *id != 0 && seen.insert(*id))
        .collect();
    let count = |sql: &str| db.query_row(sql, (channel, link), |r| r.get::<_, i64>(0));
    Ok(Preview {
        dialogs: count("SELECT count(*) FROM comms_chats WHERE channel=? AND integration_id=?")?,
        other: count("SELECT count(*) FROM comms_chats WHERE channel<>? OR integration_id<>?")?,
        fingerprint: format!(
            "{:x}",
            Sha256::digest(stringify(json!([channel, link, messages, leads])))
        ),
        messages: messages.len(),
        in_deals: messages
            .iter()
            .filter(|m| m["deal_id"].as_i64().is_some_and(|id| id != 0))
            .count(),
        lead_count: leads.len(),
        room_count: rooms.len(),
        leads: stringify(leads),
        rooms: stringify(rooms),
        ids,
    })
}

fn remove(db: &Connection, channel: &str, confirm: &str) -> Result<Value> {
    let plan = preview(db, channel)?;
    check(
        confirm == plan.fingerprint && plan.messages > 0,
        "Состав диалогов изменился или нет сообщений",
    )?;
    check(plan.in_deals == 0, "Есть переписка в сделках")?;
    // Не оставляем текст сообщений и заявки в очереди повторной отправки. Отбор по типу, каналу и ID.
    db.execute(
        "DELETE FROM webhook_events WHERE
         (event_type IN ('message.send','telegram.read') AND json_extract(payload_json,'$.channel')=@channel
          AND json_extract(payload_json,'$.id') IN (SELECT value FROM json_each(@ids)))
         OR (event_type='lead.created' AND json_extract(payload_json,'$.id') IN (SELECT value FROM json_each(@leads))
           AND json_extract(payload_json,'$.source')=(SELECT source FROM inbox_leads WHERE id=json_extract(payload_json,'$.id')))",
        named_params! {"@channel": channel, "@ids": plan.ids, "@leads": plan.leads},
    )?;
    let within = "IN (SELECT value FROM json_each(?))";
    let removed = db.execute(
        &format!("DELETE FROM deal_communications WHERE id {within}"),
        [&plan.ids],
    )?;
    check(removed == plan.messages, "Число сообщений изменилось")?;
    for table in ["search_index", "search_dirty"] {
        db.execute(
            &format!(
                "DELETE FROM {table} WHERE entity_type='communication' AND entity_id {within}"
            ),
            [&plan.ids],
        )?;
    }
    let leads = db.execute(
        &format!(
            "DELETE FROM inbox_leads WHERE id {within}
             AND NOT EXISTS(SELECT 1 FROM deal_communications WHERE inbox_lead_id=inbox_leads.id)"
        ),
        [&plan.leads],
    )?;
    let rooms = db.execute(
        &format!(
            "DELETE FROM chat_rooms WHERE id {within}
             AND NOT EXISTS(SELECT 1 FROM deal_communications WHERE chat_id=chat_rooms.id)"
        ),
        [&plan.rooms],
    )?;
    check(
        leads == plan.lead_count && rooms == plan.room_count,
        "Есть другие связанные записи",
    )?;
    let after = preview(db, channel)?;
    check(
        after.dialogs == 0 && after.messages == 0 && plan.other == after.other,
        "Список диалогов не совпал",
    )?;
    let broken = db.prepare("PRAGMA foreign_key_check")?.exists([])?;
    check(!broken, "Нарушена целостность ссылок")?;
    Ok(json!({"removed": plan.report(), "remaining": after.dialogs, "other": after.other}))
}

/// Без отпечатка — только предпросмотр. Ошибка откатывает всё.
pub fn clear(path: &Path, channel: &str, confirm: Option<&str>) -> Result<Value> {
    let mut db = open(path, confirm.is_some())?;
    let Some(confirm) = confirm else {
        let tx = db.transaction_with_behavior(Deferred)?;
        return Ok(preview(&tx, channel)?.report());
    };
    let tx = db.transaction_with_behavior(Immediate)?;
    let done = remove(&tx, channel, confirm)?;
    tx.commit()?;
    Ok(done)
}
