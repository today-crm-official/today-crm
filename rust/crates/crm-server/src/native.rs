mod last;
mod live;
mod mail_files;
mod room;
mod skin;
mod upload;
pub(crate) use upload::{early, random_hex, write_new};
pub(crate) use write::site;
mod write;
use crate::{files::Files, front::Access, gate::Gate};
use axum::{
    body::Body,
    http::{HeaderMap, Method, Uri},
    response::Response,
};
use crm_core::{
    auth::{JsonResponse, Later, Route},
    db::{Readers, Writer},
    rate::Limiter,
    routes::{Execution, Request},
};
pub use live::Live;
use std::sync::Arc;

#[derive(Clone)]
pub struct Native {
    pub(super) readers: Readers,
    writer: Writer,
    key_probe: Arc<tokio::sync::Mutex<()>>,
    pub(crate) gate: Gate,
    files: Arc<Files>,
    pub(crate) telegram: Option<Arc<crate::telegram::Portal>>,
    pub(crate) limit: Limiter,
    pub(crate) queue: crate::queue::Queue,
}

impl Native {
    pub fn writer(&self) -> Writer {
        self.writer.clone()
    }

    pub fn spawn_jobs(&self) {
        // Проверка обновлений — только вне тестов.
        if std::env::var("NODE_ENV").as_deref() != Ok("test") {
            crate::updates::start();
        }
        crate::jobs::spawn(self.writer.clone(), self.gate.clone());
        crate::migration::runner::spawn(
            self.gate.clone(),
            self.writer.clone(),
            self.readers.clone(),
        );
    }

    pub async fn open(
        limit: Limiter,
        gate: Gate,
        queue: crate::queue::Queue,
        telegram: Option<crate::telegram::Portal>,
    ) -> Result<Self, crm_core::db::Error> {
        let readers = Readers::from_env().await?;
        let writer = Writer::from_env().await?;
        let _ = gate.index.set(writer.clone());
        let _ = gate.index_reader.set(readers.clone());
        if readers.read(crm_core::sql::search::pending).await? {
            // До первого ответа маленькая база должна быть готова.
            // Остаток большой перестройки не задерживает открытие HTTP.
            match crate::search::batch(&gate, crm_core::sql::search::BATCH).await {
                Ok((_, 0)) => (),
                Ok(_) => gate.drain.notify_one(),
                Err(e) => eprintln!("Начальный пересчёт индекса: {e}"),
            }
        }
        tokio::spawn(crate::search::drain(gate.clone()));
        Ok(Self {
            writer,
            key_probe: Arc::default(),
            gate,
            readers,
            limit,
            queue,
            files: Arc::new(Files::from_env()),
            telegram: telegram.map(Arc::new),
        })
    }

    // Обработчики по порядку. Каждый возвращает None, если адрес не его: тогда запрос цел.
    pub(crate) async fn answer(
        &self,
        req: &mut axum::extract::Request,
        access: Access,
    ) -> Response {
        if let Some(portal) = &self.telegram
            && let Some(reply) = portal.handle(req).await
        {
            return reply;
        }
        if let Some(refusal) = self
            .full(req.method(), req.uri().path(), req.headers())
            .await
        {
            return refusal;
        }
        if let Some(reply) = self
            .handle(req.method(), req.uri(), req.headers(), access)
            .await
        {
            return reply;
        }
        if let Some(reply) = self.write(req, access).await {
            return reply;
        }
        self.unclaimed(req.method(), req.uri(), req.headers(), access)
            .await
    }

    // Чья корзина у запроса и личный ключ, если он есть. Err — готовый отказ.
    // На адресах v1 и v4 вид и область ключа проверяет api.rs.
    pub(crate) async fn rate(
        &self,
        h: &HeaderMap,
        path: &str,
        ip: &str,
        head: bool,
    ) -> Result<(crm_core::auth::Rate, Option<i64>), Response> {
        if let Some(rate) = crm_core::auth::browser_rate(h, path, ip) {
            return Ok((rate, None));
        }
        let failed = |e: crm_core::db::Error| Err(reply(e.response(), head));
        // Проверки идут по одной: место в корзине адреса списано до следующей.
        let mut guard = Some(self.key_probe.lock().await);
        let known = match crm_core::auth::bearer_digest(h) {
            Some(digest) => self.readers.key_exists(digest).await,
            None => Ok(false),
        };
        let (rate, refusal) = match known {
            Err(e) => return failed(e),
            Ok(false) => {
                let rate = crm_core::auth::Rate {
                    client: format!("ip:{ip}"),
                    bucket: format!("ip:{ip}"),
                };
                (rate, crm_core::auth::dead_key())
            }
            Ok(true) => {
                guard.take();
                let (headers, at, addr) = (h.clone(), path.to_string(), ip.to_string());
                // Адреса v1 и v4 принимают и общий ключ, свою область проверяет сам маршрут.
                let route = if crm_core::auth::versioned(path) {
                    Route::ApiKey("crm:read")
                } else {
                    Route::SignedIn
                };
                let checked = self
                    .readers
                    .read(move |db| crm_core::auth::key_rate(db, &headers, &at, &addr, route))
                    .await;
                match checked {
                    Err(e) => return failed(e),
                    Ok((rate, Ok(id))) => return Ok((rate, id)),
                    Ok((rate, Err(refusal))) => (rate, refusal),
                }
            }
        };
        let wait = self.limit.take(&rate.bucket);
        drop(guard);
        if wait > 0. {
            return Err(reply(JsonResponse::too_many(wait), head));
        }
        // Очередь отчётов и выгрузок предшествует отказу по ключу.
        if self.limit.enabled()
            && (path == "/api/reports"
                || path.starts_with("/api/reports/")
                || path.starts_with("/api/export/"))
            && let Err(reason) = crate::heavy::admit(&self.queue, &rate.client).await
        {
            return Err(crate::heavy::refused(reason, head));
        }
        Err(reply(refusal, head))
    }
    pub(crate) async fn touch(&self, id: i64, h: &HeaderMap) -> Result<(), JsonResponse> {
        let Ok(permit) = self.gate.open.clone().try_read_owned() else {
            return Ok(());
        };
        if !*permit {
            return Ok(());
        }
        let headers = h.clone();
        self.writer
            .write(move |db, _| {
                // Адрес v4 подходит и личному, и общему ключу.
                let route = Route::ApiKey("crm:read");
                let (_, key) = crm_core::auth::key_rate(db, &headers, "/api/v4", "", route)?;
                if key.is_ok_and(|key| key == Some(id)) {
                    crm_core::auth::touch(db, id)?;
                }
                Ok(permit)
            })
            .await
            .map(drop)
            .map_err(|e| e.response())
    }
    pub async fn handle(
        &self,
        method: &Method,
        uri: &Uri,
        headers: &HeaderMap,
        access: Access,
    ) -> Option<Response> {
        if !uri.path().starts_with("/api/") {
            return self.files.handle(method, uri, headers).await;
        }
        let ip = client_ip(headers, access)?;
        let request = Request::candidate(method, uri)?;
        let versioned = uri.path().starts_with("/api/v4/");
        // Отказ без ключа собирает versioned, места в очередях он не занимает.
        if versioned && crm_core::auth::bearer_digest(headers).is_none() {
            return None;
        }
        let (rate, key) = match self
            .rate(headers, uri.path(), &ip, method == Method::HEAD)
            .await
        {
            Ok(choice) => choice,
            Err(response) => return Some(response),
        };
        if request.global_search() {
            return Some(
                self.global(method, uri, headers, ip, request, (rate, key))
                    .await,
            );
        }
        let head = method == Method::HEAD;
        let rows = match request.execution() {
            Execution::Export
            | Execution::Report
            | Execution::Compare
            | Execution::Companies
            | Execution::Contacts
            | Execution::JournalSummary
            | Execution::Journal
            | Execution::Team
            | Execution::Day
            | Execution::Api => {
                let indexed = request.api().is_some_and(|api| api.grouped_search());
                let limits = (rate, key);
                return Some(
                    crate::heavy::handle(self, method, uri, headers, limits, indexed).await,
                );
            }
            Execution::ApiComms => {
                let limits = (rate, key);
                return Some(crate::heavy::light(self, method, headers, ip, request, limits).await);
            }
            Execution::ReportRows => true,
            Execution::CommsWait => {
                let query = uri.query().unwrap_or_default();
                return Some(
                    self.comms_wait(method, query, headers, ip, request, (rate, key))
                        .await,
                );
            }
            Execution::Media => {
                return Some(self.media(method, headers, ip, request, (rate, key)).await);
            }
            Execution::Reader => false,
        };
        let wait = self.limit.take(&rate.bucket);
        if wait > 0. {
            return Some(reply(JsonResponse::too_many(wait), head));
        }
        if request.searching() {
            // До обращения к процессу поиска и записи в индекс проверяем вход и объявление
            // маршрута. Сам обработчик заново проверит их в снимке выдачи.
            let h = headers.clone();
            let method = method.clone();
            let (user, request, h, ip, method, access) = match self
                .readers
                .read(move |db| {
                    let owner = request.search_owner(db, &h, &ip, &method)?;
                    Ok((
                        owner,
                        request,
                        crm_core::auth::JobAccess::lookup(db, &h)?,
                        h,
                        ip,
                        method,
                    ))
                })
                .await
            {
                Err(e) => return Some(reply(e.response(), head)),
                Ok((Err(r), ..)) => {
                    // У Node проверка прикладного права идёт после отметки ключа.
                    if r.status == 403
                        && let Some(id) = key
                        && let Err(e) = self.touch(id, headers).await
                    {
                        return Some(reply(e, head));
                    }
                    return Some(reply(conditional(r, headers), head));
                }
                Ok((Ok(user), request, access, h, ip, method)) => {
                    (user, request, h, ip, method, access)
                }
            };
            let client = if self.limit.enabled() {
                let Some(client) = self.gate.search.client(&rate.client) else {
                    return Some(reply(crate::search::many(), head));
                };
                if self.queue.busy() {
                    return Some(crate::heavy::refused(crate::queue::Refused::Busy, head));
                }
                Some(client)
            } else {
                None
            };
            let Some(lease) = self.gate.workers.admit(user, uri, headers, client) else {
                return Some(reply(crate::search::busy(), head));
            };
            if let Some(id) = key
                && let Err(e) = self.touch(id, headers).await
            {
                return Some(reply(e, head));
            }
            if !rows {
                let mark = if versioned {
                    self.gate.writing().await
                } else {
                    None
                };
                let mut response = self
                    .search_job(uri, headers, access, head, request.indexed_list(), lease)
                    .await;
                if let Some(mark) = mark {
                    response
                        .headers_mut()
                        .insert("x-writing", axum::http::HeaderValue::from_static(mark));
                }
                return Some(response);
            }
            let json = self
                .readers
                .read(move |db| crate::heavy::screen::read(db, &request, &h, &ip, &method))
                .await
                .unwrap_or_else(|e| e.response());
            return Some(reply(conditional(json, headers), head));
        }
        // Открытый адрес с ключом откажет сам, отметка ему не нужна.
        if !request.open_route()
            && let Some(id) = key
            && let Err(e) = self.touch(id, headers).await
        {
            return Some(reply(e, head));
        }
        let (h, method, attempts) = (headers.clone(), method.clone(), self.gate.attempts.clone());
        let response = self
            .readers
            .read(move |db| {
                if rows {
                    crate::heavy::screen::read(db, &request, &h, &ip, &method)
                } else {
                    request.run_with_attempts(db, &h, &ip, &method, Some(&attempts))
                }
            })
            .await
            .unwrap_or_else(|e| e.response());
        let response = self.later(response).await;
        Some(reply(conditional(response, headers), head))
    }
}

impl Native {
    // Чтение или запись проверили право и состояние, долгую часть ответа делает сервер.
    pub(crate) async fn later(&self, mut response: JsonResponse) -> JsonResponse {
        match response.later.take().map(|later| *later) {
            None => response,
            Some(Later::Updates(force)) => crm_core::ok(crate::updates::view(force).await),
            Some(Later::Import(launch)) => self.import_answer(launch).await,
            Some(Later::Count(what)) => match self.gate.migration.get() {
                Some(runner) => runner.count(what).await,
                None => crm_core::error(500, "Ошибка сервера"),
            },
        }
    }
}

// У JSON нет Last-Modified. Express проверяет свежесть только успешного ответа.
pub(super) fn conditional(mut response: JsonResponse, headers: &HeaderMap) -> JsonResponse {
    if response.status == 200
        && crate::files::conditions::fresh(headers, &response.headers["etag"], None)
    {
        response.status = 304;
        response.body.clear();
        response.headers.remove("content-length");
        response.headers.remove("content-type");
    }
    response
}

pub(super) fn reply(json: JsonResponse, head: bool) -> Response {
    let mut builder = Response::builder().status(json.status);
    for (name, value) in json.headers {
        builder = builder.header(name, value)
    }
    for cookie in json.cookies {
        builder = builder.header("set-cookie", cookie)
    }
    builder
        .body(if head {
            Body::empty()
        } else {
            Body::from(json.body)
        })
        .unwrap()
}

// Заголовки уже прошли client_address. Как в forwarded и proxy-addr,
// пропускаем пустые адреса, считаем доверенных соседей справа налево.
pub(crate) fn client_ip(headers: &HeaderMap, access: Access) -> Option<String> {
    let depth = match access {
        Access::Direct => 1,
        Access::Proxied(n) => n,
    };
    let chain = headers
        .get_all("x-forwarded-for")
        .iter()
        .map(|v| v.to_str())
        .collect::<Result<Vec<_>, _>>()
        .ok()?
        .join(", ");
    chain
        .rsplit(',')
        .map(|s| s.trim_matches(' '))
        .filter(|s| !s.is_empty())
        .take(depth)
        .last()
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn revalidation_keeps_etag_but_drops_entity_headers() {
        use axum::http::header;
        let mut h = HeaderMap::new();
        let reply = JsonResponse::new(200, "[]".into());
        let tag = reply.headers["etag"].clone();
        h.insert(
            header::IF_NONE_MATCH,
            format!("\"old\", {}", &tag[2..]).parse().unwrap(),
        );
        let reply = conditional(reply, &h);
        assert_eq!(reply.status, 304);
        assert_eq!(reply.headers["etag"], tag);
        assert!(reply.body.is_empty());
        assert!(!reply.headers.contains_key("content-type"));
        assert!(!reply.headers.contains_key("content-length"));
        h.insert(header::IF_NONE_MATCH, "*".parse().unwrap());
        assert_eq!(conditional(JsonResponse::too_many(1.), &h).status, 429);
        h.insert(header::CACHE_CONTROL, "public, no-cache".parse().unwrap());
        assert_eq!(
            conditional(JsonResponse::new(200, "[]".into()), &h).status,
            200
        );
    }

    #[test]
    fn client_uses_same_chain_as_child() {
        let mut h = HeaderMap::new();
        h.append("x-forwarded-for", "a, b".parse().unwrap());
        h.append("x-forwarded-for", "c,  , ".parse().unwrap());
        for (n, expected) in [(1, "c"), (2, "b"), (5, "a")] {
            assert_eq!(client_ip(&h, Access::Proxied(n)).as_deref(), Some(expected));
        }
    }
}

#[cfg(test)]
pub(crate) mod contention;
