//! Запись карточек под общей транзакцией Writer. Индекс поиска догоняет метки позже.
use crate::{
    access::{
        Action, Decision, Policy, Record, Trash, catalog::*, present::Kind, route::Declaration,
    },
    auth::JsonResponse,
    db::Actor,
    query::{positive, truncate},
    response::{error, forbidden, object, ok, stringify},
    routes::id,
    space,
};
use http::{HeaderMap, Method};
use rusqlite::{Connection, OptionalExtension, Result, params};
use serde_json::{Value, json};
use std::collections::HashSet;
pub(crate) mod api;
mod bulk;
mod cards;
mod checklist;
pub mod copy;
pub(crate) mod csv;
mod deal;
mod enter;
pub(crate) mod idle;
pub(crate) mod schedule;
mod tasks;
use checklist::Checklist;
use schedule::now_iso;
pub(crate) mod comms;
pub(crate) mod duplicates;
pub(crate) mod fields;
pub(crate) mod form;
pub(crate) use comms::Comms;
mod inbox;
pub(crate) use inbox::Inbox;
mod links;
mod mailings;
pub(crate) use mailings::Mailing;
mod mass;
mod merge;
use mass::Mass;
mod notes;
mod undo;
pub(crate) mod values;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Entity {
    Contact,
    Company,
}
use Entity::*;
impl Entity {
    fn record(self) -> Record {
        match self {
            Contact => Record::Contact,
            Company => Record::Company,
        }
    }

    fn table(self) -> &'static str {
        self.record().table()
    }

    fn kind(self) -> &'static str {
        match self {
            Contact => "contact",
            Company => "company",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "contact" => Some(Contact),
            "company" => Some(Company),
            _ => None,
        }
    }

    fn from_table(s: &str) -> Option<Self> {
        match s {
            "contacts" => Some(Contact),
            "companies" => Some(Company),
            _ => None,
        }
    }
}
pub(crate) enum Operation {
    Save(Entity, Option<i64>),
    Field(i64, i64),
    Delete(Entity, i64),
    Restore(Entity, i64),
    Merge,
    Unmerge(i64),
    Dismiss,
    Task(Option<i64>),
    RestoreTask(i64),
    ChangeTasks(Option<i64>),
    CreateTasks,
    Mass(Mass),
    Item(i64, Checklist),
    BulkDeals,
    QuickDeal,
    DuplicateDeal(i64),
    NewContact(i64),
    CreateDeal,
    DeleteDeal(i64),
    RestoreDeal(i64),
    AddContact(i64),
    RemoveContact(i64, i64),
    EditDeal(i64),
    Position(i64),
    DealNote(i64, Option<i64>),
    EntityNote(Option<Entity>, i64),
    Undo(String),
    Inbox(Inbox),
    Comms(Comms),
    // «Применить к текущим» у правила этапа.
    ApplyTrigger(i64),
    // Файл CSV с экрана сделок; контактов и компаний (None — неизвестный список, ответ 404).
    DealsCsv,
    EntitiesCsv(Option<Entity>),
    Mailing(Mailing),
}
impl Operation {
    pub fn parse(method: &Method, path: &str, query: &str) -> Option<(Declaration, Self)> {
        let parts = path.split('/').collect::<Vec<_>>();
        let entity = |s: &str| Entity::from_table(s);
        let inbox = |action| {
            (
                Declaration::need(&[SECTION_INBOX, DEALS_CREATE]),
                Self::Inbox(action),
            )
        };
        let key = |t: &str| (!t.is_empty()).then(|| t.to_string());
        // Управление рассылками. По ключу запись с
        // settings.integrations — только из браузера (Denial::BrowserOnly).
        let mailing = |action| {
            (
                Declaration::need(&[SETTINGS_INTEGRATIONS, DEALS_EDIT, SEE_NOTES]),
                Self::Mailing(action),
            )
        };
        Some(match (method.as_str(), parts.as_slice()) {
            ("POST", ["import", "deals.csv"]) => {
                (Declaration::need(&[DEALS_IMPORT]), Self::DealsCsv)
            }
            ("POST", ["import", file]) => {
                let kind = file.strip_suffix(".csv").filter(|s| !s.is_empty())?;
                (
                    Declaration::need(&[CONTACTS_IMPORT]),
                    Self::EntitiesCsv(entity(kind)),
                )
            }
            ("POST", ["mailings"]) => mailing(Mailing::Create),
            ("PUT", ["mailings", n]) => mailing(Mailing::Update(id(n)?)),
            ("POST", ["mailings", n, act]) if !act.is_empty() => {
                mailing(Mailing::Change(id(n)?, act.to_string()))
            }
            // Express 5 разбирает строку запроса querystring: повтор даёт массив, это 400.
            ("PUT", ["deals", n, "mailing-contact"]) => (
                Declaration::need(&[DEALS_EDIT, SEE_NOTES]),
                Self::Mailing(Mailing::Contact(
                    id(n)?,
                    crate::query::Query::parse(query)
                        .single("thread")
                        .to_owned(),
                )),
            ),
            ("POST", ["inbox"]) => inbox(Inbox::Create),
            ("POST", ["inbox", n, "reject"]) => inbox(Inbox::Reject(id(n)?)),
            ("POST", ["inbox", n, "restore"]) => inbox(Inbox::Restore(id(n)?)),
            ("POST", ["inbox", n, "not-spam"]) => inbox(Inbox::NotSpam(id(n)?)),
            ("POST", ["inbox", n, "accept"]) => inbox(Inbox::Accept(id(n)?)),
            ("POST", ["chats", n, "lead"]) => inbox(Inbox::ChatLead(id(n)?)),
            ("POST", ["deals", n, "conversations", t, "seen"]) => (
                Declaration::signed_in(),
                Self::Inbox(Inbox::DealSeen(id(n)?, key(t)?)),
            ),
            ("POST", ["chats", n, "conversations", t, "seen"]) => (
                Declaration::need(&[SECTION_INBOX]),
                Self::Inbox(Inbox::ChatSeen(id(n)?, key(t)?)),
            ),
            ("POST", ["inbox", n, "conversations", t, "seen"]) => (
                Declaration::need(&[SECTION_INBOX]),
                Self::Inbox(Inbox::LeadSeen(id(n)?, key(t)?)),
            ),
            ("POST", ["deals", n, "communications"]) => (
                Declaration::need(&[DEALS_EDIT]),
                Self::Comms(Comms::Manual(id(n)?)),
            ),
            ("PATCH", ["deals", n, "communications", c]) => (
                Declaration::need(&[DEALS_EDIT]),
                Self::Comms(Comms::Edit(id(n)?, id(c)?)),
            ),
            ("POST", ["deals", n, "call"]) => (
                Declaration::need(&[DEALS_EDIT]),
                Self::Comms(Comms::Call(id(n)?)),
            ),
            ("POST", ["deals", n, "messages"]) => (
                Declaration::need(&[DEALS_EDIT]),
                Self::Comms(Comms::Message(id(n)?)),
            ),
            ("POST", ["deals", n, "communications", c, "retry"]) => (
                Declaration::need(&[DEALS_EDIT]),
                Self::Comms(Comms::Retry(id(n)?, id(c)?)),
            ),
            ("POST", ["deals", n, "conversations", t, "link-contact"]) => (
                Declaration::need(&[DEALS_EDIT]),
                Self::Comms(Comms::LinkContact(id(n)?, key(t)?)),
            ),
            ("POST", ["chats", t, "messages"]) => (
                Declaration::need(&[SECTION_INBOX, DEALS_EDIT]),
                Self::Comms(Comms::Chat(key(t)?)),
            ),
            ("POST", ["entities", "bulk-task"]) => {
                (Declaration::need(&[TASKS_CREATE]), Self::CreateTasks)
            }
            ("POST", ["entities", "bulk"]) => (
                Declaration::need_any(&[CONTACTS_EDIT, CONTACTS_DELETE]),
                Self::Mass(Mass::Edit),
            ),
            ("POST", ["entities", "bulk-field"]) => {
                (Declaration::need(&[CONTACTS_EDIT]), Self::Mass(Mass::Field))
            }
            ("POST", ["entities", "bulk-delete"]) => (
                Declaration::need(&[CONTACTS_DELETE]),
                Self::Mass(Mass::Delete),
            ),
            ("POST", ["tasks", "bulk"]) => (
                Declaration::need_any(&[TASKS_EDIT, TASKS_DELETE]),
                Self::ChangeTasks(None),
            ),
            ("DELETE", ["tasks", n]) => (
                Declaration::need(&[TASKS_DELETE]),
                Self::ChangeTasks(Some(id(n)?)),
            ),
            ("POST", ["tasks", n, "restore"]) => (
                Declaration::need(&[TASKS_CREATE]),
                Self::RestoreTask(id(n)?),
            ),
            ("POST", ["tasks"]) => (Declaration::need(&[TASKS_CREATE]), Self::Task(None)),
            ("PATCH", ["tasks", n]) => (Declaration::need(&[TASKS_EDIT]), Self::Task(Some(id(n)?))),
            ("POST", ["tasks", n, "checklist"]) => (
                Declaration::need(&[TASKS_EDIT]),
                Self::Item(id(n)?, Checklist::Add),
            ),
            ("PATCH", ["tasks", n, "checklist", i]) => (
                Declaration::need(&[TASKS_EDIT]),
                Self::Item(id(n)?, Checklist::Edit(id(i)?)),
            ),
            ("DELETE", ["tasks", n, "checklist", i]) => (
                Declaration::need(&[TASKS_EDIT]),
                Self::Item(id(n)?, Checklist::Remove(id(i)?)),
            ),
            ("POST", ["deals", "bulk"]) => (
                Declaration::need_any(&[DEALS_EDIT, DEALS_DELETE]),
                Self::BulkDeals,
            ),
            ("POST", ["deals", "quick"]) => (Declaration::need(&[DEALS_CREATE]), Self::QuickDeal),
            ("POST", ["deals", n, "duplicate"]) => (
                Declaration::need(&[DEALS_CREATE]),
                Self::DuplicateDeal(id(n)?),
            ),
            ("POST", ["deals", n, "contacts", "new"]) => (
                Declaration::need(&[DEALS_EDIT, CONTACTS_CREATE]),
                Self::NewContact(id(n)?),
            ),
            ("POST", ["deals"]) => (Declaration::need(&[DEALS_CREATE]), Self::CreateDeal),
            ("POST", ["deals", n, "restore"]) => (
                Declaration::need(&[DEALS_CREATE]),
                Self::RestoreDeal(id(n)?),
            ),
            ("DELETE", ["deals", n]) => {
                (Declaration::need(&[DEALS_DELETE]), Self::DeleteDeal(id(n)?))
            }
            ("POST", ["deals", n, "contacts"]) => {
                (Declaration::need(&[DEALS_EDIT]), Self::AddContact(id(n)?))
            }
            ("DELETE", ["deals", n, "contacts", c]) => (
                Declaration::need(&[DEALS_EDIT]),
                Self::RemoveContact(id(n)?, id(c)?),
            ),
            ("PATCH", ["deals", n]) => (Declaration::need(&[DEALS_EDIT]), Self::EditDeal(id(n)?)),
            ("PUT", ["deals", n, "position"]) => {
                (Declaration::need(&[DEALS_EDIT]), Self::Position(id(n)?))
            }
            ("POST", ["deals", deal, "notes"]) => (
                Declaration::need(&[NOTES_CREATE]),
                Self::DealNote(id(deal)?, None),
            ),
            ("PATCH", ["deals", deal, "notes", note]) => (
                Declaration::need(&[NOTES_CREATE]),
                Self::DealNote(id(deal)?, Some(id(note)?)),
            ),
            ("POST", ["entity-notes", kind, n]) if !kind.is_empty() => (
                Declaration::need(&[NOTES_CREATE]),
                Self::EntityNote(Entity::parse(kind), id(n)?),
            ),
            ("POST", ["duplicates", "dismiss"]) => {
                (Declaration::need(&[CONTACTS_EDIT]), Self::Dismiss)
            }
            ("POST", ["merge"]) => (
                Declaration::need(&[CONTACTS_EDIT, SEE_CONTACT_DETAILS]),
                Self::Merge,
            ),
            ("POST", ["merges", n, "undo"]) => (
                Declaration::need(&[CONTACTS_EDIT, SEE_CONTACT_DETAILS]),
                Self::Unmerge(id(n)?),
            ),
            ("POST", [table]) => (
                Declaration::need(&[CONTACTS_CREATE]),
                Self::Save(entity(table)?, None),
            ),
            ("PATCH", [table, n]) => (
                Declaration::need(&[CONTACTS_EDIT]),
                Self::Save(entity(table)?, Some(id(n)?)),
            ),
            ("PUT", ["custom-fields", f, "values", n]) => (
                Declaration::need_any(&[DEALS_EDIT, CONTACTS_EDIT]),
                Self::Field(id(f)?, id(n)?),
            ),
            ("DELETE", [table, n]) => (
                Declaration::need(&[CONTACTS_DELETE]),
                Self::Delete(entity(table)?, id(n)?),
            ),
            ("POST", [table, n, "restore"]) => (
                Declaration::need(&[CONTACTS_CREATE]),
                Self::Restore(entity(table)?, id(n)?),
            ),
            ("POST", ["triggers", n, "apply"]) => (
                Declaration::need(&[crate::access::catalog::SETTINGS_PIPELINES]),
                Self::ApplyTrigger(id(n)?),
            ),
            ("POST", ["undo", token]) if !token.is_empty() => {
                (Declaration::signed_in(), Self::Undo(token.to_string()))
            }
            _ => return None,
        })
    }

    pub fn run(
        &self,
        db: &Connection,
        p: &Policy<'_>,
        actor: &Actor,
        headers: &HeaderMap,
        body: &Value,
    ) -> Result<JsonResponse> {
        let ctx = Write {
            db,
            p,
            actor,
            body,
            lang: headers
                .get("x-lang")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("ru"),
            headers: Some(headers),
        };
        match self {
            Self::CreateTasks => ctx.create_tasks(),
            Self::Mass(action) => ctx.mass(action),
            Self::ChangeTasks(n) => ctx.change_tasks(*n),
            Self::RestoreTask(n) => ctx.restore_task(*n),
            Self::Task(n) => ctx.task(*n),
            Self::Item(n, action) => ctx.checklist(*n, *action),
            Self::BulkDeals => ctx.bulk_deals(),
            Self::QuickDeal => ctx.quick_deal(),
            Self::DuplicateDeal(n) => ctx.duplicate_deal(*n),
            Self::NewContact(n) => ctx.new_contact(*n),
            Self::CreateDeal => ctx.create_deal(),
            Self::DeleteDeal(n) => ctx.delete_deal(*n),
            Self::RestoreDeal(n) => ctx.restore_deal(*n),
            Self::AddContact(n) => ctx.add_contact(*n),
            Self::RemoveContact(n, c) => ctx.remove_contact(*n, *c),
            Self::EditDeal(n) => ctx.edit_deal(*n),
            Self::Position(n) => ctx.position(*n),
            Self::DealNote(deal, note) => ctx.deal_note(*deal, *note),
            Self::EntityNote(k, id) => ctx.entity_note(*k, *id),
            Self::Merge => ctx.merge(),
            Self::Dismiss => ctx.dismiss(),
            Self::Unmerge(n) => ctx.unmerge(*n, None),
            Self::Save(k, id) => ctx.save(*k, *id),
            Self::Field(f, id) => ctx.field(*f, *id),
            Self::Delete(k, id) => ctx.delete(*k, *id),
            Self::Restore(k, id) => ctx.restore(*k, *id),
            Self::Undo(token) => ctx.undo(token),
            Self::Inbox(action) => ctx.inbox(action),
            Self::Comms(action) => ctx.comms(action),
            Self::ApplyTrigger(n) => ctx.apply_trigger(*n),
            Self::Mailing(action) => ctx.mailing(action),
            Self::DealsCsv => ctx.deals_csv(),
            Self::EntitiesCsv(kind) => ctx.entities_csv(*kind),
        }
    }
}

struct Write<'a> {
    db: &'a Connection,
    p: &'a Policy<'a>,
    actor: &'a Actor,
    body: &'a Value,
    lang: &'a str,
    // Host и X-Forwarded-Proto: адрес ссылок на файлы без «Публичного адреса CRM».
    headers: Option<&'a HeaderMap>,
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn num(v: &Value) -> i64 {
    v.as_i64().unwrap_or_default()
}
fn done() -> JsonResponse {
    ok(json!({"ok":true}))
}
impl Write<'_> {
    fn row(&self, k: Entity, id: i64) -> Result<Value> {
        self.db.query_row(
            &format!("SELECT * FROM {} WHERE id=?", k.table()),
            [id],
            object,
        )
    }

    fn event(&self, k: Entity, id: i64, message: &str) -> Result<()> {
        self.db.execute("INSERT INTO entity_activity(entity_type,entity_id,user_id,event,via) VALUES(?,?,?,?,?)",(k.kind(),id,self.p.me(),message,self.p.via()))?;
        Ok(())
    }
}
