//! У версий свой формат ответа. Область и права проверяет то же объявление,
//! которое выбирает обработчик для снимка WAL.
use crate::{
    access::{
        Policy, Record, Trash,
        catalog::DEALS_CREATE,
        present::Kind,
        route::{Declaration, Declared},
    },
    auth::{self, JsonResponse, Principal},
    comms::mail_files::{self, Mailbox},
    query::{Query, positive},
    response::{error, forbidden, object, ok},
};
use http::{HeaderMap, Method, Uri};
use rusqlite::{Connection, Result, ToSql};
use serde_json::{Value, json};

mod lead;
mod v4;
pub use v4::{
    Arg,
    stages::{Clock, work_hours},
    unix,
};

/// Отчёты v4. Считает их процесс тяжёлых запросов (crm-server/src/heavy/report/api.rs).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Report {
    Full,
    Compare,
    Reaction,
}

/// Чтение v4 вне обычного читателя: список с поиском или тяжёлый запрос.
pub struct Keyed(v4::Route, v4::Input);

impl Keyed {
    fn new(uri: &Uri) -> Option<(Declaration, Self)> {
        let path = uri.path().strip_prefix("/api/v4/")?;
        let parts = path
            .strip_suffix('/')
            .unwrap_or(path)
            .split('/')
            .collect::<Vec<_>>();
        let (read, rights) = v4::Route::parse(&parts)?;
        Some((
            Declaration::api_key("crm:read", rights),
            Self(read, v4::Input::new(uri)),
        ))
    }
    pub(crate) fn search(uri: &Uri) -> Option<(Declaration, Self)> {
        Self::new(uri).filter(|(_, k)| k.0.searches() && !k.1.search().is_empty())
    }
    pub(crate) fn heavy(uri: &Uri) -> Option<(Declaration, Self)> {
        Self::new(uri).filter(|(_, k)| k.0.heavy())
    }
    // Текст ищется по индексу. У тегов и заявок «Входящих» индекса нет.
    pub(crate) fn indexed(&self) -> bool {
        !matches!(self.0, v4::Route::Tags(_) | v4::Route::Unsorted)
            && !self.1.search().trim_matches(crate::space).is_empty()
    }
    /// Группировка с поиском читает индекс: перед запуском процесса его нужно обновить.
    pub fn grouped_search(&self) -> bool {
        matches!(self.0, v4::Route::Aggregate)
            && self.1.args["entity"].string() != "unsorted"
            && self.indexed()
    }
    /// Место в очереди тяжёлых запросов нужно, отдельный процесс — нет.
    pub(crate) fn light(&self) -> bool {
        matches!(self.0, v4::Route::Communications)
    }
    pub fn report(&self) -> Option<Report> {
        match self.0 {
            v4::Route::Report(kind) => Some(kind),
            _ => None,
        }
    }
    pub fn args(&self) -> &Arg {
        &self.1.args
    }
    pub fn with(&self, name: &str) -> bool {
        self.1.with(name)
    }
    pub fn run(&self, db: &Connection, p: &Policy<'_>) -> Result<JsonResponse> {
        Context { db, p }.v4(&self.0, &self.1)
    }
}

enum Handler {
    Patch(crate::records::api::Patch),
    Bridge(crate::comms::Bridge),
    Lead,
    // Вложение письма (mail_files.rs): сюда доходит то, что отложил его обработчик.
    File,
    V4(v4::Route, v4::Input),
    // Адреса или метода нет. Ключ всё равно нужен, и любой действующий подходит:
    // ворота /api/v1 и /api/v4 стоят до поиска маршрута.
    Unknown,
    Pipelines,
    Deals(Option<i64>),
}

pub enum Read {
    Ready(JsonResponse),
    Touch(i64),
    /// Маршрута нет, ключ действует: страницу 404 собирает сервер.
    Missing,
}

pub struct Request {
    route: Declared<Handler>,
    uri: Uri,
    query: Query,
}

fn key_id(actor: &Principal) -> Option<i64> {
    match actor {
        Principal::Employee { key_id, .. } => *key_id,
        Principal::Integration { key_id } => Some(*key_id),
        Principal::Anonymous => None,
    }
}

// Корзина запроса, номер ключа с несвежей отметкой last_used_at и автор.
type Inspected = (
    String,
    Option<i64>,
    std::result::Result<Principal, JsonResponse>,
);
fn inspect(
    db: &Connection,
    h: &HeaderMap,
    path: &str,
    ip: &str,
    route: auth::Route<'_>,
) -> Result<Inspected> {
    inspected(db, h, path, ip, auth::authenticate(db, h, path, ip, route)?)
}
fn inspected(
    db: &Connection,
    h: &HeaderMap,
    path: &str,
    ip: &str,
    check: auth::Authentication,
) -> Result<Inspected> {
    let rate = auth::browser_rate(h, path, ip)
        .or(check.rate)
        .ok_or(rusqlite::Error::InvalidQuery)?;
    let id = check.outcome.as_ref().ok().and_then(key_id);
    let sql = "SELECT 1 FROM api_keys WHERE id=? AND
               (last_used_at IS NULL OR last_used_at<datetime('now','-1 minute'))";
    let due = if let Some(id) = id
        && db.prepare_cached(sql)?.exists([id])?
    {
        Some(id)
    } else {
        None
    };
    Ok((rate.bucket, due, check.outcome))
}

/// Вложение письма (comms/mail_files.rs): корзина, отметка ключа и его подключение.
/// Всё это проверяется до приёма тела.
pub fn mail_file(
    db: &Connection,
    h: &HeaderMap,
    path: &str,
    ip: &str,
) -> Result<(
    String,
    Option<i64>,
    std::result::Result<Mailbox, JsonResponse>,
)> {
    let route = Declaration::api_key("comms:write", &[]).with_handler(());
    let (bucket, due, actor) = inspect(db, h, path, ip, route.auth_route())?;
    let actor = match actor {
        Ok(actor) => actor,
        Err(refusal) => return Ok((bucket, due, Err(refusal))),
    };
    let policy = Policy::load(db, &actor)?;
    let allowed = route
        .authorize(&Method::POST, policy.as_ref(), None)?
        .is_ok();
    let link = match (policy, key_id(&actor)) {
        (Some(p), Some(key)) if allowed => mail_files::admit(db, &p, key)?,
        _ => Err(forbidden()),
    };
    Ok((bucket, due, link))
}

impl Request {
    /// Любой запрос внутри /api/v1 и /api/v4, в том числе с неизвестным адресом.
    pub fn parse(method: &Method, uri: &Uri) -> Option<Self> {
        let path = uri.path().strip_prefix("/api/")?;
        let parts = path
            .strip_suffix('/')
            .unwrap_or(path)
            .split('/')
            .collect::<Vec<_>>();
        if !matches!(parts[0], "v1" | "v4") {
            return None;
        }
        let route = Self::route(method, uri, &parts).unwrap_or_else(|| {
            Declaration::api_key("crm:read", &[]).with_handler(Handler::Unknown)
        });
        Some(Self {
            route,
            uri: uri.clone(),
            query: Query::parse(uri.query().unwrap_or_default()),
        })
    }

    fn route(method: &Method, uri: &Uri, parts: &[&str]) -> Option<Declared<Handler>> {
        if let Some((decl, bridge)) = crate::comms::Bridge::parse(method, parts) {
            return Some(decl.with_handler(Handler::Bridge(bridge)));
        }
        if *method == Method::POST {
            return Some(match parts {
                ["v1", "leads"] => {
                    Declaration::api_key("leads:write", &[DEALS_CREATE]).with_handler(Handler::Lead)
                }
                ["v1", "messages", id, "files"] if !id.is_empty() => {
                    Declaration::api_key("comms:write", &[]).with_handler(Handler::File)
                }
                _ => return None,
            });
        }
        if *method == Method::PATCH {
            let (decl, patch) = crate::records::api::route(parts)?;
            return Some(decl.with_handler(Handler::Patch(patch)));
        }
        if !matches!(*method, Method::GET | Method::HEAD) {
            return None;
        }
        let read = |handler| Declaration::api_key("deals:read", &[]).with_handler(handler);
        Some(match parts {
            ["v1", "pipelines"] => read(Handler::Pipelines),
            ["v1", "deals"] => read(Handler::Deals(None)),
            ["v1", "deals", id] if !id.is_empty() => {
                read(Handler::Deals(Some(crate::routes::id(id)?)))
            }
            ["v4", rest @ ..] => {
                let (route, rights) = v4::Route::parse(rest)?;
                Declaration::api_key("crm:read", rights)
                    .with_handler(Handler::V4(route, v4::Input::new(uri)))
            }
            _ => return None,
        })
    }

    /// Методы адреса для ответа OPTIONS. GET есть всегда: его держит общий ответ 404.
    pub fn methods(uri: &Uri) -> Vec<&'static str> {
        let known = |method: &Method| {
            Self::parse(method, uri).is_some_and(|r| !matches!(r.route.handler(), Handler::Unknown))
        };
        let mut list = vec!["GET", "HEAD"];
        list.extend(known(&Method::PATCH).then_some("PATCH"));
        list.extend(known(&Method::POST).then_some("POST"));
        list
    }

    /// Этот запрос до ключа проверил сервер, а выполнить его должен другой путь.
    pub fn deferred(&self) -> bool {
        match self.route.handler() {
            Handler::File => true,
            Handler::V4(route, _) => route.heavy(),
            _ => false,
        }
    }

    // Запрос с телом, которое пишет: правка записи или событие мостика.
    pub fn writes(&self) -> bool {
        matches!(
            self.route.handler(),
            Handler::Patch(_) | Handler::Bridge(_) | Handler::Lead
        )
    }

    pub fn bridges(&self) -> bool {
        matches!(self.route.handler(), Handler::Bridge(_))
    }

    // Предел тела: у событий мостика свой (64 КБ), больше — 413.
    pub fn body_limit(&self) -> Option<usize> {
        matches!(self.route.handler(), Handler::Bridge(_))
            .then_some(crate::comms::bridge::BODY_LIMIT)
    }

    fn authenticate(
        &self,
        db: &Connection,
        h: &HeaderMap,
        ip: &str,
    ) -> Result<auth::Authentication> {
        if matches!(self.route.handler(), Handler::Unknown) {
            return auth::any_key(db, h, self.uri.path(), ip);
        }
        auth::authenticate(db, h, self.uri.path(), ip, self.route.auth_route())
    }

    // Время из SQLite, как в UPDATE. Свежий ключ не должен ждать очереди писателя.
    pub fn patch_probe(
        &self,
        db: &Connection,
        h: &HeaderMap,
        ip: &str,
    ) -> Result<(String, std::result::Result<Option<i64>, JsonResponse>)> {
        let (bucket, due, actor) = self.inspect(db, h, ip)?;
        Ok((bucket, actor.map(|_| due)))
    }

    #[cfg(test)]
    fn probe(&self, db: &Connection, h: &HeaderMap, ip: &str) -> Result<(String, Option<i64>)> {
        let (bucket, due, _) = self.inspect(db, h, ip)?;
        Ok((bucket, due))
    }
    fn inspect(&self, db: &Connection, h: &HeaderMap, ip: &str) -> Result<Inspected> {
        inspected(db, h, self.uri.path(), ip, self.authenticate(db, h, ip)?)
    }

    // Если отметка свежая, автор и данные уже в одном снимке WAL.
    // После списания ошибка SQL должна стать ответом, иначе повтор спишет место ещё раз.
    pub fn read(
        &self,
        db: &Connection,
        h: &HeaderMap,
        ip: &str,
        method: &Method,
        writing: Option<&str>,
        take: impl FnOnce(&str) -> f64,
    ) -> Result<Read> {
        let (bucket, due, actor) = self.inspect(db, h, ip)?;
        let wait = take(&bucket);
        if wait > 0. {
            return Ok(Read::Ready(JsonResponse::too_many(wait)));
        }
        if writing.is_none()
            && let Some(id) = due
        {
            return Ok(Read::Touch(id));
        }
        if actor.is_ok() && self.missing(method) {
            return Ok(Read::Missing);
        }
        let mut response = match actor {
            Ok(actor) => self
                .execute(db, actor, method, None)
                .unwrap_or_else(|e| crate::db::Error::Sql(e).response()),
            Err(e) => e,
        };
        // В Node неизвестный Bearer отсекается до ворот записи. Отказ по
        // области или роли живого ключа и запрос без Bearer проходят через них.
        if let Some(mark) = writing
            && (!bucket.starts_with("ip:") || auth::browser_rate(h, self.uri.path(), ip).is_some())
        {
            response.headers.insert("x-writing", mark.into());
        }
        Ok(Read::Ready(response))
    }

    /// Маршрута нет, и отвечает страница 404: JSON у неизвестного адреса получает только чтение.
    pub fn missing(&self, method: &Method) -> bool {
        matches!(self.route.handler(), Handler::Unknown)
            && !matches!(*method, Method::GET | Method::HEAD)
    }

    pub fn touch(&self, db: &Connection, h: &HeaderMap, id: i64) -> Result<()> {
        if self
            .authenticate(db, h, "")?
            .outcome
            .as_ref()
            .ok()
            .and_then(key_id)
            == Some(id)
        {
            auth::touch(db, id)?;
        }
        Ok(())
    }

    pub fn run(
        &self,
        db: &Connection,
        h: &HeaderMap,
        ip: &str,
        method: &Method,
        write: Option<(&crate::db::Actor, &Value)>,
    ) -> Result<JsonResponse> {
        let actor = match self.authenticate(db, h, ip)?.outcome {
            Ok(a) => a,
            Err(e) => return Ok(e),
        };
        self.execute(
            db,
            actor,
            method,
            write.map(|(writer, body)| (writer, h, body)),
        )
    }

    fn execute(
        &self,
        db: &Connection,
        actor: Principal,
        method: &Method,
        write: Option<(&crate::db::Actor, &HeaderMap, &Value)>,
    ) -> Result<JsonResponse> {
        if matches!(self.route.handler(), Handler::Unknown) {
            return Ok(error(404, "Маршрут не найден"));
        }
        let Some(p) = Policy::load(db, &actor)? else {
            return Ok(forbidden());
        };
        let Ok(route) = self.route.authorize(method, Some(&p), None)? else {
            return Ok(match self.route.handler() {
                Handler::Patch(change) => change.denied(),
                _ => forbidden(),
            });
        };
        let ctx = Context { db, p: &p };
        match route {
            Handler::Bridge(bridge) => {
                let (_, _, body) = write.ok_or(rusqlite::Error::InvalidQuery)?;
                bridge.run(
                    db,
                    &p,
                    body,
                    key_id(&actor).ok_or(rusqlite::Error::InvalidQuery)?,
                )
            }
            Handler::Patch(change) => {
                let (writer, _, body) = write.ok_or(rusqlite::Error::InvalidQuery)?;
                change.run(
                    db,
                    &p,
                    writer,
                    body,
                    key_id(&actor).ok_or(rusqlite::Error::InvalidQuery)?,
                )
            }
            Handler::Lead => {
                let (_, h, body) = write.ok_or(rusqlite::Error::InvalidQuery)?;
                let key = key_id(&actor).ok_or(rusqlite::Error::InvalidQuery)?;
                lead::create(db, &p, h, body, key)
            }
            Handler::V4(route, input) => ctx.v4(route, input),
            Handler::File | Handler::Unknown => Err(rusqlite::Error::InvalidQuery),
            Handler::Pipelines => ctx.pipelines(),
            Handler::Deals(id) => ctx.deals(*id, &self.query),
        }
    }
}

struct Context<'a> {
    db: &'a Connection,
    p: &'a Policy<'a>,
}

impl Context<'_> {
    fn rows(&self, sql: &str, args: &[(&str, &dyn ToSql)]) -> Result<Vec<Value>> {
        let mut stmt = self.db.prepare_cached(sql)?;
        self.p.bind(&mut stmt)?;
        for (name, value) in args {
            let i = stmt
                .parameter_index(name)?
                .ok_or(rusqlite::Error::InvalidQuery)?;
            stmt.raw_bind_parameter(i, *value)?;
        }
        stmt.raw_query().mapped(object).collect()
    }
    fn pipelines(&self) -> Result<JsonResponse> {
        let scope = self.p.list_sql(Record::Pipeline, "p");
        let mut pipes=self.rows(&format!("SELECT p.id,p.name,p.sort_order FROM pipelines p WHERE {scope} ORDER BY p.sort_order,p.id"),&[])?;
        let stages=self.rows(&format!("SELECT s.id,s.pipeline_id,s.name,s.kind,s.sort_order FROM stages s JOIN pipelines p ON p.id=s.pipeline_id WHERE {scope} ORDER BY s.pipeline_id,s.sort_order,s.id"),&[])?;
        for pipe in &mut pipes {
            pipe["stages"] = Value::Array(
                stages
                    .iter()
                    .filter(|s| s["pipeline_id"] == pipe["id"])
                    .cloned()
                    .collect(),
            );
        }
        Ok(ok(json!({"items":pipes})))
    }

    fn deals(&self, id: Option<i64>, q: &Query) -> Result<JsonResponse> {
        let scope = self.p.list_sql(Record::Deal, "d");
        let sql=format!("SELECT d.id,d.name,d.stage_id,s.pipeline_id,s.kind stage_kind,d.owner_id,d.contact_id,d.company_id,d.price,d.source,d.tags,d.description,d.loss_reason,d.created_at,d.updated_at
            FROM deals d JOIN stages s ON s.id=d.stage_id WHERE d.deleted_at IS NULL AND {scope}");
        if let Some(id) = id {
            let rows = self.rows(&format!("{sql} AND d.id=@id"), &[("@id", &id)])?;
            return Ok(match self.p.present_all(Kind::Deal, rows)?.pop() {
                Some(row) => ok(row),
                None => error(404, "Сделка не найдена"),
            });
        }
        let after = q.string("after");
        let after = if after.trim_matches(crate::space).is_empty() {
            Some(0)
        } else {
            crate::query::number(&after)
                .filter(|n| *n == 0.)
                .map(|_| 0)
                .or_else(|| positive(&after))
        };
        let limit = if q.contains("limit") {
            positive(&q.string("limit"))
        } else {
            Some(50)
        };
        let (Some(after), Some(limit @ 1..=100)) = (after, limit) else {
            return Ok(error(400, "Проверьте пагинацию"));
        };
        let mut rows = self.rows(
            &format!("{sql} AND d.id>@after ORDER BY d.id LIMIT @count"),
            &[("@after", &after), ("@count", &(limit + 1))],
        )?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let cursor = more.then(|| rows[limit as usize - 1]["id"].clone());
        Ok(ok(
            json!({"items":self.p.present_all(Kind::Deal,rows)?,"next_after":cursor}),
        ))
    }
}

#[cfg(test)]
mod tests;
