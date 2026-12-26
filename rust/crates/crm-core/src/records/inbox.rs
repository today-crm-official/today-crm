//! «Входящие» и отметка «прочитано»: отказ,
//! возврат, «не спам», ручная заявка, заявка из диалога, прочитано в заявке,
//! диалоге и сделке.
//! События переписки уходят ждущим вкладкам только после COMMIT (поле comms ответа).
use super::{Write, done, values};
use crate::{
    access::{Record, Trash},
    auth::JsonResponse,
    response::{error, ok, stringify},
};
use regex::Regex;
use rusqlite::{OptionalExtension, Result, named_params, types::ValueRef};
use serde_json::{Value, json};
use std::sync::LazyLock;
mod accept;

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Inbox {
    Create,
    Reject(i64),
    Restore(i64),
    NotSpam(i64),
    Accept(i64),
    ChatLead(i64),
    DealSeen(i64, String),
    ChatSeen(i64, String),
    LeadSeen(i64, String),
}

// Вид ключа разговора: base64url, 22 знака.
fn thread(key: &str) -> bool {
    key.len() == 22
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

// Number.isSafeInteger(v) && v > 0. Отсутствие ключа — None, а не ошибка.
fn through(v: &Value) -> Option<i64> {
    let n = v.as_f64()?;
    (v.is_number() && n > 0. && n.fract() == 0. && n <= 9_007_199_254_740_991.).then_some(n as i64)
}

// Истинность значения столбца в JavaScript.
fn truthy(v: ValueRef<'_>) -> bool {
    match v {
        ValueRef::Null => false,
        ValueRef::Integer(i) => i != 0,
        ValueRef::Real(f) => f != 0. && !f.is_nan(),
        ValueRef::Text(t) | ValueRef::Blob(t) => !t.is_empty(),
    }
}

// String(v || '') в JavaScript.
fn or_empty(v: &Value) -> String {
    let falsy = match v {
        Value::Null | Value::Bool(false) => true,
        Value::String(s) => s.is_empty(),
        Value::Number(n) => n.as_f64().is_none_or(|f| f == 0. || f.is_nan()),
        _ => false,
    };
    if falsy { String::new() } else { values::js(v) }
}

// Публикация после COMMIT: поля, которых нет у события, Node передаёт как null.
fn with_event(mut response: JsonResponse, event: Value) -> JsonResponse {
    response.comms.push(event);
    response
}

enum Place {
    Deal(i64),
    Lead(i64),
    Chat(i64),
}

struct Seen {
    id: Option<i64>,
    count: usize,
}

impl Write<'_> {
    pub(super) fn inbox(&self, action: &Inbox) -> Result<JsonResponse> {
        match action {
            Inbox::Create => self.create_lead(),
            Inbox::Reject(id) | Inbox::Restore(id) | Inbox::NotSpam(id) => {
                self.resolve_lead(action, *id)
            }
            Inbox::Accept(id) => self.accept(*id),
            Inbox::ChatLead(id) => self.chat_lead(*id),
            Inbox::DealSeen(deal, key) => self.deal_seen(*deal, key),
            Inbox::ChatSeen(chat, key) => self.place_seen(Place::Chat(*chat), key),
            Inbox::LeadSeen(lead, key) => self.place_seen(Place::Lead(*lead), key),
        }
    }

    fn create_lead(&self) -> Result<JsonResponse> {
        // Без JSON у Express нет req.body: чтение поля бросает исключение.
        let (Value::Object(_) | Value::Array(_)) = self.body else {
            return Ok(error(500, "Ошибка сервера"));
        };
        let b = self.body;
        let text = |key, max| values::value(&b[key], max);
        let pipeline = values::int(&b["pipeline_id"]).unwrap_or_default();
        let (title, contact, company) = (
            text("title", 255),
            text("contact_name", 255),
            text("company_name", 255),
        );
        let (email, phone) = (text("email", 254), text("phone", 80));
        if !self.p.visible(Record::Pipeline, pipeline, Trash::Live)?
            || title.is_empty()
            || (contact.is_empty() && company.is_empty() && email.is_empty() && phone.is_empty())
            || (!email.is_empty() && !email.contains('@'))
        {
            return Ok(error(400, "Проверьте данные заявки"));
        }
        let source = text("source", 255);
        self.db.execute(
            "INSERT INTO inbox_leads (pipeline_id,title,contact_name,company_name,phone,email,website,source,message,created_by) VALUES (?,?,?,?,?,?,?,?,?,?)",
            rusqlite::params![
                pipeline,
                title,
                contact,
                company,
                phone,
                crate::sql::search::lower(&email),
                text("website", 255),
                if source.is_empty() { "Вручную".into() } else { source },
                text("message", 10000),
                self.p.me(),
            ],
        )?;
        let mut r = ok(json!({"id": self.db.last_insert_rowid()}));
        r.status = 201;
        Ok(r)
    }

    fn resolve_lead(&self, action: &Inbox, id: i64) -> Result<JsonResponse> {
        // Невидимая заявка — как несуществующая.
        if !self.p.visible(Record::Lead, id, Trash::Live)? {
            return Ok(error(404, "Заявка не найдена"));
        }
        let (status, suspicious): (String, bool) = self.db.query_row(
            "SELECT status,suspicious FROM inbox_leads WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, truthy(r.get_ref(1)?))),
        )?;
        let (refused, sql) = match action {
            Inbox::Reject(_) => (
                (status != "pending").then_some("Заявка уже обработана"),
                "UPDATE inbox_leads SET status='rejected',resolved_by=?2,resolved_at=CURRENT_TIMESTAMP WHERE id=?1",
            ),
            Inbox::Restore(_) => (
                (status != "rejected").then_some("Можно восстановить только отклонённую заявку"),
                "UPDATE inbox_leads SET status='pending',resolved_by=NULL,resolved_at=NULL WHERE id=?1",
            ),
            _ => (
                (status != "pending" || !suspicious).then_some("Заявка не под подозрением"),
                "UPDATE inbox_leads SET suspicious='' WHERE id=?1",
            ),
        };
        if let Some(text) = refused {
            return Ok(error(409, text));
        }
        let mut stmt = self.db.prepare(sql)?;
        if stmt.parameter_count() == 2 {
            stmt.execute((id, self.p.me()))?;
        } else {
            stmt.execute([id])?;
        }
        Ok(done())
    }

    // Только явное действие сотрудника создаёт заявку. Ключ проверяем ещё раз внутри транзакции.
    fn chat_lead(&self, chat: i64) -> Result<JsonResponse> {
        if !self.p.visible(Record::Chat, chat, Trash::Live)? {
            return Ok(error(404, "Диалог не найден"));
        }
        let key = or_empty(self.body.get("thread").unwrap_or(&Value::Null));
        let found = self
            .db
            .query_row(
                "SELECT pipeline_id,title,contact_name,source,peer_key,contact_id FROM chat_rooms WHERE id=? AND conv_key=?",
                (chat, key),
                |r| {
                    Ok((
                        r.get::<_, rusqlite::types::Value>(0)?,
                        r.get::<_, rusqlite::types::Value>(1)?,
                        r.get::<_, rusqlite::types::Value>(2)?,
                        r.get::<_, rusqlite::types::Value>(3)?,
                        r.get::<_, rusqlite::types::Value>(4)?,
                        r.get::<_, rusqlite::types::Value>(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((pipeline, title, contact_name, source, peer_key, contact)) = found else {
            return Ok(error(404, "Диалог не найден"));
        };
        self.db.execute(
            "INSERT INTO inbox_leads(pipeline_id,title,contact_name,source,peer_key,contact_id,created_by) VALUES (?,?,?,?,?,?,?)",
            rusqlite::params![pipeline, title, contact_name, source, peer_key, contact, self.p.me()],
        )?;
        let lead = self.db.last_insert_rowid();
        self.db.execute(
            "UPDATE deal_communications SET chat_id=NULL,inbox_lead_id=? WHERE chat_id=?",
            (lead, chat),
        )?;
        self.db
            .execute("DELETE FROM chat_rooms WHERE id=?", [chat])?;
        let mut r = ok(json!({"id": lead}));
        r.status = 201;
        Ok(with_event(
            r,
            json!({"what": "moved", "inbox_lead_id": lead}),
        ))
    }

    fn deal_seen(&self, deal: i64, key: &str) -> Result<JsonResponse> {
        const MISSING: &str = "Переписка не найдена";
        if !thread(key) {
            return Ok(error(400, "Проверьте ключ переписки"));
        }
        let given = self.body.get("through_id");
        // Без see.notes переписки не видно: как несуществующая.
        if !self.p.may_mark_comms_seen() || (given.is_some() && !self.p.may_contact_client()) {
            return Ok(error(404, MISSING));
        }
        let seen = match given {
            // Старые вкладки не передают номер сообщения и отмечают только внутри CRM.
            None => {
                let ids = self
                    .db
                    .prepare(
                        "UPDATE deal_communications SET seen_at=CURRENT_TIMESTAMP
  WHERE deal_id=@deal AND conv_key=@key AND direction='incoming' AND seen_at IS NULL AND integration_id IS NOT NULL
  RETURNING id",
                    )?
                    .query_map(named_params! {"@deal": deal, "@key": key}, |r| r.get(0))?
                    .collect::<Result<Vec<i64>>>()?;
                Some(Seen {
                    id: ids.iter().max().copied(),
                    count: ids.len(),
                })
            }
            Some(v) => {
                let Some(n) = through(v) else {
                    return Ok(error(400, "Проверьте номер сообщения"));
                };
                self.mark_displayed(Place::Deal(deal), key, n)?
            }
        };
        let Some(seen) = seen else {
            return Ok(error(404, MISSING));
        };
        // Новых не было: есть ли такой разговор в сделке вообще (выдуманный ключ — 404).
        if seen.count == 0
            && !self
                .db
                .prepare_cached(
                    "SELECT id FROM deal_communications WHERE deal_id=@deal AND conv_key=@key AND kind IN ('message','email') AND source='integration'
    AND integration_id IS NOT NULL AND channel IS NOT NULL AND peer IS NOT NULL AND peer<>''
  ORDER BY id DESC LIMIT 1",
                )?
                .exists(named_params! {"@deal": deal, "@key": key})?
        {
            return Ok(error(404, MISSING));
        }
        Ok(self.seen_answer(seen, json!({"deal_id": deal})))
    }

    fn place_seen(&self, place: Place, key: &str) -> Result<JsonResponse> {
        let Some(n) = self
            .body
            .get("through_id")
            .and_then(through)
            .filter(|_| thread(key))
        else {
            return Ok(error(400, "Проверьте ключ переписки и номер сообщения"));
        };
        let (visible, missing, event) = match place {
            Place::Chat(id) => (
                self.p.may_contact_client()
                    && self.p.may_mark_comms_seen()
                    && self.p.visible(Record::Chat, id, Trash::Live)?,
                "Диалог не найден",
                json!({"chat_id": id}),
            ),
            Place::Lead(id) => (
                self.p.may_mark_comms_seen()
                    && self.p.may_contact_client()
                    && self.p.visible(Record::Lead, id, Trash::Live)?,
                "Переписка не найдена",
                json!({"inbox_lead_id": id}),
            ),
            Place::Deal(_) => unreachable!(),
        };
        if !visible {
            return Ok(error(404, missing));
        }
        match self.mark_displayed(place, key, n)? {
            Some(seen) => Ok(self.seen_answer(seen, event)),
            None => Ok(error(404, missing)),
        }
    }

    fn seen_answer(&self, seen: Seen, place: Value) -> JsonResponse {
        let r = ok(json!({"ok": true, "seen": seen.count}));
        if seen.count == 0 {
            return r;
        }
        let mut event = json!({"what": "seen", "communication_id": seen.id});
        if let (Value::Object(e), Value::Object(p)) = (&mut event, place) {
            e.extend(p);
        }
        with_event(r, event)
    }

    // Из браузера приходит только граница в CRM. Аккаунт, собеседника и номер
    // сообщения Telegram берём из новых входящих этого подключения.
    fn mark_displayed(&self, place: Place, key: &str, through: i64) -> Result<Option<Seen>> {
        let (filter, id) = match place {
            Place::Chat(id) => ("chat_id=@place AND kind='message'", id),
            Place::Lead(id) => ("inbox_lead_id=@place AND kind='message'", id),
            Place::Deal(id) => ("deal_id=@place AND kind IN ('message','email')", id),
        };
        let scope = format!(
            "{filter} AND conv_key=@key AND source='integration' AND integration_id IS NOT NULL"
        );
        let args = named_params! {"@place": id, "@key": key, "@through": through};
        if !self
            .db
            .prepare_cached(&format!(
                "SELECT id FROM deal_communications WHERE id=@through AND {scope}"
            ))?
            .exists(args)?
        {
            return Ok(None);
        }
        let rows = self
            .db
            .prepare_cached(&format!(
                "UPDATE deal_communications SET seen_at=CURRENT_TIMESTAMP
      WHERE {scope} AND id<=@through AND seen_at IS NULL AND direction='incoming'
      RETURNING id,channel,external_id,integration_id"
            ))?
            .query_map(args, |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>>>()?;
        static CHANNEL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^tg_personal(?:_\d+)?$").unwrap());
        static EXTERNAL: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^(tg@([1-9]\d{0,15})\.[gs]?[1-9]\d{0,15}):([1-9]\d{0,9})$").unwrap()
        });
        let portal = std::env::var("TODAY_CRM_TELEGRAM_PORTAL").as_deref() == Ok("1");
        // Последнее сообщение каждого собеседника в порядке первого появления, как Map в Node.
        let mut latest: Vec<(String, i64, usize)> = Vec::new();
        for (i, (_, channel, external, _)) in rows.iter().enumerate() {
            let (Some(channel), Some(external)) = (channel, external) else {
                continue;
            };
            if !portal || !CHANNEL.is_match(channel) {
                continue;
            }
            let Some(m) = EXTERNAL.captures(external) else {
                continue;
            };
            if channel != "tg_personal" && *channel != format!("tg_personal_{}", &m[2]) {
                continue;
            }
            let number: i64 = m[3].parse().unwrap_or(i64::MAX);
            let peer = &m[1];
            let known = latest.iter().position(|e| e.0 == peer);
            if number <= 2_147_483_647 && number > known.map_or(0, |k| latest[k].1) {
                match known {
                    Some(k) => (latest[k].1, latest[k].2) = (number, i),
                    None => latest.push((peer.into(), number, i)),
                }
            }
        }
        for (_, _, i) in latest {
            let (id, channel, external, link) = &rows[i];
            self.queue_read(*id, channel, external, *link)?;
        }
        Ok(Some(Seen {
            id: rows.iter().map(|r| r.0).max(),
            count: rows.len(),
        }))
    }

    // Внутреннее событие не входит в каталог подписок. Доставка только на подписанный адрес своего мостика:
    // облако — edge, своя установка — контейнер коннектора (TODAY_CRM_TELEGRAM_HOOKS).
    fn queue_read(
        &self,
        id: i64,
        channel: &Option<String>,
        external: &Option<String>,
        link: Option<i64>,
    ) -> Result<()> {
        let Some((endpoint, url)) = self
            .db
            .query_row(
                "SELECT w.id,w.url FROM integration_links l JOIN webhook_endpoints w ON w.id=l.webhook_endpoint_id
    WHERE l.id=? AND l.active=1 AND w.active=1 AND l.kind='messaging'",
                [link],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()?
        else {
            return Ok(());
        };
        let hooks = std::env::var("TODAY_CRM_TELEGRAM_HOOKS")
            .or_else(|_| std::env::var("OPENCRM_TELEGRAM_HOOKS"))
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "http://edge:3088".into());
        let pattern = format!("^{}/send/[a-f0-9-]{{36}}$", regex::escape(&hooks));
        if !Regex::new(&pattern).is_ok_and(|r| r.is_match(url.as_deref().unwrap_or("null"))) {
            return Ok(());
        }
        let payload = stringify(json!({"id": id, "channel": channel, "external_id": external}));
        self.db.execute(
            "INSERT INTO webhook_events(event_type,payload_json) VALUES ('telegram.read',?)",
            [payload],
        )?;
        let event = self.db.last_insert_rowid();
        self.db.execute(
            "INSERT INTO webhook_deliveries(endpoint_id,event_id) VALUES (?,?)",
            (endpoint, event),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_semantics_of_inputs() {
        assert!(thread("abcdefghijklmnopqrst_-"));
        assert!(!thread("abcdefghijklmnopqrst_"));
        assert_eq!(through(&json!(5.0)), Some(5));
        assert_eq!(through(&json!("5")), None);
        assert_eq!(through(&json!(0)), None);
        assert_eq!(through(&json!(9_007_199_254_740_992_u64)), None);
        assert_eq!(or_empty(&json!(0)), "");
        assert_eq!(or_empty(&json!(7)), "7");
        assert_eq!(or_empty(&json!([1, 2])), "1,2");
        assert_eq!(or_empty(&json!({})), "[object Object]");
    }
}
