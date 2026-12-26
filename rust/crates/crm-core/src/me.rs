//! Представление /api/me для браузера и личных ключей. Порядок полей определяет ETag Express.
use crate::{
    auth::{JsonResponse, User},
    response::ok,
};
use chrono::NaiveDateTime;

use rusqlite::{Connection, Result};
use serde::Serialize;
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Serialize)]
struct Me {
    #[serde(flatten)]
    user: Box<User>,
    comms: Buttons,
    chats: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    telegram_portal: Option<bool>,
}

#[derive(Default, Serialize)]
struct Buttons {
    call: bool,
    channels: Vec<Channel>,
    mail: Vec<Mail>,
}

#[derive(Serialize)]
struct Mail {
    id: i64,
    name: String,
    mailbox: String,
}

#[derive(Serialize)]
pub(crate) struct Channel {
    code: String,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    daily_limit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    remaining: Option<i64>,
}

pub(crate) fn channel(item: &Value, limit: Option<i64>, sent: i64, now: i64) -> Option<Channel> {
    // Ранние подключения хранят только код. Через две пропущенные проверки
    // связи мостик считается отключённым, время последнего ответа сохраняется.
    let code = item
        .as_str()
        .or_else(|| item["code"].as_str())
        .filter(|s| !s.is_empty())?;
    let title = item["title"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(code);
    let status = item["status"]
        .as_str()
        .filter(|s| !s.is_empty())
        .zip(item["status_at"].as_str());
    let (status, status_at) = match status {
        Some((mut state, at)) => {
            if state == "online"
                && NaiveDateTime::parse_from_str(&at.replace('T', " "), "%Y-%m-%d %H:%M:%S%.f")
                    .is_ok_and(|t| now - t.and_utc().timestamp_millis() >= 600_000)
            {
                state = "offline"
            }
            (Some(state.to_owned()), Some(at.to_owned()))
        }
        None => (None, None),
    };
    Some(Channel {
        code: code.into(),
        title: title.into(),
        status,
        status_at,
        daily_limit: limit,
        remaining: limit.map(|n| (n - sent).max(0)),
    })
}

// Кнопки звонков и сообщений. Для счётчика отправки нужен
// московский день. Из каналов с одним кодом сохраняется первый по номеру подключения.
const BUTTONS:&str="SELECT l.id,l.name,l.kind,l.channels_json,l.mailbox,l.daily_limit,COALESCE(d.sent,0) sent
    FROM integration_links l
    JOIN webhook_endpoints w ON w.id=l.webhook_endpoint_id AND w.active=1
    LEFT JOIN messenger_daily d ON d.integration_id=l.id AND d.day=date('now','+3 hours')
    WHERE l.active=1 AND (l.kind<>'mail' OR NOT l.mail_personal OR l.mail_owner_id=?1)
    AND (l.kind<>'messaging' OR NOT EXISTS (SELECT 1 FROM messenger_senders WHERE integration_id=l.id)
      OR EXISTS (SELECT 1 FROM messenger_senders WHERE integration_id=l.id AND user_id=?1))
    AND EXISTS (SELECT 1 FROM json_each(w.events_json)
      WHERE value=CASE l.kind WHEN 'telephony' THEN 'call.requested' ELSE 'message.send' END)
    ORDER BY l.id";

fn buttons(db: &Connection, id: i64) -> Result<Buttons> {
    let mut out = Buttons::default();
    let mut statement = db.prepare_cached(BUTTONS)?;
    let mut rows = statement.query([id])?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    while let Some(row) = rows.next()? {
        match row.get::<_, String>("kind")?.as_str() {
            "telephony" => out.call = true,
            "mail" => out.mail.push(Mail {
                id: row.get("id")?,
                name: row.get("name")?,
                mailbox: row.get::<_, Option<String>>("mailbox")?.unwrap_or_default(),
            }),
            _ => {
                let items =
                    serde_json::from_str::<Vec<Value>>(&row.get::<_, String>("channels_json")?)
                        .unwrap_or_default();
                for item in items {
                    if let Some(ch) = channel(&item, row.get("daily_limit")?, row.get("sent")?, now)
                        && !out.channels.iter().any(|c| c.code == ch.code)
                    {
                        out.channels.push(ch)
                    }
                }
            }
        }
    }
    Ok(out)
}

pub(crate) fn session(db: &Connection, user: Box<User>) -> Result<JsonResponse> {
    profile(db, user, true)
}
pub(crate) fn profile(db: &Connection, user: Box<User>, browser: bool) -> Result<JsonResponse> {
    let has = |code: &str| user.rights.iter().any(|r| r == code);
    let comms = if browser && has("deals.edit") {
        buttons(db, user.id)?
    } else {
        Buttons::default()
    };
    let chats = has("see.notes")
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM integration_links WHERE kind='messaging')",
            [],
            |r| r.get(0),
        )?;
    let telegram_portal = (browser
        && std::env::var("TODAY_CRM_TELEGRAM_PORTAL").as_deref() == Ok("1")
        && user.role_kind == "owner"
        && has("settings.integrations"))
    .then_some(true);
    Ok(ok(Me {
        user,
        comms,
        chats,
        telegram_portal,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ten_minutes_and_zero_balance() {
        let value =
            serde_json::json!({"code":"chat","status":"online","status_at":"1970-01-01 00:00:00"});
        for (now, state) in [(599_999, "online"), (600_000, "offline")] {
            let ch = channel(&value, Some(3), 4, now).unwrap();
            assert_eq!(ch.status.as_deref(), Some(state));
            assert_eq!(ch.remaining, Some(0));
        }
    }
}
