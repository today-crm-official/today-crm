//! Единый вход для записей браузера и личных ключей. Общие настройки требуют явного права.
use crate::auth::manage::password::{Plan, Step as Outcome, Stop};
use crate::migration::desk::{self, Step as Move, Verdict};
use crate::{
    access::{
        Policy,
        route::{Declaration, Declared, Denial},
    },
    auth::{self, JsonResponse},
    db::Actor,
    import::{
        desk::Desk,
        routes::{self as plans, Step},
    },
    records::{Operation, copy},
    response::{error, forbidden, ok},
    shared::Edit,
};
use http::{HeaderMap, Method, Uri};
use rusqlite::{Connection, Result, params};
use serde_json::{Value, json};
use std::sync::Arc;

mod lists;
mod views;

#[derive(Clone, Copy)]
enum UpdateStep {
    Check,
    Seen,
    Install,
}

enum Change {
    Identity(auth::manage::Action),
    Shared(Edit),
    Record(Operation),
    Upkeep(crate::maintenance::Upkeep),
    Filter(Option<i64>),
    Report(Option<i64>),
    ReportPrefs,
    Columns(bool),
    Favorite(Option<i64>),
    Language,
    Theme,
    Skin,
    Ping,
    Donate,
    Share,
    Presence,
    // Заявка с формы сайта: records/form.rs.
    PublicForm(String),
    // «Обновления»: проверить ленту, отметить просмотренным, заявка на установку.
    Updates(UpdateStep),
    // Планы загрузки таблиц: import/routes.rs.
    Import(Step),
    // Копия воронки и «Копировать в»: records/copy.rs.
    Copy(copy::Copy),
    // Переезд из другой CRM: migration/desk.rs.
    Migrate(Move),
}

/// Общее состояние сервера: неудачные входы и места на расчёт загрузок.
#[derive(Clone, Copy)]
pub struct Services<'a> {
    pub attempts: &'a auth::Attempts,
    pub desk: &'a Arc<Desk>,
}

pub struct Who {
    path: String,
    open: bool,
    scope: Option<String>,
}

impl Who {
    pub fn identify(
        &self,
        db: &Connection,
        headers: &HeaderMap,
        ip: &str,
    ) -> Result<std::result::Result<Option<i64>, JsonResponse>> {
        let route = match (&self.scope, self.open) {
            (_, true) => auth::Route::Open,
            (Some(scope), _) => auth::Route::ApiKey(scope),
            (None, false) => auth::Route::SignedIn,
        };
        Ok(auth::authenticate(db, headers, &self.path, ip, route)?
            .outcome
            .map(|p| match p {
                auth::Principal::Employee { user, .. } => Some(user.id),
                _ => None,
            }))
    }
}

pub struct Write {
    route: Declared<Change>,
    pub(crate) password: auth::manage::password::Prepared,
    method: Method,
    path: String,
}

impl Write {
    pub fn parse(method: &Method, uri: &Uri) -> Option<Self> {
        use Change::*;
        let path = uri.path().strip_prefix("/api/")?;
        let path = path.strip_suffix('/').unwrap_or(path);
        let personal = |change| Declaration::personal().with_handler(change);
        let signed = |change| Declaration::signed_in().with_handler(change);
        let route = if let Some((declaration, action)) =
            auth::manage::Action::parse(method.as_str(), path, uri.query().unwrap_or_default())
        {
            declaration.with_handler(Identity(action))
        } else if let Some((declaration, operation)) =
            Operation::parse(method, path, uri.query().unwrap_or_default())
        {
            declaration.with_handler(Record(operation))
        } else if let Some((right, edit)) =
            Edit::parse(method, path, uri.query().unwrap_or_default())
        {
            Declaration::need(&[right]).with_handler(Shared(edit))
        } else if let Some((declaration, kind)) = copy::Copy::parse(method.as_str(), path) {
            declaration.with_handler(Copy(kind))
        } else if let Some(step) = Move::parse(method.as_str(), path) {
            Declaration::need(&[crate::access::catalog::SETTINGS_MAINTENANCE])
                .with_handler(Migrate(step))
        } else if let Some(step) = Step::parse(method.as_str(), path) {
            Declaration::need(&[crate::access::catalog::DEALS_IMPORT]).with_handler(Import(step))
        } else {
            match (method.as_str(), path) {
                ("PUT", "me/lang") => personal(Language),
                ("PUT", "me/theme") => personal(Theme),
                ("PUT", "me/skin") => personal(Skin),
                ("PUT", "me/ping-days") => personal(Ping),
                ("POST", "me/presence") => personal(Presence),
                ("POST", _) if form_token(path).is_some() => Declaration::open("форма заявки")
                    .with_handler(PublicForm(form_token(path)?.into())),
                ("POST", "me/donate-reminder/seen") => signed(Donate),
                ("POST", "me/share-reminder/seen") => signed(Share),
                ("PUT", "me/deal-columns") => personal(Columns(true)),
                ("PUT", "me/entity-columns") => personal(Columns(false)),
                ("PUT", "pipeline-favorites") => personal(Favorite(None)),
                ("POST", "me/deal-filters") => personal(Filter(None)),
                ("POST", "me/reports") => personal(Report(None)),
                ("PUT", "me/report-prefs") => personal(ReportPrefs),
                ("POST", "updates/check" | "updates/seen" | "updates/install") => {
                    let step = match path {
                        "updates/check" => UpdateStep::Check,
                        "updates/seen" => UpdateStep::Seen,
                        _ => UpdateStep::Install,
                    };
                    Declaration::need(&[crate::access::catalog::SETTINGS_MAINTENANCE])
                        .with_handler(Updates(step))
                }
                ("POST", "trash/purge") => {
                    Declaration::need(&[crate::access::catalog::SETTINGS_MAINTENANCE])
                        .with_handler(Upkeep(crate::maintenance::Upkeep::Purge))
                }
                ("POST", "maintenance/run") => {
                    Declaration::need(&[crate::access::catalog::SETTINGS_MAINTENANCE])
                        .with_handler(Upkeep(crate::maintenance::Upkeep::Run))
                }
                ("PUT", "maintenance/compress") => {
                    Declaration::need(&[crate::access::catalog::SETTINGS_MAINTENANCE])
                        .with_handler(Upkeep(crate::maintenance::Upkeep::Compress))
                }
                ("POST", "maintenance/compress/run") => {
                    Declaration::need(&[crate::access::catalog::SETTINGS_MAINTENANCE])
                        .with_handler(Upkeep(crate::maintenance::Upkeep::CompressRun))
                }
                ("PUT" | "PATCH" | "DELETE", _) => {
                    let (base, part) = path.rsplit_once('/')?;
                    let id = Some(crate::routes::id(part)?);
                    match (method.as_str(), base) {
                        ("PUT" | "DELETE", "pipeline-favorites") => personal(Favorite(id)),
                        ("PATCH" | "DELETE", "me/deal-filters") => personal(Filter(id)),
                        ("PATCH" | "DELETE", "me/reports") => personal(Report(id)),
                        _ => return None,
                    }
                }
                _ => return None,
            }
        };
        Some(Self {
            route,
            password: Default::default(),
            method: method.clone(),
            path: uri.path().into(),
        })
    }

    pub fn path(&self) -> &str {
        &self.path
    }
    pub fn open_route(&self) -> bool {
        matches!(self.route.auth_route(), auth::Route::Open)
    }
    // До разбора можно исключить отказ по сессии. Для разрешённой
    // записи повторно проверим тот же вход уже внутри IMMEDIATE.
    pub fn identify(
        &self,
        db: &Connection,
        headers: &HeaderMap,
        ip: &str,
    ) -> Result<std::result::Result<Option<i64>, JsonResponse>> {
        self.who().identify(db, headers, ip)
    }
    // Та же проверка без самой операции: её можно отдать читателю,
    // пока операция ждёт тела.
    pub fn who(&self) -> Who {
        let (open, scope) = match self.route.auth_route() {
            auth::Route::Open => (true, None),
            auth::Route::ApiKey(scope) => (false, Some(scope.to_owned())),
            auth::Route::SignedIn => (false, None),
        };
        Who {
            path: self.path.clone(),
            open,
            scope,
        }
    }

    // Эти операции не читают вложенные значения. Остальные получают
    // исходное дерево, пока их работа с полями не проверена отдельно.
    pub fn scalar_fields(&self) -> Option<&'static [&'static str]> {
        use Change::*;
        use auth::manage::Action;
        Some(match self.route.handler() {
            Identity(Action::Login) => &["email", "password"],
            Identity(Action::Setup | Action::Accept(_)) => &["name", "email", "password"],
            Identity(Action::Password) => &["current", "next"],
            Language => &["lang"],
            Theme => &["theme"],
            Skin => &["skin"],
            Ping => &["days"],
            Identity(Action::Logout) | Donate | Share | Presence => &[],
            _ => return None,
        })
    }

    pub fn needs_password(&self) -> bool {
        matches!(self.route.handler(), Change::Identity(action) if action.needs_password())
    }

    // В снимке только выбираем работу. Проверки доступа в run остаются обязательными.
    pub fn password_job(
        mut self,
        db: &Connection,
        headers: &HeaderMap,
        ip: &str,
        body: Value,
        attempts: Arc<auth::Attempts>,
    ) -> Result<impl FnOnce() -> Result<(Self, Value)> + Send + 'static + use<>> {
        if !self.needs_password() {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let mut plan = Plan::Skip;
        if let Ok(principal) =
            auth::authenticate(db, headers, &self.path, ip, self.route.auth_route())?.outcome
        {
            let policy = Policy::load(db, &principal)?;
            if let Ok(Change::Identity(action)) =
                self.route.authorize(&self.method, policy.as_ref(), None)?
            {
                let r = auth::manage::Request {
                    db,
                    headers,
                    ip,
                    body: &body,
                    attempts: &attempts,
                    password: None,
                };
                match action.run(r, &principal, policy.as_ref()) {
                    Ok(_) => (),
                    Err(Stop::Need(work)) => plan = work,
                    Err(Stop::Sql(e)) => return Err(e),
                }
            }
        }
        let ip = ip.to_owned();
        Ok(move || {
            self.password = plan.compute(&body, attempts, ip)?;
            Ok((self, body))
        })
    }

    pub fn heavy(&self) -> bool {
        matches!(self.route.handler(), Change::Shared(Edit::Reports))
    }

    /// Отбор по тексту в массовом действии: перед ним нужен свежий индекс поиска.
    pub fn filters(&self) -> bool {
        matches!(
            self.route.handler(),
            Change::Copy(_) | Change::Record(Operation::BulkDeals)
        )
    }
    pub fn searches(body: &Value) -> bool {
        body["query"]
            .as_str()
            .is_some_and(|raw| !crate::query::Query::bulk(raw).single("q").trim().is_empty())
    }

    fn import(&self) -> Option<Step> {
        match self.route.handler() {
            Change::Import(step) => Some(*step),
            _ => None,
        }
    }
    pub fn imports(&self) -> bool {
        self.import().is_some()
    }
    // Опрос задачи, которая уже считается: ему не нужны ни ворота, ни писатель.
    pub fn watching(&self, desk: &Desk) -> bool {
        self.import()
            .and_then(Step::watches)
            .is_some_and(|(plan, apply)| desk.running(plan, apply))
    }
    // None — задача успела закончиться, запрос идёт обычным путём.
    pub fn follow(
        &self,
        db: &Connection,
        headers: &HeaderMap,
        ip: &str,
        desk: &Desk,
    ) -> Result<Option<JsonResponse>> {
        let Some(step) = self.import() else {
            return Ok(None);
        };
        let auth = auth::authenticate(db, headers, &self.path, ip, self.route.auth_route())?;
        let principal = match auth.outcome {
            Ok(p) => p,
            Err(r) => return Ok(Some(r)),
        };
        let policy = Policy::load(db, &principal)?;
        match self.route.authorize(&self.method, policy.as_ref(), None)? {
            Ok(_) => {}
            Err(Denial::BrowserOnly) => return Ok(Some(error(403, auth::manage::BROWSER))),
            Err(_) => return Ok(Some(forbidden())),
        }
        let policy = policy.ok_or(rusqlite::Error::InvalidQuery)?;
        plans::follow(db, &policy, step, desk)
    }
    // Копирование проверяется по снимку и пишется своим процессом: ворота ему не нужны.
    pub fn copies(&self) -> bool {
        matches!(self.route.handler(), Change::Copy(_))
    }

    // Вход и право по снимку. work — проверка, которой нужна политика.
    fn admitted<T>(
        &self,
        db: &Connection,
        headers: &HeaderMap,
        ip: &str,
        work: impl FnOnce(&Change, &Policy<'_>) -> Result<std::result::Result<T, JsonResponse>>,
    ) -> Result<std::result::Result<T, JsonResponse>> {
        let auth = auth::authenticate(db, headers, &self.path, ip, self.route.auth_route())?;
        let principal = match auth.outcome {
            Ok(p) => p,
            Err(r) => return Ok(Err(r)),
        };
        let policy = Policy::load(db, &principal)?;
        match self.route.authorize(&self.method, policy.as_ref(), None)? {
            Ok(change) => work(
                change,
                policy.as_ref().ok_or(rusqlite::Error::InvalidQuery)?,
            ),
            Err(Denial::BrowserOnly) => Ok(Err(error(403, auth::manage::BROWSER))),
            Err(_) => Ok(Err(forbidden())),
        }
    }

    pub fn migrates(&self) -> Option<Move> {
        match self.route.handler() {
            Change::Migrate(step) => Some(*step),
            _ => None,
        }
    }
    // Переезд: вход, право и владелец из браузера, затем решение в той же транзакции.
    pub fn migrate<T>(
        &self,
        db: &Connection,
        headers: &HeaderMap,
        ip: &str,
        work: impl FnOnce(&Policy<'_>) -> Verdict<T>,
    ) -> Verdict<T> {
        self.admitted(db, headers, ip, |_, p| {
            if p.may_migrate() {
                work(p)
            } else {
                Ok(Err(error(403, desk::DENIED)))
            }
        })
    }

    // Кто копирует: по сотруднику ищется повтор запроса.
    pub fn copier(
        &self,
        db: &Connection,
        headers: &HeaderMap,
        ip: &str,
    ) -> Result<std::result::Result<i64, JsonResponse>> {
        self.admitted(db, headers, ip, |_, p| Ok(Ok(p.me())))
    }

    pub fn copy_plan(
        &self,
        db: &Connection,
        headers: &HeaderMap,
        ip: &str,
        body: &Value,
    ) -> Result<std::result::Result<crate::copy::Plan, JsonResponse>> {
        self.admitted(db, headers, ip, |change, p| match change {
            Change::Copy(copy) => copy.plan(db, p, headers, body),
            _ => Err(rusqlite::Error::InvalidQuery),
        })
    }

    // Заявка с формы сайта на время загрузки уходит в файл (records/form.rs).
    pub fn form(&self) -> Option<&str> {
        match self.route.handler() {
            Change::PublicForm(token) => Some(token),
            _ => None,
        }
    }

    // Выход не ждёт долгую запись: сервер закрывает сеанс сам, строку удаляет потом.
    pub fn signs_out(&self) -> bool {
        matches!(
            self.route.handler(),
            Change::Identity(auth::manage::Action::Logout)
        )
    }

    pub fn upkeep(&self) -> bool {
        matches!(self.route.handler(), Change::Upkeep(_))
    }

    // Удаление из корзины и обслуживание идут несколькими шагами писателя.
    // Вход и право проверяются в первой транзакции, как у остальных записей.
    pub fn run_upkeep(
        &self,
        steps: &mut crate::db::Steps<'_>,
        headers: &HeaderMap,
        ip: &str,
        body: &Value,
    ) -> std::result::Result<JsonResponse, crate::db::Error> {
        let Change::Upkeep(job) = self.route.handler() else {
            return Err(rusqlite::Error::InvalidQuery.into());
        };
        let admit = Box::new(|db: &Connection, _: &Actor| {
            let principal =
                match auth::authenticate(db, headers, &self.path, ip, self.route.auth_route())?
                    .outcome
                {
                    Ok(p) => p,
                    Err(r) => return Ok(Err(r)),
                };
            if let auth::Principal::Employee {
                key_id: Some(id), ..
            } = &principal
            {
                auth::touch(db, *id)?;
            }
            let policy = Policy::load(db, &principal)?;
            match self.route.authorize(&self.method, policy.as_ref(), None)? {
                Ok(_) => {}
                Err(Denial::NotVisible) => return Ok(Err(error(404, "Сделка не найдена"))),
                Err(Denial::BrowserOnly) => return Ok(Err(error(403, auth::manage::BROWSER))),
                Err(_) => return Ok(Err(forbidden())),
            }
            Ok(Ok(policy.ok_or(rusqlite::Error::InvalidQuery)?.me()))
        });
        job.run(steps, body, admit)
    }

    // None означает, что запись ещё не начинали: для текущей строки
    // нет результата scrypt. Ошибка сравнения уже учтена по прежнему ключу.
    pub fn run(
        &self,
        db: &Connection,
        actor: &Actor,
        headers: &HeaderMap,
        ip: &str,
        body: &Value,
        attempts: &auth::Attempts,
    ) -> Result<Option<JsonResponse>> {
        // Записи с паролем планов загрузки не касаются.
        self.run_with_body(
            db,
            actor,
            headers,
            ip,
            |_| Ok(body),
            Services {
                attempts,
                desk: &Arc::default(),
            },
        )
    }

    pub fn run_with_body<B: std::borrow::Borrow<Value>>(
        &self,
        db: &Connection,
        actor: &Actor,
        headers: &HeaderMap,
        ip: &str,
        body: impl FnOnce(bool) -> std::result::Result<B, JsonResponse>,
        services: Services<'_>,
    ) -> Result<Option<JsonResponse>> {
        Ok(match self.execute(db, actor, headers, ip, body, services) {
            Ok(reply) => Some(reply),
            Err(Stop::Need(_)) => None,
            Err(Stop::Sql(e)) => return Err(e),
        })
    }

    fn execute<B: std::borrow::Borrow<Value>>(
        &self,
        db: &Connection,
        actor: &Actor,
        headers: &HeaderMap,
        ip: &str,
        body: impl FnOnce(bool) -> std::result::Result<B, JsonResponse>,
        services: Services<'_>,
    ) -> Outcome {
        let Services { attempts, desk } = services;
        // Ошибка формата у Express предшествует отказу по сессии.
        let auth =
            auth::authenticate(db, headers, &self.path, ip, self.route.auth_route())?.outcome;
        let input = match body(auth.is_err()) {
            Ok(v) => v,
            Err(response) => return Ok(response),
        };
        let body = input.borrow();
        let principal = match auth {
            Ok(p) => p,
            Err(r) => return Ok(r),
        };
        if let auth::Principal::Employee {
            key_id: Some(id), ..
        } = &principal
        {
            auth::touch(db, *id)?;
        }
        let policy = Policy::load(db, &principal)?;
        // В Express слой /deals/:id скрывает сделку до проверки права маршрута.
        let deal = match self.route.handler() {
            Change::Record(
                Operation::DealNote(id, _)
                | Operation::EditDeal(id)
                | Operation::Position(id)
                | Operation::NewContact(id)
                | Operation::DuplicateDeal(id)
                | Operation::AddContact(id)
                | Operation::RemoveContact(id, _)
                | Operation::DeleteDeal(id)
                | Operation::Inbox(crate::records::Inbox::DealSeen(id, _))
                | Operation::Comms(
                    crate::records::Comms::Call(id)
                    | crate::records::Comms::Message(id)
                    | crate::records::Comms::Retry(id, _)
                    | crate::records::Comms::Manual(id)
                    | crate::records::Comms::Edit(id, _)
                    | crate::records::Comms::LinkContact(id, _),
                )
                | Operation::Mailing(crate::records::Mailing::Contact(id, _)),
            ) => Some(*id),
            _ => None,
        };
        let change = match self.route.authorize(&self.method, policy.as_ref(), deal)? {
            Ok(change) => change,
            Err(Denial::NotVisible) => return Ok(error(404, "Сделка не найдена")),
            Err(Denial::BrowserOnly) => return Ok(error(403, auth::manage::BROWSER)),
            Err(_) => return Ok(forbidden()),
        };
        // У формы сайта нет сотрудника: право «открыто», запись без политики.
        if let Change::PublicForm(token) = change {
            return Ok(crate::records::form::submit(db, token, ip, body)?);
        }
        if let Change::Identity(action) = change {
            if let Some(p) = &policy {
                actor.set(p.me());
            }
            return action.run(
                auth::manage::Request {
                    db,
                    headers,
                    ip,
                    body,
                    attempts,
                    password: Some(&self.password),
                },
                &principal,
                policy.as_ref(),
            );
        }
        let p = policy.as_ref().ok_or(rusqlite::Error::InvalidQuery)?;
        actor.set(p.me());
        if let Change::Record(op) = change {
            return Ok(op.run(db, p, actor, headers, body)?);
        }
        if let Change::Import(step) = change {
            return Ok(plans::Call {
                db,
                policy: p,
                headers,
                body,
                desk,
            }
            .run(*step)?);
        }
        if let Change::Upkeep(_) = change {
            return Err(Stop::Sql(rusqlite::Error::InvalidQuery));
        }
        Ok(change.apply(db, p, body, self.method == Method::DELETE)?)
    }
}

impl Change {
    fn apply(
        &self,
        db: &Connection,
        p: &Policy<'_>,
        body: &Value,
        delete: bool,
    ) -> Result<JsonResponse> {
        use Change::*;
        let user = p.me();
        match self {
            Record(_) | Identity(_) | Upkeep(_) | PublicForm(_) | Import(_) | Copy(_)
            | Migrate(_) => {
                unreachable!()
            }
            Updates(step) => updates(db, user, *step, body),
            Shared(edit) => edit.apply(db, p, body),
            Filter(id) => views::filter(db, user, body, *id, delete),
            Report(id) => views::report(db, user, body, *id, delete),
            ReportPrefs => views::prefs(db, user, body),
            Columns(deal) => lists::columns(db, user, body, *deal),
            Favorite(id) => lists::favorites(db, p, body, *id, delete),
            Language | Theme | Skin => {
                let (key, choices, message): (_, &[_], _) = match self {
                    Language => ("lang", &["", "ru", "en", "sr"], "Проверьте язык"),
                    Theme => (
                        "theme",
                        &["", "auto", "light", "graphite"],
                        "Проверьте тему",
                    ),
                    _ => (
                        "skin",
                        &["", "winxp", "gta6", "barbie", "newyear"],
                        "Проверьте скин",
                    ),
                };
                let input = &body[key];
                let value = if input.is_null() {
                    ""
                } else if let Some(s) = input.as_str() {
                    s
                } else {
                    return Ok(error(400, message));
                };
                if !(choices.contains(&value)
                    || (matches!(self, Skin)
                        && value == "custom"
                        && db.query_row(
                            "SELECT EXISTS(SELECT 1 FROM user_skins WHERE user_id=?)",
                            [user],
                            |r| r.get(0),
                        )?))
                {
                    return Ok(error(400, message));
                }
                db.execute(
                    &format!("UPDATE users SET {key}=? WHERE id=?"),
                    params![value, user],
                )?;
                Ok(ok(json!({(key):value})))
            }
            Ping => {
                let Some(days) = body["days"]
                    .as_f64()
                    .filter(|n| n.fract() == 0. && (1.0..=30.0).contains(n))
                else {
                    return Ok(error(400, "Шаг пинга — от 1 до 30 рабочих дней"));
                };
                db.execute(
                    "UPDATE users SET ping_days=? WHERE id=?",
                    params![days, user],
                )?;
                Ok(ok(json!({"days":days})))
            }
            Donate | Share => {
                let field = if matches!(self, Donate) {
                    "donate_seen_at"
                } else {
                    "share_seen_at"
                };
                db.execute(
                    &format!(
                        "UPDATE users SET {field}=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id=?"
                    ),
                    [user],
                )?;
                Ok(ok(json!({"due":false})))
            }
            Presence => {
                db.execute("INSERT OR IGNORE INTO user_presence(user_id,minute) VALUES(?,strftime('%Y-%m-%d %H:%M','now'))",[user])?;
                let mut r = JsonResponse::new(204, String::new());
                for h in ["content-type", "content-length", "etag"] {
                    r.headers.remove(h);
                }
                Ok(r)
            }
        }
    }
}

// Номер формы из адреса public/forms/:token. Номера случайные шестнадцатеричные: адрес со
// знаком % ни одной форме не подходит, раскодировать его незачем.
fn form_token(path: &str) -> Option<&str> {
    let token = path.strip_prefix("public/forms/")?;
    (!token.is_empty() && !token.contains('/')).then_some(token)
}

// Маршруты «Обновлений». Проверку ленты делает
// входной сервер после записи: ответ несёт только метку updates.
fn updates(db: &Connection, user: i64, step: UpdateStep, body: &Value) -> Result<JsonResponse> {
    match step {
        UpdateStep::Check => {
            let mut r = ok(json!({}));
            r.later = Some(Box::new(crate::auth::Later::Updates(true)));
            Ok(r)
        }
        UpdateStep::Seen => Ok(ok(crate::updates::seen(db, user)?)),
        UpdateStep::Install => {
            // requested_by: имя, иначе почта сотрудника (user?.name || user?.email).
            let who: String = db.query_row(
                "SELECT COALESCE(NULLIF(name,''),NULLIF(email,''),'') FROM users WHERE id=?",
                [user],
                |r| r.get(0),
            )?;
            Ok(match crate::updates::request(&body["version"], &who) {
                Ok(request) => {
                    let mut r = ok(json!({
                        "ok": true,
                        "request": request,
                        "updater": crate::updates::updater_state(),
                    }));
                    r.status = 202;
                    r
                }
                Err((status, text)) => error(status, text),
            })
        }
    }
}
