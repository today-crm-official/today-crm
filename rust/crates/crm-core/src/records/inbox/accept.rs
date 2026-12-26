//! Принятие заявки «Входящих» в сделку: POST /api/inbox/:id/accept
//! и перенос её звонков и сообщений.
//! Заявка привязывается к уже заведённым записям так же, как их находит поиск дублей.
use super::super::{Entity, Write, deal::placed_phone, values};
use crate::{
    access::{Record, Trash, catalog::CONTACTS_CREATE},
    auth::JsonResponse,
    response::{error, ok},
    sql::duplicates::phone as phone_key,
};
use regex::Regex;
use rusqlite::{OptionalExtension, Result, named_params, params, types::Value as Sql};
use serde_json::{Value, json};
use std::sync::LazyLock;

// Поля заявки как строки JavaScript: NULL — пустая строка для проверок «есть ли».
struct Lead {
    pipeline: i64,
    status: String,
    title: Sql,
    contact_name: String,
    company_name: String,
    email: String,
    phone: String,
    website: Sql,
    source: Sql,
    message: Sql,
    contact: Option<i64>,
    peer_key: Option<String>,
}

// value(v, max) над значением столбца: только строка, обрезка по UTF-16.
fn cut(s: &str, max: usize) -> String {
    values::value(&Value::String(s.into()), max)
}

// normalizeEmail(value(v, 254)): без пробелов и строчными, как toLowerCase.
fn email_value(s: &str) -> String {
    crate::sql::search::lower(&cut(s, 254).replace(crate::space, ""))
}

fn valid_email(s: &str) -> bool {
    static VALID: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[^@]+@[^@.][^@]*\.[^@.]+$").unwrap());
    s.is_empty() || VALID.is_match(s)
}

// Ключ собеседника: по нему сообщения складываются в одну заявку.
fn peer_key(link: i64, channel: Option<&str>, peer: &str) -> String {
    static SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"@[A-Za-z0-9_.-]+$").unwrap());
    let handle = peer.trim_matches(crate::space);
    let phone = if handle.is_empty()
        || (matches!(channel, Some("telegram" | "email")) && !handle.starts_with('+'))
    {
        None
    } else {
        SUFFIX
            .replace(handle, "")
            .split([',', ';', '/', '\n'])
            .find_map(phone_key)
    };
    match phone {
        Some(p) => format!("phone:{p}"),
        None if !handle.is_empty() => format!("{link}:{}:{handle}", channel.unwrap_or("")),
        None => "contact:null".into(),
    }
}

impl Write<'_> {
    fn lead_row(&self, id: i64) -> Result<Lead> {
        let s = |v: Option<String>| v.unwrap_or_default();
        self.db.query_row(
            "SELECT pipeline_id,status,title,contact_name,company_name,email,phone,website,source,message,contact_id,peer_key FROM inbox_leads WHERE id=?",
            [id],
            |r| {
                Ok(Lead {
                    pipeline: r.get(0)?,
                    status: s(r.get(1)?),
                    title: r.get(2)?,
                    contact_name: s(r.get(3)?),
                    company_name: s(r.get(4)?),
                    email: s(r.get(5)?),
                    phone: s(r.get(6)?),
                    website: r.get(7)?,
                    source: r.get(8)?,
                    message: r.get(9)?,
                    contact: r.get(10)?,
                    peer_key: r.get(11)?,
                })
            },
        )
    }

    // Компания: сначала по сайту (защита от дублей) — найденная берётся, даже невидимая.
    // Иначе по названию среди видимых: первая по номеру, как duplicates.existing.
    fn lead_company(&self, lead: &Lead) -> Result<Option<i64>> {
        if lead.company_name.is_empty() {
            return Ok(None);
        }
        if let Sql::Text(site) = &lead.website
            && !site.is_empty()
            && let Some(hit) = self
                .hits(Entity::Company, &json!({"website": site}), &[], None)?
                .first()
        {
            return Ok(Some(hit.0));
        }
        let key = crate::sql::duplicates::company(&lead.company_name);
        if key.is_empty() {
            return Ok(None);
        }
        let ids = self
            .db
            .prepare_cached(
                "SELECT c.id FROM entity_keys k JOIN companies c ON c.id=k.entity_id
                 WHERE k.kind='company' AND k.key=? AND c.deleted_at IS NULL ORDER BY c.id",
            )?
            .query_map([format!("name:{key}")], |r| r.get::<_, i64>(0))?
            .collect::<Result<Vec<_>>>()?;
        for id in ids {
            if self.p.visible(Record::Company, id, Trash::Live)? {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    // Контакт: известный заявке (из мессенджера), пока не в корзине; иначе по телефону
    // и почте — найденный берётся, даже если принимающий его не видит.
    fn lead_contact(&self, lead: &Lead) -> Result<Option<i64>> {
        if let Some(id) = lead.contact
            && let Some(id) = self
                .db
                .query_row(
                    "SELECT id FROM contacts WHERE id=? AND deleted_at IS NULL",
                    [id],
                    |r| r.get(0),
                )
                .optional()?
        {
            return Ok(Some(id));
        }
        if lead.email.is_empty() && lead.phone.is_empty() {
            return Ok(None);
        }
        let (phone, work) = placed_phone(&Value::String(lead.phone.clone()));
        let draft = json!({"phone": phone, "work_phone": work, "email": email_value(&lead.email)});
        Ok(self
            .hits(Entity::Contact, &draft, &[], None)?
            .first()
            .map(|h| h.0))
    }

    pub(super) fn accept(&self, id: i64) -> Result<JsonResponse> {
        if !self.p.visible(Record::Lead, id, Trash::Live)? {
            return Ok(error(404, "Заявка не найдена"));
        }
        let lead = self.lead_row(id)?;
        if lead.status != "pending" {
            return Ok(error(409, "Заявка уже обработана"));
        }
        // Без JSON у Express нет req.body: чтение поля бросает исключение.
        if !matches!(self.body, Value::Object(_) | Value::Array(_)) {
            return Ok(error(500, "Ошибка сервера"));
        }
        let me = self.p.me();
        let stage = values::int(&self.body["stage_id"]).unwrap_or_default();
        let owner = values::int(&self.body["owner_id"]).unwrap_or(me);
        let target: Option<(i64, String)> = self
            .db
            .query_row(
                "SELECT pipeline_id,kind FROM stages WHERE id=?",
                [stage],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    ))
                },
            )
            .optional()?;
        if !target.is_some_and(|(pipe, kind)| pipe == lead.pipeline && kind == "active")
            || !self.p.active_user(owner)?
        {
            return Ok(error(400, "Выберите рабочий этап этой воронки"));
        }
        if !self.p.may_assign_owner(owner)? {
            return Ok(self.owner_denied());
        }
        let found_company = self.lead_company(&lead)?;
        let found_contact = self.lead_contact(&lead)?;
        let has_data = !lead.contact_name.is_empty()
            || !lead.email.is_empty()
            || !lead.phone.is_empty()
            || found_contact.is_some();
        // Заявка из мессенджера без номера и имени (Telegram): контакт заводится по собеседнику,
        // иначе его следующее сообщение снова пришло бы новой заявкой.
        let peer_name: Option<String> = if has_data {
            None
        } else {
            self.db
                .query_row(
                    "SELECT peer FROM deal_communications
  WHERE inbox_lead_id=@lead AND channel IS NOT NULL AND peer IS NOT NULL AND peer<>'' ORDER BY id LIMIT 1",
                    named_params! {"@lead": id},
                    |r| r.get(0),
                )
                .optional()?
        };
        let entity_owner = if self.p.may_own_entity(owner)? {
            owner
        } else {
            me
        };
        let creates = self.p.can(CONTACTS_CREATE);
        if !lead.company_name.is_empty() && !creates && found_company.is_none() {
            return Ok(error(403, "Нет прав на создание компании"));
        }
        let person_data = !lead.contact_name.is_empty()
            || !lead.email.is_empty()
            || !lead.phone.is_empty()
            || peer_name.as_deref().is_some_and(|s| !s.is_empty());
        if person_data && !creates && found_contact.is_none() {
            return Ok(error(403, "Нет прав на создание контакта"));
        }
        let mut company = None;
        if !lead.company_name.is_empty() {
            company = match found_company {
                Some(id) => Some(id),
                None => {
                    self.db.execute(
                        "INSERT INTO companies (name,owner_id,website) VALUES (?,?,?)",
                        params![lead.company_name, entity_owner, lead.website],
                    )?;
                    let created = self.db.last_insert_rowid();
                    self.event(
                        Entity::Company,
                        created,
                        "Компания создана из входящей заявки",
                    )?;
                    Some(created)
                }
            };
        }
        let (phone, work) = placed_phone(&Value::String(lead.phone.clone()));
        let mail = email_value(&lead.email);
        let mut contact = None;
        if found_contact.is_some() || person_data {
            contact = match found_contact {
                Some(id) => Some(id),
                None => {
                    let (name, first, last) = if lead.contact_name.is_empty() {
                        let label = [&lead.email, &lead.phone]
                            .into_iter()
                            .find(|s| !s.is_empty())
                            .cloned()
                            .or(peer_name.clone())
                            .unwrap_or_default();
                        (label.clone(), label, String::new())
                    } else {
                        values::person(&json!({"name": lead.contact_name}), &Value::Null)
                    };
                    self.db.execute(
                        "INSERT INTO contacts (name,first_name,last_name,company_id,owner_id,phone,work_phone,email) VALUES (?,?,?,?,?,?,?,?)",
                        params![name, first, last, company, entity_owner, phone, work, if valid_email(&mail) { mail.as_str() } else { "" }],
                    )?;
                    let created = self.db.last_insert_rowid();
                    self.event(
                        Entity::Contact,
                        created,
                        "Контакт создан из входящей заявки",
                    )?;
                    Some(created)
                }
            };
        }
        // Дописывание — до привязки: только в контакт, который принимающий уже видел.
        if let Some(found) = found_contact {
            self.adopt_contact(found, &phone, &work, &mail)?;
        }
        self.db.execute(
            "INSERT INTO deals (name,stage_id,company_id,contact_id,owner_id,source,description) VALUES (?,?,?,?,?,?,?)",
            params![lead.title, stage, company, contact, owner, lead.source, lead.message],
        )?;
        let deal = self.db.last_insert_rowid();
        self.db.execute(
            "UPDATE inbox_leads SET status='accepted',deal_id=?,resolved_by=?,resolved_at=CURRENT_TIMESTAMP WHERE id=?",
            (deal, me, id),
        )?;
        if let Some(c) = contact {
            self.db.execute(
                "INSERT OR IGNORE INTO deal_contacts (deal_id,contact_id) VALUES (?,?)",
                (deal, c),
            )?;
        }
        // Найденные записи: в их журнал — привязка к сделке.
        if let Some(c) = found_company {
            self.event(
                Entity::Company,
                c,
                &format!("Привязана к сделке #{deal}: тот же телефон, почта или ИНН"),
            )?;
        }
        if let Some(c) = found_contact {
            self.event(
                Entity::Contact,
                c,
                &format!("Привязан к сделке #{deal}: тот же телефон, почта или ИНН"),
            )?;
        }
        self.deal_event(deal, &format!("Заявка #{id} принята"))?;
        let moved = self.move_lead_comms(id, deal, contact, lead.peer_key.as_deref())?;
        if moved > 0 {
            self.deal_event(
                deal,
                &format!("Перенесено из заявки звонков и сообщений: {moved}"),
            )?;
        }
        self.enter(deal, stage, me)?;
        let mut r = ok(json!({"ok": true, "deal_id": deal}));
        if moved > 0 {
            r.comms
                .push(json!({"what": "moved", "deal_id": deal, "inbox_lead_id": id}));
        }
        Ok(r)
    }

    // Записи заявки — в сделку; собеседник мессенджера запоминается за контактом сделки.
    // У заявки с ключом собеседника — только тот, чей ключ с ним совпадает.
    fn move_lead_comms(
        &self,
        lead: i64,
        deal: i64,
        contact: Option<i64>,
        lead_key: Option<&str>,
    ) -> Result<usize> {
        let peers = self
            .db
            .prepare(
                "SELECT DISTINCT integration_id,channel,peer,contact_id FROM deal_communications
  WHERE inbox_lead_id=@lead AND integration_id IS NOT NULL AND channel IS NOT NULL AND peer IS NOT NULL AND peer<>''",
            )?
            .query_map(named_params! {"@lead": lead}, |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>>>()?;
        for (link, channel, peer, own) in peers {
            let Some(person) = own.or(contact) else {
                continue;
            };
            if lead_key.is_some_and(|k| k != peer_key(link, Some(&channel), &peer)) {
                continue;
            }
            self.db.execute(
                "INSERT OR IGNORE INTO channel_peers (integration_id,channel,peer,contact_id) VALUES (?,?,?,?)",
                params![link, channel, peer, person],
            )?;
        }
        self.db.execute(
            "UPDATE deal_communications SET deal_id=@deal,inbox_lead_id=NULL,
  contact_id=COALESCE(contact_id,@contact) WHERE inbox_lead_id=@lead",
            named_params! {"@deal": deal, "@contact": contact, "@lead": lead},
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_keys_follow_resolve_js() {
        assert_eq!(
            peer_key(3, Some("whatsapp"), "79161234567@c.us"),
            "phone:79161234567"
        );
        assert_eq!(peer_key(3, Some("telegram"), "ivan"), "3:telegram:ivan");
        assert_eq!(
            peer_key(3, Some("telegram"), "+7 916 123-45-67"),
            "phone:79161234567"
        );
        assert_eq!(
            peer_key(3, Some("tg_personal"), "tg@1.2"),
            "3:tg_personal:tg@1.2"
        );
        assert_eq!(peer_key(3, None, " "), "contact:null");
        assert_eq!(email_value(" A@B.C "), "a@b.c");
        assert!(!valid_email("нет"));
    }
}
