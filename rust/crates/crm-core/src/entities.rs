mod cards;
mod chat_search;
mod duplicates;
mod inbox;
mod integrations;
pub(crate) use integrations::{LINK_SQL, link_view};
mod library;
mod lists;
pub(crate) use lists::{api_preset, api_search};
mod notices;
mod settings;
mod tags;
pub(crate) use tags::api_tags;
mod tasks;
pub(crate) use tasks::{api_task_groups, api_tasks};
pub(crate) mod transfer;
use crate::{
    access::{Action, Decision, Policy, Record, present::Kind},
    auth::JsonResponse,
    query::{self, Page, Query, positive},
    response::{error, forbidden, object, ok, page_response},
};
use rusqlite::{Connection, Result, types::Value as Param};
use serde_json::{Value, json};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Entity {
    Contact,
    Company,
}
impl Entity {
    fn record(self) -> Record {
        match self {
            Self::Contact => Record::Contact,
            Self::Company => Record::Company,
        }
    }
    fn kind(self) -> Kind {
        match self {
            Self::Contact => Kind::Contact,
            Self::Company => Kind::Company,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Contact => "contact",
            Self::Company => "company",
        }
    }
    fn missing(self) -> JsonResponse {
        error(
            404,
            match self {
                Self::Contact => "Контакт не найден",
                Self::Company => "Компания не найдена",
            },
        )
    }
}
pub(crate) enum Handler {
    Merges,
    Similar,
    Duplicates,
    FileTargets,
    Files,
    MigrationPlan,
    MigrationReport,
    Migration,
    MigrationCount(i64),
    ImportPlan(i64),
    ImportHelp,
    Recipients(i64),
    Accounts,
    Mailings,
    BrowserTemplates,
    MyKeys,
    Replies,
    Templates,
    Deliveries(i64),
    Links,
    Hooks,
    Keys,
    Triggers(i64),
    Automations(i64),
    Forms(i64),
    CopyPreview(i64),
    ReportPrefs,
    MyReports,
    AccessHistory,
    Invites,
    Rights,
    TrashDeals,
    Notifications,
    TrashExpiring,
    // «Обслуживание»: размеры, прошлый прогон и сжатие PNG.
    Maintenance,
    Chats,
    ChatMessages(i64),
    LeadMessages(i64),
    Inbox,
    List,
    EntityTrash,
    EntityTags,
    DealTags,
    TaskTrash,
    Tasks,
    Counts,
    Facets,
    Hints,
    Checklist(i64),
    Picker(Entity),
    Card(Entity, i64),
    Activity(Entity, i64),
}

pub(crate) fn read(
    db: &Connection,
    policy: &Policy<'_>,
    handler: &Handler,
    query: &Query,
) -> Result<JsonResponse> {
    let mut read = Read {
        db,
        policy,
        params: vec![],
    };
    match *handler {
        Handler::Merges => read.duplicates(query, handler),
        Handler::Similar => read.duplicates(query, handler),
        Handler::Duplicates => read.duplicates(query, handler),
        Handler::FileTargets => read.file_targets(query),
        Handler::Files => read.files(query),
        Handler::MigrationPlan => read.migration(handler),
        Handler::MigrationReport => read.migration(handler),
        Handler::Migration => read.migration(handler),
        Handler::MigrationCount(_) => read.migration(handler),
        Handler::ImportPlan(id) => read.import_plan(id),
        Handler::ImportHelp => read.import_help(),
        Handler::Recipients(_) => read.mail(query, handler),
        Handler::Accounts => read.mail(query, handler),
        Handler::Mailings => read.mail(query, handler),
        Handler::BrowserTemplates => read.mail(query, handler),
        Handler::MyKeys => read.keys(true),
        Handler::Replies => read.templates(query, true),
        Handler::Templates => read.templates(query, false),
        Handler::Deliveries(id) => read.deliveries(id),
        Handler::Links => read.links(),
        Handler::Hooks => read.hooks(),
        Handler::Keys => read.keys(false),
        Handler::Triggers(id) => read.pipeline(id, handler, query),
        Handler::Automations(id) => read.pipeline(id, handler, query),
        Handler::Forms(id) => read.pipeline(id, handler, query),
        Handler::CopyPreview(id) => read.pipeline(id, handler, query),
        Handler::ReportPrefs => read.report_prefs(),
        Handler::MyReports => read.my_reports(),
        Handler::AccessHistory => read.access_history(query),
        Handler::Invites => read.invites(),
        Handler::Rights => read.rights(),
        Handler::TrashDeals => read.trash_deals(query),
        Handler::Notifications => read.notifications(),
        Handler::TrashExpiring => crate::maintenance::expiring_response(read.db),
        Handler::Maintenance => crate::maintenance::compress::overview(read.db),
        Handler::Chats => read.dialogs(query),
        Handler::ChatMessages(id) => read.messages(query, id, Record::Chat),
        Handler::LeadMessages(id) => read.messages(query, id, Record::Lead),
        Handler::Inbox => read.inbox(query),
        Handler::EntityTags | Handler::DealTags => {
            read.tags(matches!(handler, Handler::DealTags), query)
        }
        Handler::List => read.list(query),
        Handler::EntityTrash | Handler::TaskTrash => {
            read.trash(query, matches!(handler, Handler::TaskTrash))
        }
        Handler::Tasks | Handler::Counts => read.tasks(query, matches!(handler, Handler::Counts)),
        Handler::Checklist(id) => read.checklist(id),
        Handler::Facets => read.facets(),
        Handler::Hints => read.hints(query),
        Handler::Picker(e) => read.picker(e, query),
        Handler::Activity(e, id) | Handler::Card(e, id) => {
            match read.policy.decide(e.record(), id, Action::Read)? {
                Decision::Allowed => (),
                Decision::NotVisible => return Ok(e.missing()),
                Decision::Forbidden => return Ok(forbidden()),
            }
            read.bind("id", id);
            read.bind("kind", e.name().to_owned());
            if matches!(handler, Handler::Card(..)) {
                read.card(e)
            } else {
                read.activity_page(query)
            }
        }
    }
}

struct Read<'a> {
    db: &'a Connection,
    policy: &'a Policy<'a>,
    params: Vec<(String, Param)>,
}
impl Read<'_> {
    fn bind(&mut self, key: &str, v: impl Into<Param>) {
        self.params.push((format!("@{key}"), v.into()));
    }
    fn statement(&self, sql: &str) -> Result<rusqlite::CachedStatement<'_>> {
        #[cfg(test)]
        if std::env::var_os("ENTITY_PLAN_COOKIE").is_some() {
            let mut explain = self.db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
            let mut plan = explain.raw_query();
            while let Some(row) = plan.next()? {
                let detail: String = row.get(3)?;
                if detail.starts_with("SCAN ")
                    || detail.starts_with("SEARCH ")
                    || detail.contains("TEMP B-TREE")
                {
                    println!("  {detail}");
                }
            }
        }
        let mut stmt = self.db.prepare_cached(sql)?;
        self.policy.bind(&mut stmt)?;
        for (k, v) in &self.params {
            if let Some(i) = stmt.parameter_index(k)? {
                stmt.raw_bind_parameter(i, v)?
            }
        }
        Ok(stmt)
    }
    fn rows(&self, sql: &str) -> Result<Vec<Value>> {
        let mut stmt = self.statement(sql)?;
        stmt.raw_query().mapped(object).collect()
    }
    fn page_rows(&self, sql: &str, q: &Query) -> Result<Vec<Value>> {
        let mut stmt = self.statement(sql)?;
        stmt.raw_query()
            .mapped(crate::response::page_objects(q.searching()))
            .collect()
    }
    fn one(&self, sql: &str) -> Result<Value> {
        self.rows(sql)?
            .pop()
            .ok_or(rusqlite::Error::QueryReturnedNoRows)
    }
    fn count(&self, from: &str) -> Result<i64> {
        self.statement(&format!("SELECT COUNT(*) {from}"))?
            .raw_query()
            .next()?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)?
            .get(0)
    }
    fn page(&mut self, page: Page) {
        self.bind("limit", page.limit);
        self.bind("offset", page.offset);
    }
    fn entity_select(&self, e: Entity) -> String {
        match e {
            Entity::Contact => format!(
                "SELECT r.*,co.id company_id,co.name company_name,u.name owner_name FROM contacts r
                LEFT JOIN companies co ON co.id=r.company_id AND co.deleted_at IS NULL AND {}
                LEFT JOIN users u ON u.id=r.owner_id",
                self.policy.row_sql(Record::Company, "co")
            ),
            Entity::Company => {
                "SELECT r.*,u.name owner_name FROM companies r LEFT JOIN users u ON u.id=r.owner_id"
                    .into()
            }
        }
    }
    fn picker(&mut self, e: Entity, q: &Query) -> Result<JsonResponse> {
        let k = e.record();
        if !self.policy.may_list(k) {
            return Ok(forbidden());
        }
        let page = q.page(50, 500);
        self.page(page);
        let mut filter = format!("r.deleted_at IS NULL AND {}", self.policy.list_sql(k, "r"));
        let ids = q.numbers("ids");
        if !ids.is_empty() {
            self.bind("ids", json!(ids).to_string());
            filter.push_str(" AND r.id IN (SELECT value FROM json_each(@ids))");
        }
        let table = k.table();
        let search = self.search_entity(e, &q.text("q", 120))?;
        if !search.is_empty() {
            filter.push_str(&search);
            let name = self.policy.masked_name_sql("r.name");
            let total = self.count(&format!("FROM {table} r WHERE {filter}"))?;
            let items=self.page_rows(&format!("{} WHERE {filter} ORDER BY starts_search({name},@wanted) DESC,{name} COLLATE NOCASE,r.id DESC LIMIT @limit OFFSET @offset",self.entity_select(e)),q)?;
            return crate::response::list_page(
                self.policy.present_all(e.kind(), items)?,
                total,
                page,
                true,
            );
        }
        // В полном списке MAX вместе с COUNT заставляет SQLite читать номер каждой
        // строки. В каждом диапазоне владельца достаточно одного спуска с конца.
        let stats = if ids.is_empty() && self.policy.entity_ids_sql(k).is_none() {
            self.one(&format!("SELECT SUM((SELECT COUNT(*) FROM {table} r WHERE r.owner_id IS owners.id AND {filter})) n,
                MAX((SELECT r.id FROM {table} r WHERE r.owner_id IS owners.id AND {filter} ORDER BY r.id DESC LIMIT 1)) last
                FROM (SELECT id FROM users UNION ALL SELECT NULL) owners"))?
        } else {
            let from = self.source(k, "r", !ids.is_empty());
            self.one(&format!(
                "SELECT COUNT(*) n,MAX(r.id) last FROM {from} WHERE {filter}"
            ))?
        };
        let total = stats["n"].as_i64().unwrap();
        if page.offset >= total {
            return Ok(page_response(vec![], total, Some(page)));
        }
        self.bind("last", stats["last"].as_i64().unwrap());
        let rows = self.rows(&format!(
            "{} WHERE r.id<=@last AND {filter} ORDER BY r.id DESC LIMIT @limit OFFSET @offset",
            self.entity_select(e)
        ))?;
        Ok(page_response(
            self.policy.present_all(e.kind(), rows)?,
            total,
            Some(page),
        ))
    }
    // Для широкого охвата ведущая часть индекса (owner_id,deleted_at) —
    // все сотрудники, включая отключённых, и отдельный диапазон без ответственного.
    fn source(&self, k: Record, a: &str, by_id: bool) -> String {
        let table = k.table();
        let narrow = if k == Record::Task {
            self.policy.people().is_some() || !self.policy.can(crate::access::catalog::SEE_NOTES)
        } else {
            !self.policy.sees_all_deals() && self.policy.entity_ids_sql(k).is_some()
        };
        if by_id || narrow {
            format!("{table} {a}")
        } else {
            format!(
                "(SELECT id FROM users UNION ALL SELECT NULL) owners CROSS JOIN {table} {a} ON {a}.owner_id IS owners.id"
            )
        }
    }
    fn history(&mut self, before: i64, limit: i64) -> Result<Value> {
        self.bind("before", before);
        self.bind("limit", limit);
        let filter = "a.entity_type=@kind AND a.entity_id=@id";
        let cursor = if before > 0 { "AND a.id<@before" } else { "" };
        let items = self.rows(&format!(
            "SELECT a.*,u.name author FROM entity_activity a LEFT JOIN users u ON u.id=a.user_id
            WHERE {filter} {cursor} ORDER BY a.id DESC LIMIT @limit"
        ))?;
        let total = self.count(&format!("FROM entity_activity a WHERE {filter}"))?;
        Ok(json!({"items":items,"total":total}))
    }
    fn activity_page(&mut self, q: &Query) -> Result<JsonResponse> {
        let history = self.history(q.decimal("before").max(0), q.page(100, 500).limit)?;
        let mut page = self.policy.present_page(Kind::Activity, history)?;
        Ok(page_response(
            std::mem::take(page["items"].as_array_mut().unwrap()),
            page["total"].as_i64().unwrap(),
            None,
        ))
    }
}

fn parse(v: &Value) -> Value {
    serde_json::from_str(v.as_str().unwrap_or_default()).unwrap_or_default()
}
fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
fn remove(row: &mut Value, key: &str) {
    if let Some(obj) = row.as_object_mut() {
        obj.shift_remove(key);
    }
}

fn visible_channels(link: &Value) -> Vec<Value> {
    let now = now_ms();
    parse(&link["channels_json"])
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let channel = crate::me::channel(item, None, 0, now)?;
            let mut value = json!(channel);
            if link["active"] == 0 && value["status"] == "online" {
                value["status"] = "offline".into();
            }
            Some(value)
        })
        .collect()
}
