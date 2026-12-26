//! Рассылки по перепискам мессенджеров: отбор получателей
//! и такт очереди.
//! Маршруты — records/mailings.rs. В очереди хранится ключ разговора, но не
//! адрес клиента: адрес берём из последнего входящего перед самой отправкой.
use super::{
    autoreply::{MAX_TEXT, fill},
    bridge::{Stop, iso_ms, truthy},
    channels_of, enqueue, now_ms, reserve,
};
use crate::{
    access::{Policy, Record, Scope, present::Kind},
    auth,
    response::object,
};
use chrono::{DateTime, Utc};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, Result, Statement, named_params, params, types};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::LazyLock};

pub(crate) const MAX_RECIPIENTS: usize = 2000;
const DAY: i64 = 86_400_000;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

// ACCOUNT_SQL + accountFor: подключение рассылки глазами её автора.
const ACCOUNT_SQL: &str = "SELECT l.id,l.name,l.channels_json,l.webhook_endpoint_id,(NOT EXISTS (SELECT 1 FROM messenger_senders WHERE integration_id=l.id)
  OR EXISTS (SELECT 1 FROM messenger_senders WHERE integration_id=l.id AND user_id=@user)) can_send,
  (l.active=1 AND w.active=1 AND EXISTS(SELECT 1 FROM json_each(w.events_json) WHERE value='message.send')) connected
  FROM integration_links l LEFT JOIN webhook_endpoints w ON w.id=l.webhook_endpoint_id WHERE l.kind='messaging' AND l.id=@id";
const DUE_SQL: &str =
    "SELECT * FROM mailings WHERE state='running' AND next_ms<=? ORDER BY next_ms,id LIMIT 1";
const NEXT_SQL: &str =
    "SELECT seq,deal_id,contact_id,conv_key,message_id,sent_ms FROM mailing_recipients
  WHERE mailing_id=? AND status=? ORDER BY seq LIMIT 1";
const INSERT_SQL: &str = "INSERT INTO deal_communications
  (deal_id,user_id,kind,direction,subject,body,created_at,source,integration_id,channel,peer,conv_key,contact_id,status,seen_at)
  VALUES (@deal_id,@creator_id,'message','outgoing','mailing',@body,@at,'integration',@integration_id,@channel,@peer,
    @conv_key,@contact_id,'pending',@at)";

// Отбор и повторная проверка перед отправкой используют одно условие для входящего.
const INCOMING: &str = "SELECT i.id FROM deal_communications i INDEXED BY idx_deal_communications_conv
  WHERE i.deal_id=t.place AND i.conv_key=t.conv_key AND i.integration_id=t.integration_id AND i.channel=t.channel
  AND i.kind='message' AND i.source='integration' AND i.direction='incoming' AND i.peer<>''
  ORDER BY i.id DESC LIMIT 1";
const CONTACT: &str = "COALESCE(m.contact_id,last.contact_id,d.contact_id)";
const CHAT: &str = "CROSS JOIN deals d ON d.id=t.place
  CROSS JOIN deal_communications last ON last.id=t.last_id";

pub(crate) struct Account {
    channels: Option<String>,
    endpoint: Option<i64>,
    pub(crate) can_send: bool,
    pub(crate) connected: bool,
}

impl Account {
    pub(crate) fn has_channel(&self, channel: &Value) -> bool {
        channels_of(self.channels.as_deref().unwrap_or(""))
            .iter()
            .any(|c| c.get("code") == Some(channel))
    }
}

pub(crate) fn account_for(db: &Connection, user: i64, link: &Value) -> Result<Option<Account>> {
    db.prepare_cached(ACCOUNT_SQL)?
        .query_row(named_params! {"@user": user, "@id": sql(link)}, |r| {
            Ok(Account {
                channels: r.get(2)?,
                endpoint: r.get(3)?,
                can_send: r.get::<_, Option<i64>>(4)?.is_some_and(|n| n != 0),
                connected: r.get::<_, Option<i64>>(5)?.is_some_and(|n| n != 0),
            })
        })
        .optional()
}

// Значение JSON как параметр better-sqlite3: целое, дробное, строка или NULL.
pub(crate) fn sql(v: &Value) -> types::Value {
    match v {
        Value::Number(n) => n.as_i64().map_or_else(
            || types::Value::Real(n.as_f64().unwrap_or(f64::NAN)),
            types::Value::Integer,
        ),
        Value::String(s) => types::Value::Text(s.clone()),
        Value::Bool(b) => types::Value::Integer(i64::from(*b)),
        _ => types::Value::Null,
    }
}

// sqlTime: new Date(ms).toISOString() без «T», «Z» и долей секунды.
pub(crate) fn sql_time(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .unwrap_or_default()
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

/// Получатель из отбора: строка будущей очереди.
pub(crate) struct Candidate {
    pub(crate) deal_id: i64,
    pub(crate) conv_key: String,
    last_id: i64,
    pub(crate) contact_id: Option<i64>,
}

// Строка очереди, которую повторно проверяют перед отправкой.
struct Next {
    seq: i64,
    deal_id: Option<i64>,
    contact_id: Option<i64>,
    conv_key: String,
    message_id: Option<i64>,
    sent_ms: Option<i64>,
}

type Params = Vec<(&'static str, types::Value)>;

// recipientsQuery: при отправке повторяем только обязательные условия. Смена
// этапа или тега после старта не меняет состав, а отзыв прав, смена контакта или
// отказ клиента действуют сразу.
fn recipients_query(
    p: &Policy<'_>,
    mailing: &Value,
    now: i64,
    recipient: Option<&Next>,
) -> Result<(String, Params)> {
    let f: Value = match recipient {
        Some(_) => json!({}),
        None => serde_json::from_str(mailing["filters"].as_str().unwrap_or_default())
            .map_err(|_| rusqlite::Error::InvalidQuery)?,
    };
    let owner = if truthy(&f["owner_id"]) {
        Some(sql(&f["owner_id"]))
    } else if p.scope() == Scope::Own {
        Some(types::Value::Integer(p.me()))
    } else {
        None
    };
    let mut params: Params = vec![
        ("@link", sql(&mailing["integration_id"])),
        ("@channel", sql(&mailing["channel"])),
        ("@since", types::Value::Integer(now - DAY)),
    ];
    let mut conditions = vec![
        "t.place>0".to_owned(),
        "t.integration_id=@link".into(),
        "t.channel=@channel".into(),
        "m.peer NOT GLOB 'tg@*.[gs][0-9]*'".into(),
        "d.deleted_at IS NULL".into(),
        p.row_sql(Record::Deal, "d"),
        format!("NOT EXISTS(SELECT 1 FROM mailing_optouts WHERE contact_id={CONTACT})"),
        "NOT EXISTS(SELECT 1 FROM mailing_recipients r WHERE r.conv_key=t.conv_key AND r.sent_ms>@since AND r.status IN ('pending','sent'))".into(),
        format!("NOT EXISTS(SELECT 1 FROM mailing_recipients r WHERE r.contact_id={CONTACT} AND r.sent_ms>@since AND r.status IN ('pending','sent'))"),
    ];
    if let Some(r) = recipient {
        conditions.extend([
            "t.place=@deal".into(),
            "t.conv_key=@thread".into(),
            format!("{CONTACT} IS @contact"),
        ]);
        params.extend([
            (
                "@deal",
                r.deal_id.map_or(types::Value::Null, types::Value::Integer),
            ),
            ("@thread", r.conv_key.clone().into()),
            (
                "@contact",
                r.contact_id
                    .map_or(types::Value::Null, types::Value::Integer),
            ),
        ]);
    } else {
        conditions.push("t.last_id<@before".into());
        if let Some(owner) = &owner {
            conditions.push("t.owner_id=@owner".into());
            params.push(("@owner", owner.clone()));
        }
        if truthy(&f["pipeline_id"]) {
            conditions.push(
                "EXISTS(SELECT 1 FROM stages s WHERE s.id=d.stage_id AND s.pipeline_id=@pipeline)"
                    .into(),
            );
            params.push(("@pipeline", sql(&f["pipeline_id"])));
        }
        if truthy(&f["stage_id"]) {
            conditions.push("d.stage_id=@stage".into());
            params.push(("@stage", sql(&f["stage_id"])));
        }
        if truthy(&f["tag"]) {
            conditions.push("has_entity_tag(d.tags,@tag)".into());
            params.push(("@tag", sql(&f["tag"])));
        }
        for (key, op, name) in [("min_days", "<=", "@older"), ("max_days", ">=", "@newer")] {
            if let Some(days) = f[key].as_i64() {
                conditions.push(format!("last.created_at{op}{name}"));
                params.push((name, sql_time(now - days * DAY).into()));
            }
        }
    }
    let index = match (recipient, &owner) {
        (Some(_), _) => "sqlite_autoindex_comms_chats_1",
        (None, Some(_)) => "idx_comms_chats_owner",
        (None, None) => "idx_mailing_account",
    };
    let (extra, tail) = match recipient {
        Some(_) => (",m.peer,d.name deal_name", ""),
        None => ("", "ORDER BY t.last_id DESC LIMIT @cap"),
    };
    let sql = format!(
        "SELECT t.place deal_id,t.conv_key,t.last_id,{CONTACT} contact_id{extra}
    FROM comms_chats t INDEXED BY {index} {CHAT}
    CROSS JOIN deal_communications m ON m.id=({INCOMING})
    WHERE {} {tail}",
        conditions.join(" AND ")
    );
    Ok((sql, params))
}

fn bind(stmt: &mut Statement<'_>, p: &Policy<'_>, params: &[(&str, types::Value)]) -> Result<()> {
    p.bind(stmt)?;
    for (name, value) in params {
        if let Some(i) = stmt.parameter_index(name)? {
            stmt.raw_bind_parameter(i, value)?;
        }
    }
    Ok(())
}

/// selectRecipients: один собеседник бывает в нескольких сделках, один контакт —
/// в нескольких чатах. Дубли не занимают места; курсор останавливаем, как только
/// набрали предел.
pub(crate) fn select(
    db: &Connection,
    p: &Policy<'_>,
    mailing: &Value,
    now: i64,
) -> Result<Vec<Candidate>> {
    let (sql, mut params) = recipients_query(p, mailing, now, None)?;
    params.push(("@cap", (MAX_RECIPIENTS as i64).into()));
    let mut stmt = db.prepare(&sql)?;
    let (mut chats, mut contacts, mut rows) = (HashSet::new(), HashSet::new(), Vec::new());
    let mut before = MAX_SAFE_INTEGER;
    loop {
        let mut pass = params.clone();
        pass.push(("@before", before.into()));
        bind(&mut stmt, p, &pass)?;
        let mut read = 0;
        let mut found = stmt.raw_query();
        while let Some(r) = found.next()? {
            read += 1;
            let row = Candidate {
                deal_id: r.get(0)?,
                conv_key: r.get(1)?,
                last_id: r.get(2)?,
                contact_id: r.get(3)?,
            };
            before = row.last_id;
            if chats.contains(&row.conv_key)
                || row.contact_id.is_some_and(|c| contacts.contains(&c))
            {
                continue;
            }
            chats.insert(row.conv_key.clone());
            if let Some(c) = row.contact_id.filter(|c| *c != 0) {
                contacts.insert(c);
            }
            rows.push(row);
            if rows.len() == MAX_RECIPIENTS {
                return Ok(rows);
            }
        }
        if read < MAX_RECIPIENTS {
            return Ok(rows);
        }
    }
}

/// describeRecipients без статуса: имена не сохраняем в очереди. Невидимая теперь
/// сделка не раскрывает ни номера, ни названия.
pub(crate) fn describe(
    db: &Connection,
    p: &Policy<'_>,
    rows: &[(Option<i64>, Option<i64>)],
) -> Result<Vec<Value>> {
    let list: Vec<Value> = rows
        .iter()
        .map(|(deal, contact)| json!({"deal_id": deal, "contact_id": contact}))
        .collect();
    let mut stmt = db.prepare_cached(&format!(
        "SELECT d.name deal_name,d.id deal_id,c.name contact_name
    FROM json_each(@rows) r LEFT JOIN deals d ON d.id=json_extract(r.value,'$.deal_id') AND d.deleted_at IS NULL AND {}
    LEFT JOIN contacts c ON d.id IS NOT NULL AND c.id=json_extract(r.value,'$.contact_id') AND c.deleted_at IS NULL AND {}
    ORDER BY r.key",
        p.row_sql(Record::Deal, "d"),
        p.row_sql(Record::Contact, "c")
    ))?;
    bind(
        &mut stmt,
        p,
        &[("@rows", Value::Array(list).to_string().into())],
    )?;
    let details = stmt
        .raw_query()
        .mapped(object)
        .collect::<Result<Vec<_>>>()?;
    p.present_all(Kind::Deal, details)
}

// Москва, UTC+3. Интервал может пересекать полночь, правая граница не включена.
fn next_window(mailing: &Value, now: i64) -> i64 {
    let local = (now + 3 * 3_600_000).rem_euclid(DAY);
    let time = |key: &str| {
        let value = mailing[key].as_str().unwrap_or_default();
        let part = |range: std::ops::Range<usize>| {
            value
                .get(range)
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0)
        };
        part(0..2) * 3_600_000 + part(3..value.len().max(3)) * 60_000
    };
    let (from, to) = (time("start_time"), time("end_time"));
    let inside = if from < to {
        local >= from && local < to
    } else {
        local >= from || local < to
    };
    if inside {
        now
    } else {
        now + (from - local + DAY).rem_euclid(DAY)
    }
}

// Date.parse(status_at.replace(' ', 'T') + 'Z'): мостик отмечается временем CRM.
fn status_ms(at: &str) -> Option<f64> {
    static ISO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2})(?::([0-9]{2})(?:\.([0-9]+))?)?(Z)$").unwrap()
    });
    let text = format!("{}Z", at.replacen(' ', "T", 1));
    iso_ms(&ISO.captures(&text)?)
}

// Math.random() в паузе между отправками: до 10 секунд сверху.
fn jitter() -> i64 {
    let mut bytes = [0u8; 8];
    let _ = getrandom::fill(&mut bytes);
    (u64::from_le_bytes(bytes) % 10_001) as i64
}

/// Отправленное тактом: событие вебхука и событие ждущим вкладкам.
pub struct Sent {
    pub event: i64,
    pub comms: Value,
}

/// mailingTick без проверок демо и ворот импорта (их делает вызывающий): выбор
/// одной строки, проверка, резерв, сообщение, вебхук и шаг очереди в одной
/// транзакции вызывающего. Даже два процесса не заберут одну строку.
pub fn tick(db: &Connection, now: i64) -> Result<Option<Sent>> {
    let Some(mailing) = db
        .prepare_cached(DUE_SQL)?
        .query_row([now], object)
        .optional()?
    else {
        return Ok(None);
    };
    let id = mailing["id"].as_i64().unwrap_or_default();
    let creator = mailing["creator_id"].as_i64().unwrap_or_default();
    let pause = |reason: &str| -> Result<Option<Sent>> {
        db.prepare_cached("UPDATE mailings SET state='paused',reason=? WHERE id=?")?
            .execute(params![reason, id])?;
        Ok(None)
    };
    let wait = |reason: Option<&str>, ms: i64| -> Result<Option<Sent>> {
        db.prepare_cached("UPDATE mailings SET reason=?,next_ms=? WHERE id=?")?
            .execute(params![reason, ms, id])?;
        Ok(None)
    };
    let user = db
        .prepare_cached("SELECT id,email,name FROM users WHERE id=?")?
        .query_row([creator], object)
        .optional()?;
    let account = account_for(db, creator, &mailing["integration_id"])?;
    // Внутренний запрос { user }: роль автора читается из базы.
    let principal = match &user {
        Some(_) => auth::internal(db, creator, now_ms())?,
        None => auth::Principal::Anonymous,
    };
    let policy = Policy::load(db, &principal)?;
    let (Some(user), Some(p), Some(account)) = (user, policy, account) else {
        return pause("access");
    };
    use crate::access::catalog::{DEALS_EDIT, SEE_NOTES, SETTINGS_INTEGRATIONS};
    if !p.can(SETTINGS_INTEGRATIONS) || !p.can(DEALS_EDIT) || !p.can(SEE_NOTES) || !account.can_send
    {
        return pause("access");
    }
    let channels = channels_of(account.channels.as_deref().unwrap_or(""));
    let current = channels
        .iter()
        .find(|c| c.get("code") == Some(&mailing["channel"]));
    let status = current.and_then(|c| c.get("status"));
    if status.is_some_and(|s| s == "reauth") {
        return pause("reauth");
    }
    // Как в visibleChannels: два пропущенных сигнала. У старых мостиков статуса не было.
    let stale = || {
        current
            .and_then(|c| c.get("status_at"))
            .and_then(Value::as_str)
            .and_then(status_ms)
            .is_some_and(|at| now as f64 - at >= 600_000.)
    };
    if !account.connected
        || current.is_none()
        || status.is_some_and(|s| s == "offline")
        || (status.is_some_and(|s| s == "online") && stale())
    {
        return pause("offline");
    }
    let next = |status: &str| -> Result<Option<Next>> {
        db.prepare_cached(NEXT_SQL)?
            .query_row(params![id, status], |r| {
                Ok(Next {
                    seq: r.get(0)?,
                    deal_id: r.get(1)?,
                    contact_id: r.get(2)?,
                    conv_key: r.get(3)?,
                    message_id: r.get(4)?,
                    sent_ms: r.get(5)?,
                })
            })
            .optional()
    };
    // До ответа мостика не начинаем следующую доставку. Итог пишет триггер ленты, в том числе
    // при окончательной ошибке вебхука. Удалённое сообщение повторно не отправляем.
    if let Some(pending) = next("pending")? {
        if pending.message_id.is_none() {
            db.prepare_cached(
                "UPDATE mailing_recipients SET status='failed' WHERE mailing_id=? AND seq=?",
            )?
            .execute(params![id, pending.seq])?;
        } else if now - pending.sent_ms.unwrap_or(0) >= 1_800_000 {
            return pause("timeout");
        } else {
            return wait(Some("pending"), now + 5000);
        }
        return Ok(None);
    }
    let Some(recipient) = next("waiting")? else {
        db.prepare_cached("UPDATE mailings SET state='done',reason=NULL WHERE id=?")?
            .execute([id])?;
        return Ok(None);
    };
    let window = next_window(&mailing, now);
    if window != now {
        return wait(Some("hours"), window);
    }
    let (query, params) = recipients_query(&p, &mailing, now, Some(&recipient))?;
    let mut stmt = db.prepare(&query)?;
    bind(&mut stmt, &p, &params)?;
    let row = stmt.raw_query().next()?.map(object).transpose()?;
    drop(stmt);
    let skip = || -> Result<Option<Sent>> {
        wait(None, now)?;
        db.prepare_cached(
            "UPDATE mailing_recipients SET status='skipped' WHERE mailing_id=? AND seq=?",
        )?
        .execute(params![id, recipient.seq])?;
        Ok(None)
    };
    let Some(row) = row else { return skip() };
    // Нет строки описания — в Node TypeError: такт откатывается целиком.
    let detail = describe(db, &p, &[(recipient.deal_id, recipient.contact_id)])?
        .into_iter()
        .next()
        .ok_or(rusqlite::Error::InvalidQuery)?;
    let or_empty = |v: &Value| {
        if truthy(v) {
            v.as_str().unwrap_or_default().to_owned()
        } else {
            String::new()
        }
    };
    let body = fill(
        mailing["text"].as_str().unwrap_or_default(),
        [
            &or_empty(&detail["contact_name"]),
            &or_empty(&user["name"]),
            &or_empty(&row["deal_name"]),
        ],
    );
    if body.is_empty() || body.encode_utf16().count() > MAX_TEXT {
        return skip();
    }
    let link = mailing["integration_id"].as_i64().unwrap_or_default();
    match reserve(db, link, 1, now) {
        Ok(()) => (),
        Err(Stop::Sql(e)) => return Err(e),
        Err(Stop::Refuse(..)) => {
            let midnight = now + DAY - (now + 3 * 3_600_000).rem_euclid(DAY);
            return wait(Some("limit"), next_window(&mailing, midnight));
        }
    }
    db.prepare_cached(INSERT_SQL)?.execute(named_params! {
        "@deal_id": sql(&row["deal_id"]),
        "@creator_id": creator,
        "@body": body,
        "@at": sql_time(now),
        "@integration_id": link,
        "@channel": sql(&mailing["channel"]),
        "@peer": sql(&row["peer"]),
        "@conv_key": sql(&row["conv_key"]),
        "@contact_id": sql(&row["contact_id"]),
    })?;
    let message = db.last_insert_rowid();
    let event = enqueue(
        db,
        "message.send",
        &json!({
            "id": message,
            "channel": mailing["channel"],
            "to": row["peer"],
            "text": body,
            "manager": user,
            "deal_id": row["deal_id"],
            "reply_to": null,
            "attachments": [],
        }),
        // Подключён только аккаунт с включённым вебхуком: номер адреса есть всегда.
        account.endpoint.unwrap_or_default(),
    )?;
    db.prepare_cached(
        "UPDATE mailing_recipients SET status='pending',message_id=?,event_id=?,sent_ms=? WHERE mailing_id=? AND seq=?",
    )?
    .execute(params![message, event, now, id, recipient.seq])?;
    let pause_ms = mailing["pause_sec"].as_i64().unwrap_or_default() * 1000;
    wait(None, now + pause_ms + jitter())?;
    Ok(Some(Sent {
        event,
        comms: json!({"what": "new", "communication_id": message, "deal_id": row["deal_id"]}),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moscow_window_crosses_midnight() {
        let at = |h: i64, m: i64| (h - 3).rem_euclid(24) * 3_600_000 + m * 60_000;
        let day = json!({"start_time": "10:00", "end_time": "20:00"});
        assert_eq!(next_window(&day, at(12, 0)), at(12, 0));
        assert_eq!(next_window(&day, at(20, 0)), at(20, 0) + 14 * 3_600_000);
        let night = json!({"start_time": "22:30", "end_time": "02:00"});
        assert_eq!(next_window(&night, at(23, 0)), at(23, 0));
        assert_eq!(next_window(&night, at(1, 59)), at(1, 59));
        assert_eq!(
            next_window(&night, at(2, 0)),
            at(2, 0) + 20 * 3_600_000 + 30 * 60_000
        );
    }

    #[test]
    fn status_time_follows_date_parse() {
        assert_eq!(status_ms("1970-01-01 00:00:01"), Some(1000.));
        assert_eq!(status_ms("1970-01-01T00:01"), Some(60_000.));
        assert_eq!(status_ms("вчера"), None);
        assert_eq!(sql_time(1000), "1970-01-01 00:00:01");
    }
}

#[cfg(test)]
mod queue_tests;
