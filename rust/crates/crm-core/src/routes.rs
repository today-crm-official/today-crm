//! В одном снимке WAL проверяем вход, видимость сделки, право и содержимое ответа.
use crate::{
    access::{
        Policy,
        catalog::*,
        route::{Declaration, Declared, Denial},
    },
    auth::{JsonResponse, Principal, authenticate},
    boot::{self, Read as B},
    deals::{self, Detail, Handler as D},
    entities::{self, Entity, Handler as E},
    me,
    query::{Query, positive},
    response::{error, forbidden, ok},
};
use http::{HeaderMap, Method, Uri, header};
use rusqlite::{Connection, Error, Result};
use serde_json::json;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Execution {
    Reader,
    Export,
    Report,
    Compare,
    Companies,
    Contacts,
    JournalSummary,
    Journal,
    Team,
    Day,
    ReportRows,
    // Маршрут v4 из списка HEAVY. Переписку читает обычный
    // читатель: место в очереди ей нужно, отдельный процесс — нет.
    Api,
    ApiComms,
    // Ждущий запрос переписки держит сервер, а не поток чтения базы.
    CommsWait,
    // Файл через API: снимок решает доступ, файл или поток отдаёт сервер (media.rs).
    Media,
}
enum Handler {
    Search,
    KeySearch(crate::api::Keyed),
    // Тяжёлый маршрут v4 по ключу: api/v4.
    Api(crate::api::Keyed),
    External(Execution),
    Status,
    Invite(String),
    // Форма заявки с сайта: records/form.rs.
    PublicForm(String),
    // «Обновления»: crate::updates и crm-server/src/updates.rs.
    Updates,
    UpdateBadge,
    ReportSettings,
    Me,
    Boot(B),
    Deals(D),
    Entities(E),
}

type Grant<'db> = (Principal, Option<Policy<'db>>);

pub struct Request {
    route: Declared<Handler>,
    path: String,
    query: Query,
    deal: Option<i64>,
    searching: bool,
}

// Ошибку decodeURIComponent разбирает Express. Неверный номер проходит
// слой видимости, как отсутствующий, и только после входа получает 404.
pub(crate) fn id(part: &str) -> Option<i64> {
    if part.is_empty()
        || part.split('%').skip(1).any(|s| {
            !s.get(..2)
                .is_some_and(|x| x.bytes().all(|c| c.is_ascii_hexdigit()))
        })
    {
        return None;
    }
    let decoded = percent_encoding::percent_decode_str(part)
        .decode_utf8()
        .ok()?;
    Some(positive(&decoded).unwrap_or_default())
}

pub fn has_body(headers: &HeaderMap) -> bool {
    headers.contains_key(header::TRANSFER_ENCODING)
        || headers
            .get(header::CONTENT_LENGTH)
            .is_some_and(|v| v != "0")
}

impl Request {
    // Только GET и HEAD. Тело такого запроса ничего не значит, его не разбираем.
    // Bearer проверяет вызывающий: ему нужна база.
    pub fn browser(
        method: &Method,
        uri: &Uri,
        headers: &HeaderMap,
        ip: &str,
    ) -> Option<(Self, crate::auth::Rate)> {
        let rate = crate::auth::browser_rate(headers, uri.path(), ip)?;
        Some((Self::candidate(method, uri)?, rate))
    }

    pub fn candidate(method: &Method, uri: &Uri) -> Option<Self> {
        Self::heavy(method, uri)
            .or_else(|| Self::search(method, uri))
            .or_else(|| Self::parse(method, uri))
    }
    pub fn invitation(&self) -> bool {
        matches!(self.route.handler(), Handler::Invite(_))
    }
    pub fn open_route(&self) -> bool {
        matches!(self.route.auth_route(), crate::auth::Route::Open)
    }

    // В Node префикс тяжёлого маршрута имеет приоритет над q и query.
    // Разбираем параметры только внутри задания после допуска в очередь.
    fn heavy(method: &Method, uri: &Uri) -> Option<Self> {
        if !matches!(*method, Method::GET | Method::HEAD) {
            return None;
        }
        if let Some((right, api)) = crate::api::Keyed::heavy(uri) {
            return Some(Self {
                route: right.with_handler(Handler::Api(api)),
                path: uri.path().into(),
                query: Query::default(),
                deal: None,
                searching: false,
            });
        }
        let path = uri.path().strip_suffix('/').unwrap_or(uri.path());
        let (right, execution) = match path {
            "/api/export/deals.csv" => (Declaration::need(&[DEALS_EXPORT]), Execution::Export),
            "/api/reports" => (
                Declaration::need_any(&[REPORTS_CEO, REPORTS_ROP, REPORTS_CONTROL]),
                Execution::Report,
            ),
            "/api/reports/compare" => (Declaration::need(&[REPORTS_COMPARE]), Execution::Compare),
            "/api/reports/day" => (Declaration::need(&[REPORTS_DAY]), Execution::Day),
            "/api/reports/team" => (
                Declaration::need(&[REPORTS_DAY, REPORTS_COMPARE]),
                Execution::Team,
            ),
            "/api/reports/journal" => (
                Declaration::need(&[REPORTS_JOURNAL, SEE_NOTES]),
                Execution::Journal,
            ),
            "/api/reports/journal/summary" => (
                Declaration::need(&[REPORTS_JOURNAL, SEE_NOTES]),
                Execution::JournalSummary,
            ),
            "/api/export/contacts.csv" => {
                (Declaration::need(&[CONTACTS_EXPORT]), Execution::Contacts)
            }
            "/api/export/companies.csv" => {
                (Declaration::need(&[CONTACTS_EXPORT]), Execution::Companies)
            }
            _ => return None,
        };
        Some(Self {
            route: right.with_handler(Handler::External(execution)),
            path: uri.path().into(),
            query: Query::default(),
            deal: None,
            searching: false,
        })
    }
    fn search(method: &Method, uri: &Uri) -> Option<Self> {
        if !matches!(*method, Method::GET | Method::HEAD) {
            return None;
        }
        let path = uri.path().strip_suffix('/').unwrap_or(uri.path());
        let query = Query::parse(uri.query().unwrap_or_default());
        let mut searching = query.searching();
        let route = match path {
            path if path.starts_with("/api/v4/") => {
                let (right, search) = crate::api::Keyed::search(uri)?;
                searching = true;
                right.with_handler(Handler::KeySearch(search))
            }
            "/api/search" => Declaration::signed_in().with_handler(Handler::Search),
            "/api/deals" | "/api/deals/board" | "/api/contacts" | "/api/companies"
            | "/api/entity-list" | "/api/entity-tags" | "/api/tasks" | "/api/tasks/counts"
            | "/api/files" | "/api/file-targets" | "/api/inbox" | "/api/report-rows"
            | "/api/chats"
                if searching =>
            {
                // Используем то же объявление доступа, что для списка без текста.
                Self::parse(method, &path.parse().ok()?)?.route
            }
            _ => return None,
        };
        Some(Self {
            route,
            query,
            path: uri.path().into(),
            deal: None,
            searching,
        })
    }

    pub fn indexed_list(&self) -> bool {
        if let Handler::KeySearch(search) = self.route.handler() {
            return search.indexed();
        }
        !self.query.single("q").trim_matches(crate::space).is_empty()
            && matches!(
                self.route.handler(),
                Handler::Deals(D::Board | D::List)
                    | Handler::Entities(E::Picker(_) | E::List | E::Tasks | E::Counts | E::Chats)
            )
    }
    /// Разобранный запрос v4 для процесса тяжёлых запросов.
    pub fn api(&self) -> Option<&crate::api::Keyed> {
        match self.route.handler() {
            Handler::Api(api) => Some(api),
            _ => None,
        }
    }
    // Запрос со словами для поиска идёт через очередь поиска. У v4 их выбирает разбор
    // параметров: массив в query поиска не задаёт. Маршрут без поиска q не читает.
    pub fn searching(&self) -> bool {
        self.searching
    }
    pub fn global_search(&self) -> bool {
        matches!(self.route.handler(), Handler::Search)
    }

    pub fn search_owner(
        &self,
        db: &Connection,
        headers: &HeaderMap,
        ip: &str,
        method: &Method,
    ) -> Result<std::result::Result<i64, JsonResponse>> {
        let (actor, policy) = match self.authorized(db, headers, ip, method)? {
            Ok((actor, Some(p))) => (actor, p),
            Ok(_) => return Err(Error::InvalidQuery),
            Err(r) => return Ok(Err(r)),
        };
        let asked = self.query.text("q", 120);
        if self.global_search()
            && crate::access::present::search_nothing(&asked, &policy.search_terms(&asked))
        {
            return Ok(Err(crate::sql::search::run(db, &policy, &self.query)?));
        }
        // У общего ключа нет сотрудника. Своя доля нужна и ему, номер берём ниже нуля,
        // чтобы не занять долю сотрудника с тем же номером.
        Ok(Ok(match actor {
            Principal::Integration { key_id } => -key_id,
            _ => policy.me(),
        }))
    }

    pub(crate) fn parse(method: &Method, uri: &Uri) -> Option<Self> {
        use Handler::*;
        if !matches!(*method, Method::GET | Method::HEAD) {
            return None;
        }
        let path = uri.path().strip_prefix("/api/")?;
        let path = path.strip_suffix('/').unwrap_or(path);
        let parts = path.split('/').collect::<Vec<_>>();

        let signed = |handler| Declaration::signed_in().with_handler(handler);
        let entity = |s: &str| match s {
            "contacts" => Some(Entity::Contact),
            "companies" => Some(Entity::Company),
            _ => None,
        };
        let mut deal = None;
        let mut detail = |part: &str, page, right: Declaration| {
            let n = id(part)?;
            deal = Some(n);
            Some(right.with_handler(Deals(D::Detail(n, page))))
        };
        let route = match parts.as_slice() {
            ["comms", "wait"] => signed(External(Execution::CommsWait)),
            ["attachments", n, "view" | "preview" | "download"]
            | ["communications", n, "recording"] => {
                id(n)?;
                signed(External(Execution::Media))
            }
            ["communications", n, "files", k] | ["communications", n, "files", k, "preview"] => {
                id(n)?;
                crate::media::decoded(k)?;
                signed(External(Execution::Media))
            }
            ["me", "custom-skin", "files", name] => {
                crate::media::decoded(name)?;
                signed(External(Execution::Media))
            }
            ["public", "comms-files", n] => {
                crate::media::decoded(n)?;
                Declaration::open("файл сообщения для мостика по подписанной ссылке")
                    .with_handler(External(Execution::Media))
            }
            ["report-rows"] => Declaration::need_any(&[REPORTS_CEO, REPORTS_ROP, REPORTS_CONTROL])
                .with_handler(External(Execution::ReportRows)),
            ["invite", token] if !token.is_empty() => {
                Declaration::open("приглашение гостя").with_handler(Invite((*token).into()))
            }
            ["public", "forms", token] if !token.is_empty() => {
                Declaration::open("форма заявки").with_handler(PublicForm((*token).into()))
            }
            ["status"] => Declaration::open("вход").with_handler(Status),
            ["updates"] => Declaration::need(&[crate::access::catalog::SETTINGS_MAINTENANCE])
                .with_handler(Updates),
            ["updates", "badge"] => signed(UpdateBadge),
            ["reports", "settings"] => signed(ReportSettings),
            ["me"] => signed(Me),
            ["me", "share-reminder"] => signed(Boot(B::Share)),
            ["me", "donate-reminder"] => signed(Boot(B::Donate)),
            ["me", "entity-columns"] => signed(Boot(B::EntityColumns)),
            ["me", "deal-columns"] => signed(Boot(B::DealColumns)),
            ["me", "deal-filters"] => signed(Boot(B::Filters)),
            ["me", "custom-skin"] => signed(Boot(B::Skin)),
            ["loss-reasons"] => signed(Boot(B::LossReasons)),
            ["colors", "used"] => signed(Boot(B::UsedColors)),
            ["tag-colors"] => signed(Boot(B::TagColors)),
            ["deal-fields-shown"] => signed(Boot(B::FieldsShown)),
            ["deal-field-order"] => signed(Boot(B::FieldOrder)),
            ["custom-fields"] => signed(Boot(B::Fields)),
            ["settings"] => signed(Boot(B::Settings)),
            ["pipelines"] => signed(Boot(B::Pipelines)),
            ["pipeline-groups"] => signed(Boot(B::PipelineGroups)),
            ["pipeline-favorites"] => signed(Boot(B::Favorites)),
            ["pipelines", n, "card-layout"] => signed(Boot(B::Layout(id(n)?))),
            ["stages"] => signed(Boot(B::Stages)),
            ["users"] => signed(Boot(B::Users)),
            ["user-groups"] => signed(Boot(B::UserGroups)),
            ["roles"] => Declaration::need_any(&[SETTINGS_ROLES, SETTINGS_USERS])
                .with_handler(Boot(B::Roles)),
            ["deals"] => signed(Deals(D::List)),
            ["deals", "board"] => signed(Deals(D::Board)),
            ["deals", "facets"] => signed(Deals(D::Facets)),
            ["deals", "next-number"] => signed(Deals(D::NextNumber)),
            ["deals", n, "communications"] => {
                detail(n, Detail::Communications, Declaration::signed_in())?
            }
            ["deals", n, "conversations"] => {
                detail(n, Detail::Conversations, Declaration::signed_in())?
            }
            ["deals", n, "mailing-contact"] => detail(
                n,
                Detail::MailingContact,
                Declaration::need(&[DEALS_EDIT, SEE_NOTES]),
            )?,
            ["deals", n, "activity"] => detail(n, Detail::Activity, Declaration::signed_in())?,
            ["deals", n, "related"] => detail(n, Detail::Related, Declaration::signed_in())?,
            // Express узнаёт статические пути и в другом регистре.
            ["deals", n]
                if !["board", "facets", "next-number"]
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case(n)) =>
            {
                detail(n, Detail::Card, Declaration::signed_in())?
            }
            ["deal-tags"] => signed(Entities(E::DealTags)),
            ["entity-tags"] => signed(Entities(E::EntityTags)),
            ["entity-list"] => signed(Entities(E::List)),
            ["trash", "entities"] => signed(Entities(E::EntityTrash)),
            ["trash", "tasks"] => signed(Entities(E::TaskTrash)),
            ["tasks"] => signed(Entities(E::Tasks)),
            ["tasks", "counts"] => signed(Entities(E::Counts)),
            ["tasks", "facets"] => signed(Entities(E::Facets)),
            ["tasks", "result-hints"] => signed(Entities(E::Hints)),
            ["tasks", n, "checklist"] => signed(Entities(E::Checklist(id(n)?))),
            ["inbox"] => Declaration::need(&[SECTION_INBOX]).with_handler(Entities(E::Inbox)),
            ["inbox", n, "communications"] => {
                Declaration::need(&[SECTION_INBOX]).with_handler(Entities(E::LeadMessages(id(n)?)))
            }
            ["chats", n, "communications"] => {
                Declaration::need(&[SECTION_INBOX]).with_handler(Entities(E::ChatMessages(id(n)?)))
            }
            ["chats"] => signed(Entities(E::Chats)),
            ["notifications"] => signed(Entities(E::Notifications)),
            ["trash", "expiring"] => {
                Declaration::need(&[SETTINGS_MAINTENANCE]).with_handler(Entities(E::TrashExpiring))
            }
            ["maintenance"] => {
                Declaration::need(&[SETTINGS_MAINTENANCE]).with_handler(Entities(E::Maintenance))
            }
            ["trash", "deals"] => signed(Entities(E::TrashDeals)),
            ["rights"] => signed(Entities(E::Rights)),
            ["invites"] => Declaration::need(&[SETTINGS_USERS]).with_handler(Entities(E::Invites)),
            ["access-history"] => Declaration::need_any(&[SETTINGS_ROLES, SETTINGS_USERS])
                .with_handler(Entities(E::AccessHistory)),
            ["me", "reports"] => signed(Entities(E::MyReports)),
            ["me", "report-prefs"] => signed(Entities(E::ReportPrefs)),
            ["pipelines", n, "copy-preview"] => {
                Declaration::need(&[SETTINGS_PIPELINES, DEALS_CREATE])
                    .with_handler(Entities(E::CopyPreview(id(n)?)))
            }
            ["pipelines", n, "forms"] => signed(Entities(E::Forms(id(n)?))),
            ["pipelines", n, "automations"] => signed(Entities(E::Automations(id(n)?))),
            ["pipelines", n, "triggers"] => signed(Entities(E::Triggers(id(n)?))),
            ["integrations", "keys"] => {
                Declaration::need(&[SETTINGS_INTEGRATIONS]).with_handler(Entities(E::Keys))
            }
            ["integrations", "webhooks"] => {
                Declaration::need(&[SETTINGS_INTEGRATIONS]).with_handler(Entities(E::Hooks))
            }
            ["integrations", "links"] => {
                Declaration::need(&[SETTINGS_INTEGRATIONS]).with_handler(Entities(E::Links))
            }
            ["integrations", "webhooks", n, "deliveries"] => {
                Declaration::need(&[SETTINGS_INTEGRATIONS])
                    .with_handler(Entities(E::Deliveries(id(n)?)))
            }
            ["settings", "message-templates"] => {
                Declaration::need(&[SETTINGS_INTEGRATIONS]).with_handler(Entities(E::Templates))
            }
            ["settings", "auto-replies"] => {
                Declaration::need(&[SETTINGS_INTEGRATIONS]).with_handler(Entities(E::Replies))
            }
            ["me", "keys"] => {
                Declaration::need_any(&[API_MCP, API_PERSONAL]).with_handler(Entities(E::MyKeys))
            }
            ["message-templates"] => Declaration::need(&[DEALS_EDIT, SEE_NOTES])
                .with_handler(Entities(E::BrowserTemplates)),
            ["mailings"] => Declaration::need(&[SETTINGS_INTEGRATIONS, DEALS_EDIT, SEE_NOTES])
                .with_handler(Entities(E::Mailings)),
            ["mailings", "accounts"] => {
                Declaration::need(&[SETTINGS_INTEGRATIONS, DEALS_EDIT, SEE_NOTES])
                    .with_handler(Entities(E::Accounts))
            }
            ["mailings", n, "recipients"] => {
                Declaration::need(&[SETTINGS_INTEGRATIONS, DEALS_EDIT, SEE_NOTES])
                    .with_handler(Entities(E::Recipients(id(n)?)))
            }
            ["import", "help"] => {
                Declaration::need(&[DEALS_IMPORT]).with_handler(Entities(E::ImportHelp))
            }
            ["import", "plans", n] => {
                Declaration::need(&[DEALS_IMPORT]).with_handler(Entities(E::ImportPlan(id(n)?)))
            }
            ["migration"] => {
                Declaration::need(&[SETTINGS_MAINTENANCE]).with_handler(Entities(E::Migration))
            }
            ["migration", "pipelines", n, "count"] => Declaration::need(&[SETTINGS_MAINTENANCE])
                .with_handler(Entities(E::MigrationCount(id(n)?))),
            ["migration", "report"] => Declaration::need(&[SETTINGS_MAINTENANCE])
                .with_handler(Entities(E::MigrationReport)),
            ["migration", "plan"] => {
                Declaration::need(&[SETTINGS_MAINTENANCE]).with_handler(Entities(E::MigrationPlan))
            }
            ["files"] => {
                Declaration::need(&[SECTION_FILES, SEE_FILES]).with_handler(Entities(E::Files))
            }
            ["file-targets"] => Declaration::need(&[SECTION_FILES, SEE_FILES])
                .with_handler(Entities(E::FileTargets)),
            ["duplicates"] => signed(Entities(E::Duplicates)),
            ["duplicates", "similar"] => signed(Entities(E::Similar)),
            ["merges"] => signed(Entities(E::Merges)),
            [s] => signed(Entities(E::Picker(entity(s)?))),
            [s, n] => signed(Entities(E::Card(entity(s)?, id(n)?))),
            [s, n, "activity"] => signed(Entities(E::Activity(entity(s)?, id(n)?))),
            _ => return None,
        };
        Some(Self {
            route,
            query: Query::parse(uri.query().unwrap_or_default()),
            deal,
            searching: false,
            path: uri.path().into(),
        })
    }

    pub fn query(&self) -> &Query {
        &self.query
    }

    pub fn execution(&self) -> Execution {
        match self.route.handler() {
            Handler::External(execution) => *execution,
            Handler::Api(api) if api.light() => Execution::ApiComms,
            Handler::Api(_) => Execution::Api,
            _ => Execution::Reader,
        }
    }

    pub fn authorize_external<'db>(
        &self,
        db: &'db Connection,
        headers: &HeaderMap,
        ip: &str,
        method: &Method,
    ) -> Result<std::result::Result<(Execution, Policy<'db>), JsonResponse>> {
        let grant = match self.authorized(db, headers, ip, method)? {
            Ok(grant) => grant,
            Err(e) => return Ok(Err(e)),
        };
        match (self.route.handler(), grant.1) {
            (Handler::External(execution), Some(policy)) => Ok(Ok((*execution, policy))),
            _ => Err(Error::InvalidQuery),
        }
    }

    // Файл через API: вход, объявление и решение по самой записи одним снимком.
    // У открытой ссылки на файл политики нет, решает подпись.
    pub fn media(
        &self,
        db: &Connection,
        headers: &HeaderMap,
        ip: &str,
        method: &Method,
        now: i64,
    ) -> Result<crate::media::Plan> {
        if self.execution() != Execution::Media {
            return Err(Error::InvalidQuery);
        }
        match self.authorized(db, headers, ip, method)? {
            Ok((_, policy)) => {
                crate::media::plan(db, policy.as_ref(), &self.path, &self.query, now)
            }
            Err(e) => Ok(crate::media::Plan::Reply(e)),
        }
    }

    // Снимок выдачи открываем в задании. Отзыв ключа, смену роли
    // или окончание сессии за время очереди нужно увидеть до выборки.
    pub fn run_search_job(
        self,
        db: &Connection,
        access: &crate::auth::JobAccess,
        method: &Method,
    ) -> Result<JsonResponse> {
        let actor = match access.check(db, self.route.auth_route())? {
            Ok(actor) => actor,
            Err(r) => return Ok(r),
        };
        let p = Policy::load(db, &actor)?.ok_or(Error::InvalidQuery)?;
        match self.route.authorize(method, Some(&p), None)? {
            Ok(Handler::KeySearch(search)) => search.run(db, &p),
            Ok(Handler::Search) => crate::sql::search::run(db, &p, &self.query),
            Ok(Handler::Entities(h)) => entities::read(db, &p, h, &self.query),
            Ok(Handler::Deals(h)) => deals::read(db, &p, h, self.query),
            _ => Ok(forbidden()),
        }
    }

    pub fn authorize_job<'db>(
        &self,
        db: &'db Connection,
        access: &crate::auth::JobAccess,
        method: &Method,
    ) -> Result<std::result::Result<(Execution, Policy<'db>), JsonResponse>> {
        let actor = match access.check(db, self.route.auth_route())? {
            Ok(a) => a,
            Err(r) => return Ok(Err(r)),
        };
        let p = Policy::load(db, &actor)?.ok_or(Error::InvalidQuery)?;
        match self.route.authorize(method, Some(&p), None)? {
            Ok(Handler::External(e)) => Ok(Ok((*e, p))),
            Ok(Handler::Api(_)) => Ok(Ok((self.execution(), p))),
            _ => Ok(Err(forbidden())),
        }
    }
    fn authorized<'db>(
        &self,
        db: &'db Connection,
        headers: &HeaderMap,
        ip: &str,
        method: &Method,
    ) -> Result<std::result::Result<Grant<'db>, JsonResponse>> {
        let actor =
            match authenticate(db, headers, &self.path, ip, self.route.auth_route())?.outcome {
                Ok(actor) => actor,
                Err(response) => return Ok(Err(response)),
            };
        let policy = Policy::load(db, &actor)?;
        match self.route.authorize(method, policy.as_ref(), self.deal)? {
            Ok(_) => (),
            Err(Denial::NotVisible) => return Ok(Err(error(404, "Сделка не найдена"))),
            Err(_) => return Ok(Err(forbidden())),
        };
        Ok(Ok((actor, policy)))
    }

    pub fn run(
        self,
        db: &Connection,
        headers: &HeaderMap,
        ip: &str,
        method: &Method,
    ) -> Result<JsonResponse> {
        self.run_with_attempts(db, headers, ip, method, None)
    }
    pub fn run_with_attempts(
        self,
        db: &Connection,
        headers: &HeaderMap,
        ip: &str,
        method: &Method,
        attempts: Option<&crate::auth::Attempts>,
    ) -> Result<JsonResponse> {
        let (actor, policy) = match self.authorized(db, headers, ip, method)? {
            Ok(grant) => grant,
            Err(e) => return Ok(e),
        };
        let p = || policy.as_ref().ok_or(Error::InvalidQuery);
        match self.route.handler() {
            Handler::External(_) => Err(Error::InvalidQuery),
            Handler::KeySearch(search) | Handler::Api(search) => search.run(db, p()?),
            Handler::Search => crate::sql::search::run(db, p()?, &self.query),
            Handler::Invite(token) => crate::auth::manage::Request {
                db,
                headers,
                ip,
                body: &serde_json::Value::Null,
                attempts: attempts.ok_or(Error::InvalidQuery)?,
                password: Some(&Default::default()),
            }
            .visit(token, false)
            .map_err(|e| match e {
                crate::auth::manage::password::Stop::Sql(e) => e,
                crate::auth::manage::password::Stop::Need(_) => Error::InvalidQuery,
            }),
            Handler::PublicForm(token) => crate::records::form::read(db, token),
            Handler::Updates => {
                let mut r = ok(json!({}));
                r.later = Some(Box::new(crate::auth::Later::Updates(false)));
                Ok(r)
            }
            Handler::UpdateBadge => Ok(ok(crate::updates::badge(db, p()?)?)),
            Handler::ReportSettings => crate::shared::report_settings(
                db,
                p()?,
                crate::query::positive(self.query.single("pipeline_id")).unwrap_or_default(),
            ),
            Handler::Status => {
                let setup: bool =
                    db.query_row("SELECT NOT EXISTS(SELECT 1 FROM users)", [], |r| r.get(0))?;
                Ok(ok(json!({"setup":setup})))
            }
            Handler::Me => match actor {
                Principal::Employee { user, via, .. } => me::profile(db, user, via.is_none()),
                _ => Err(Error::InvalidQuery),
            },
            Handler::Boot(h) => boot::read(db, p()?, h, &self.query),
            Handler::Entities(h) => entities::read(db, p()?, h, &self.query),
            Handler::Deals(h) => deals::read(db, p()?, h, self.query),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_deal_pages_share_the_visibility_gate() {
        for page in [
            "activity",
            "related",
            "communications",
            "conversations",
            "mailing-contact",
        ] {
            let uri = format!("/api/deals/%37/{page}?q=&query=").parse().unwrap();
            let browser = |h: &HeaderMap| {
                Request::browser(&Method::GET, &uri, h, "127.0.0.1").map(|(r, _)| r.deal)
            };
            let mut headers = HeaderMap::new();
            headers.insert(header::IF_NONE_MATCH, "*".parse().unwrap());
            assert_eq!(browser(&headers), Some(Some(7)));
            headers.insert(header::AUTHORIZATION, "Bearer invalid".parse().unwrap());
            assert_eq!(browser(&headers), None);
            headers.insert(header::AUTHORIZATION, "Basic abc".parse().unwrap());
            assert_eq!(browser(&headers), Some(Some(7)));
            headers.append(header::AUTHORIZATION, "Basic def".parse().unwrap());
            assert_eq!(browser(&headers), None);
            headers.clear();
            headers.insert(header::CONTENT_LENGTH, "2".parse().unwrap());
            assert_eq!(browser(&headers), Some(Some(7)));
            assert!(Request::parse(&Method::PUT, &uri).is_none());
        }
    }

    #[test]
    fn heavy_routes_and_snapshot_share_the_browser_gate() {
        for (path, target) in [
            ("/api/reports/?q=abc&query=1", Execution::Report),
            ("/api/export/deals.csv?%71=x", Execution::Export),
            ("/api/report-rows/?token=x&q=", Execution::ReportRows),
            ("/api/me", Execution::Reader),
        ] {
            let uri = path.parse().unwrap();
            let pick = |method, h: &HeaderMap| {
                Request::browser(&method, &uri, h, "127.0.0.1").map(|(r, _)| r.execution())
            };
            let mut h = HeaderMap::new();
            assert_eq!(pick(Method::GET, &h), Some(target));
            assert_eq!(pick(Method::HEAD, &h), Some(target));
            assert_eq!(pick(Method::POST, &h), None);
            h.insert(header::AUTHORIZATION, "Bearer invalid".parse().unwrap());
            assert_eq!(pick(Method::GET, &h), None);
            h.clear();
            h.insert(header::TRANSFER_ENCODING, "chunked".parse().unwrap());
            assert_eq!(pick(Method::GET, &h), Some(target));
        }
    }

    #[test]
    fn words_go_to_the_search_queue_only_where_there_is_a_search() {
        for (path, searching) in [
            ("/api/report-rows?q=x", true),
            ("/api/report-rows?query=&query=", true),
            ("/api/tasks?query=1", true),
            ("/api/deals?%71=1", true),
            ("/api/deals/board?query=1", true),
            ("/api/search?q=x", true),
            ("/api/deals?query=", false),
            ("/api/users?%71=x", false),
            ("/api/deal-tags?q=x", false),
            ("/api/me?q=&q=", false),
            ("/api/reports?q=x", false),
        ] {
            let r = Request::candidate(&Method::GET, &path.parse().unwrap());
            assert_eq!(r.map(|r| r.searching()), Some(searching), "{path}");
        }
    }

    #[test]
    fn only_browser_reads() {
        let parse = |path: &str| Request::parse(&Method::GET, &path.parse().unwrap());
        for path in [
            "/api/deals/%ZZ",
            "/api/deals/Board",
            "/api/users//",
            "/api/tasks/7",
            "/api/contacts/1/notes",
            "/api/contacts/%ff",
            "/api/unknown",
        ] {
            assert!(parse(path).is_none(), "{path}");
        }
        for path in [
            "/api/tasks/",
            "/api/tasks/1/checklist",
            "/api/contacts/1",
            "/api/companies/1/activity",
            "/api/entity-list?kind=all&q=",
            "/api/tasks?state=done",
            "/api/tasks?state=overdue&owners=3&limit=1",
            "/api/deals?query=",
            "/api/users?%71=",
        ] {
            let uri = path.parse().unwrap();
            assert!(parse(path).is_some(), "{path}");
            assert!(Request::parse(&Method::HEAD, &uri).is_some());
            assert!(Request::parse(&Method::POST, &uri).is_none());
        }
        assert_eq!(parse("/api/deals/%31/").unwrap().deal, Some(1));
        assert_eq!(parse("/api/deals/bad").unwrap().deal, Some(0));
    }
}
