//! Автоответ на новое входящее сообщение мостика.
//! Мостик получает ответ на своё событие сразу; автоответ сервер пишет
//! отдельной записью после COMMIT, как setImmediate в Node.
use super::{bridge::Stop, channels_of, peer_phones};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, named_params, params};
use serde_json::{Value, json};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

// У сообщения мессенджера нет темы. Лента узнаёт по ней автоответ, наружу идёт только текст.
const AUTO_SUBJECT: &str = "autoreply";
pub const AUTO_PER_MINUTE: i64 = 30;
// Предел текста сообщения мостику.
pub(crate) const MAX_TEXT: usize = 4096;

const ENABLED_SQL: &str = "SELECT 1 FROM autoreply_rules WHERE integration_id IS NULL AND enabled=1
  UNION ALL SELECT 1 FROM autoreply_rules WHERE integration_id=? AND enabled=1";
const ACTIVE_RULES_SQL: &str = "SELECT kind,keywords_json,text,sort_order,id FROM autoreply_rules
    WHERE integration_id IS NULL AND enabled=1
  UNION ALL SELECT kind,keywords_json,text,sort_order,id FROM autoreply_rules
    WHERE integration_id=@link AND enabled=1 ORDER BY sort_order,id";
// В других сделках и заявках достаточно реестра разговоров. В своей ленте учитываем
// и исходящее, которое сотрудник успел отправить после записи входящего.
const OTHER_PLACE_SQL: &str = "SELECT 1 FROM comms_chats
  WHERE conv_key=@conv_key AND place<>COALESCE(@deal_id,-@inbox_lead_id,0)";
const PRIOR: &str = "conv_key=@conv_key AND kind='message' AND (id<@id OR direction='outgoing')";
const MINUTE_SQL: &str =
    "SELECT count(*) FROM autoreply_state WHERE integration_id=? AND sent_ms>?";
const MESSAGE_SQL: &str = "SELECT m.id,m.integration_id link,m.channel,m.peer,m.conv_key,m.contact_id,m.deal_id,m.inbox_lead_id,m.chat_id,
    m.body,c.name contact,u.name manager,d.name deal,l.channels_json,w.id endpoint
  FROM deal_communications m
  JOIN integration_links l ON l.id=m.integration_id AND l.active=1 AND l.kind='messaging'
  JOIN webhook_endpoints w ON w.id=l.webhook_endpoint_id AND w.active=1
  LEFT JOIN contacts c ON c.id=m.contact_id AND c.deleted_at IS NULL
  LEFT JOIN deals d ON d.id=m.deal_id AND d.deleted_at IS NULL
  LEFT JOIN inbox_leads i ON i.id=m.inbox_lead_id AND i.status='pending'
  LEFT JOIN users u ON u.id=COALESCE(d.owner_id,m.user_id) AND u.disabled_at IS NULL
  WHERE m.id=@id AND m.integration_id=@link AND m.external_id=@external AND m.kind='message' AND m.direction='incoming'
    AND (d.id IS NOT NULL OR i.id IS NOT NULL OR m.chat_id IS NOT NULL) AND EXISTS (SELECT 1 FROM json_each(w.events_json) WHERE value='message.send')";
const INSERT_SQL: &str = "INSERT INTO deal_communications
  (deal_id,inbox_lead_id,chat_id,user_id,kind,direction,subject,body,source,integration_id,channel,peer,conv_key,contact_id,status,seen_at)
  VALUES (@deal_id,@inbox_lead_id,@chat_id,NULL,'message','outgoing',@subject,@text,'integration',@link,@channel,@peer,@conv_key,
    @contact_id,'pending',CURRENT_TIMESTAMP)";

/// Что ответить: новое входящее сообщение и время, до которого ответ ещё уместен.
#[derive(Debug, Clone)]
pub struct Request {
    pub id: i64,
    pub link: i64,
    pub external: String,
    pub name: String,
    pub received: i64,
    pub expires: i64,
}

/// Записанный автоответ: событие вебхука и событие ждущим вкладкам.
pub struct Sent {
    pub event: i64,
    pub comms: Value,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

impl Request {
    pub fn expired(&self) -> bool {
        now_ms().div_euclid(1000) > self.expires
    }
}

// Без правил не читаем сообщение, контакт, сделку и вебхук.
pub fn enabled(db: &Connection, link: i64) -> rusqlite::Result<bool> {
    db.prepare_cached(ENABLED_SQL)?.exists([link])
}

// Границы слов для кириллицы и латиницы, знаки препинания внутри фразы равны пробелам.
pub fn words(text: &str) -> String {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{L}\p{M}\p{N}_]+").unwrap());
    let text = text
        .nfc()
        .collect::<String>()
        .to_lowercase()
        .replace('ё', "е");
    WORD.find_iter(&text)
        .map(|m| m.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

struct Row {
    id: i64,
    link: i64,
    channel: Option<String>,
    peer: Option<String>,
    conv_key: Option<String>,
    contact_id: Option<i64>,
    deal_id: Option<i64>,
    inbox_lead_id: Option<i64>,
    chat_id: Option<i64>,
    body: Option<String>,
    contact: Option<String>,
    manager: Option<String>,
    deal: Option<String>,
    channels: Option<String>,
    endpoint: i64,
}

fn choose(db: &Connection, row: &Row, conv: &str) -> rusqlite::Result<Option<String>> {
    let rules = db
        .prepare_cached(ACTIVE_RULES_SQL)?
        .query_map(named_params! {"@link": row.link}, |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let (mut first, mut body) = (None, None);
    for (kind, keywords, text) in rules {
        if kind == "first" {
            if first.is_none() {
                let other = db.prepare_cached(OTHER_PLACE_SQL)?.exists(named_params! {
                    "@conv_key": conv, "@deal_id": row.deal_id, "@inbox_lead_id": row.inbox_lead_id,
                })?;
                let (column, place) = match (row.chat_id, row.deal_id) {
                    (Some(chat), _) => ("chat_id", Some(chat)),
                    (None, Some(deal)) => ("deal_id", Some(deal)),
                    _ => ("inbox_lead_id", row.inbox_lead_id),
                };
                let prior = || -> rusqlite::Result<bool> {
                    db.prepare_cached(&format!(
                        "SELECT 1 FROM deal_communications WHERE {column}=@place AND {PRIOR}"
                    ))?
                    .exists(named_params! {"@place": place, "@conv_key": conv, "@id": row.id})
                };
                first = Some(!other && !prior()?);
            }
            if first == Some(true) {
                return Ok(Some(text));
            }
        } else {
            let body = body
                .get_or_insert_with(|| format!(" {} ", words(row.body.as_deref().unwrap_or(""))));
            let list = keywords
                .and_then(|k| serde_json::from_str::<Vec<Value>>(&k).ok())
                .unwrap_or_default();
            if list
                .iter()
                .filter_map(Value::as_str)
                .any(|k| body.contains(&format!(" {} ", words(k))))
            {
                return Ok(Some(text));
            }
        }
    }
    Ok(None)
}

// Один проход, как в src/message-template.ts. Данные незнакомого собеседника — из
// текущего сообщения: в заявке переполнения бывают имена других людей.
pub(crate) fn fill(template: &str, values: [&str; 3]) -> String {
    static FIELD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\{(имя|менеджер|сделка)\}").unwrap());
    FIELD
        .replace_all(template, |c: &regex::Captures<'_>| match &c[1] {
            "имя" => values[0],
            "менеджер" => values[1],
            _ => values[2],
        })
        .trim_matches(crate::space)
        .to_owned()
}

/// Записать автоответ, если правило подходит. Дневной предел аккаунта исчерпан —
/// ничего не пишем (429 в Node молча гасит автоответ).
pub fn reply(db: &Connection, request: &Request) -> rusqlite::Result<Option<Sent>> {
    db.execute_batch("SAVEPOINT autoreply")?;
    match send(db, request) {
        Ok(sent) => {
            db.execute_batch("RELEASE autoreply")?;
            Ok(sent)
        }
        Err(Stop::Refuse(..)) => {
            db.execute_batch("ROLLBACK TO autoreply; RELEASE autoreply")?;
            Ok(None)
        }
        Err(Stop::Sql(e)) => Err(e),
    }
}

fn send(db: &Connection, request: &Request) -> Result<Option<Sent>, Stop> {
    let row = db
        .prepare_cached(MESSAGE_SQL)?
        .query_row(
            named_params! {"@id": request.id, "@link": request.link, "@external": request.external},
            |r| {
                Ok(Row {
                    id: r.get(0)?,
                    link: r.get(1)?,
                    channel: r.get(2)?,
                    peer: r.get(3)?,
                    conv_key: r.get(4)?,
                    contact_id: r.get(5)?,
                    deal_id: r.get(6)?,
                    inbox_lead_id: r.get(7)?,
                    chat_id: r.get(8)?,
                    body: r.get(9)?,
                    contact: r.get(10)?,
                    manager: r.get(11)?,
                    deal: r.get(12)?,
                    channels: r.get(13)?,
                    endpoint: r.get(14)?,
                })
            },
        )
        .optional()?;
    let Some(row) = row else { return Ok(None) };
    let Some(conv) = row.conv_key.clone().filter(|c| !c.is_empty()) else {
        return Ok(None);
    };
    let channels = channels_of(row.channels.as_deref().unwrap_or(""));
    let channel = channels
        .iter()
        .find(|c| c.get("code").and_then(Value::as_str) == row.channel.as_deref());
    if channel.is_none_or(|c| c.get("status").is_some_and(|s| s == "reauth")) {
        return Ok(None);
    }
    let now = now_ms();
    // Один телефон с пробелами и без них делит один предел. Вебхуку нужен исходный адрес.
    let raw_peer = row.peer.as_deref().unwrap_or("");
    let peer = match peer_phones(row.channel.as_deref(), raw_peer).first() {
        Some(phone) => format!("phone:{phone}"),
        None => raw_peer.to_owned(),
    };
    let state: Option<(i64, i64)> = db
        .prepare_cached(
            "SELECT sent_ms,fast FROM autoreply_state WHERE integration_id=? AND peer=?",
        )?
        .query_row(params![row.link, peer], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some((sent_ms, old)) = state {
        // Три входящих подряд за первые три секунды после нашего ответа — петля.
        // Считаем и остановленные часовым пределом; более позднее сообщение сбрасывает серию.
        let delta = request.received - sent_ms;
        let fast = if (0..3000).contains(&delta) {
            (old + 1).min(3)
        } else {
            0
        };
        if fast != old {
            db.prepare_cached(
                "UPDATE autoreply_state SET fast=? WHERE integration_id=? AND peer=?",
            )?
            .execute(params![fast, row.link, peer])?;
        }
        if fast == 3 || now - sent_ms < 3_600_000 {
            return Ok(None);
        }
    }
    let Some(template) = choose(db, &row, &conv)? else {
        return Ok(None);
    };
    let name = row
        .contact
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&request.name);
    let text = fill(
        &template,
        [
            name,
            row.manager.as_deref().unwrap_or(""),
            row.deal.as_deref().unwrap_or(""),
        ],
    );
    if text.is_empty() || text.encode_utf16().count() > MAX_TEXT {
        return Ok(None);
    }
    // За час на пару «подключение и собеседник» возможна одна запись: за минуту
    // число таких пар равно числу отправок.
    let minute: i64 = db
        .prepare_cached(MINUTE_SQL)?
        .query_row(params![row.link, now - 60_000], |r| r.get(0))?;
    if minute >= AUTO_PER_MINUTE {
        return Ok(None);
    }
    super::reserve(db, row.link, 1, now)?;
    db.prepare_cached(INSERT_SQL)?.execute(named_params! {
        "@deal_id": row.deal_id,
        "@inbox_lead_id": row.inbox_lead_id,
        "@chat_id": row.chat_id,
        "@subject": AUTO_SUBJECT,
        "@text": text,
        "@link": row.link,
        "@channel": row.channel,
        "@peer": row.peer,
        "@conv_key": conv,
        "@contact_id": row.contact_id,
    })?;
    let id = db.last_insert_rowid();
    db.prepare_cached(
        "INSERT INTO autoreply_state(integration_id,peer,sent_ms) VALUES (?,?,?)
    ON CONFLICT(integration_id,peer) DO UPDATE SET sent_ms=excluded.sent_ms,fast=0",
    )?
    .execute(params![row.link, peer, now])?;
    let mut payload = json!({
        "id": id,
        "channel": row.channel,
        "to": row.peer,
        "text": text,
        "manager": null,
        "deal_id": row.deal_id,
    });
    if let Some(lead) = row.inbox_lead_id.filter(|l| *l != 0) {
        payload["inbox_lead_id"] = lead.into();
    }
    payload["reply_to"] = Value::Null;
    payload["attachments"] = json!([]);
    let event = super::enqueue(db, "message.send", &payload, row.endpoint)?;
    Ok(Some(Sent {
        event,
        comms: json!({
            "what": "new",
            "communication_id": id,
            "deal_id": row.deal_id,
            "inbox_lead_id": row.inbox_lead_id,
            "chat_id": row.chat_id,
        }),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_and_template() {
        assert_eq!(words("Ёлка, ЦЕНА?! e\u{301}"), "елка цена é");
        assert_eq!(
            fill(" Привет, {имя}! {сделка}{x} ", ["Ива", "", "Д"]),
            "Привет, Ива! Д{x}"
        );
    }
}
