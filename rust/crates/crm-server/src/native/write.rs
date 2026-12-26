mod api;
mod mcp;
use super::*;
use crate::body::{self, busy};
use axum::extract::Request;
use crm_core::{auth::Later, error, personal::Write};
use serde_json::Value;
use std::time::Duration;
use tokio::{
    sync::Semaphore,
    time::{Instant, timeout},
};
use url::{Position, Url};

// Срок ожидания записи у ворот.
pub(super) const GATE_WAIT: Duration = Duration::from_secs(90);
// scrypt занимает ядро и 16 МБ на долю секунды: пароли считаем по одному, остальные ждут очереди.
static SCRYPT: Semaphore = Semaphore::const_new(1);

pub(crate) fn site(headers: &HeaderMap) -> Option<JsonResponse> {
    let joined = |name: &str| {
        headers
            .get_all(name)
            .iter()
            .map(|h| {
                h.as_bytes()
                    .iter()
                    .copied()
                    .map(char::from)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let address = ["origin", "referrer", "referer"]
        .map(joined)
        .into_iter()
        .find(|s| !s.is_empty());
    let foreign = || error(403, "Запрос с другого сайта отклонён");
    if let Some(raw) = address {
        let Ok(url) = Url::parse(&raw) else {
            return Some(error(403, "Неверный Origin"));
        };
        let host = &url[Position::BeforeHost..Position::AfterPort];
        if !host.is_empty() && !headers.get("host").is_some_and(|h| h == host) {
            return Some(foreign());
        }
    }
    matches!(
        joined("sec-fetch-site").as_str(),
        "cross-site" | "same-site"
    )
    .then(foreign)
}

// При JSON.stringify целочисленные ключи идут первыми. Порядок остальных
// влияет на сохранённую строку, ETag и ограничение в 100 ширин.
fn normalize(v: &mut Value) {
    match v {
        Value::Array(values) => values.iter_mut().for_each(normalize),
        Value::Object(map) => {
            fn index(key: &str) -> u32 {
                if key.starts_with('0') && key.len() > 1 {
                    return u32::MAX;
                }
                key.parse::<u32>()
                    .ok()
                    .filter(|_| !key.starts_with('+'))
                    .unwrap_or(u32::MAX)
            }
            if !map.keys().map(|k| index(k)).is_sorted() {
                let mut entries = std::mem::take(map).into_iter().collect::<Vec<_>>();
                entries.sort_by_key(|(k, _)| index(k));
                map.extend(entries);
            }
            map.values_mut().for_each(normalize);
        }
        Value::Number(n)
            if !n.is_f64()
                && n.as_f64()
                    .is_some_and(|x| x.abs() >= 9_007_199_254_740_992.) =>
        {
            *v = Value::from(n.as_f64().unwrap())
        }
        _ => {}
    }
}

enum Parse {
    Fields,
    Scalars(&'static [&'static str]),
    Batch,
    Syntax,
}

impl Parse {
    fn fields(denied: bool, names: Option<&'static [&'static str]>) -> Self {
        if denied {
            Self::Syntax
        } else {
            names.map_or(Self::Fields, Self::Scalars)
        }
    }
}

fn parse(raw: &[u8], mode: Parse) -> Result<Value, JsonResponse> {
    let bad = || error(400, "Тело запроса не JSON");
    let text = String::from_utf8_lossy(raw);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    if text.is_empty() {
        return Ok(serde_json::json!({}));
    }
    // Express проверяет синтаксис до отказа по сессии. У массива
    // нет полей записи, а MCP для любого пакета отвечает одинаково.
    let first = text.trim_start().as_bytes().first();
    if !matches!(first, Some(b'[' | b'{')) {
        return Err(bad());
    }
    if matches!(mode, Parse::Syntax)
        || first == Some(&b'[') && matches!(mode, Parse::Fields | Parse::Scalars(_))
    {
        serde_json::from_str::<serde::de::IgnoredAny>(text).map_err(|_| bad())?;
        return Ok(Value::Array(Vec::new()));
    }
    if let Parse::Scalars(names) = mode {
        return body::select(text, names).map_err(|_| bad());
    }
    let mut value = serde_json::from_str(text).map_err(|_| bad())?;
    normalize(&mut value);
    Ok(value)
}

impl Native {
    async fn password(
        &self,
        action: Write,
        headers: HeaderMap,
        ip: String,
        body: Value,
    ) -> JsonResponse {
        let mut mark = None;
        let mut response = self.verify(action, headers, ip, body, &mut mark).await;
        // После ожидания сохраняем первую отметку, при отказе по таймеру
        // оставляем отметку писателя, который держал ворота в конце.
        if let Some(mark) = mark {
            response
                .headers
                .entry("x-writing")
                .or_insert_with(|| mark.into());
        }
        response
    }

    async fn verify(
        &self,
        mut action: Write,
        headers: HeaderMap,
        ip: String,
        mut body: Value,
        mark: &mut Option<&'static str>,
    ) -> JsonResponse {
        // До повтора писатель не изменил базу. Повторяем
        // только при смене состояния, никогда из-за занятости или ошибки БД.
        for _ in 0..2 {
            // Счёт неудачных попыток читается и пишется под той же очередью:
            // параллельные входы не обходят его предел.
            let Ok(Ok(turn)) = timeout(GATE_WAIT, SCRYPT.acquire()).await else {
                return busy();
            };
            let h = headers.clone();
            let addr = ip.clone();
            let attempts = self.gate.attempts.clone();
            let job = match self
                .readers
                .read(move |db| action.password_job(db, &h, &addr, body, attempts))
                .await
            {
                Ok(job) => job,
                Err(e) => return e.response(),
            };
            let Ok(Ok((prepared, value))) = tokio::task::spawn_blocking(job).await else {
                return error(500, "Ошибка сервера");
            };
            // Ворота бывают закрыты минуту: на это время пускаем считать других.
            let open = self.gate.open.clone().try_read_owned();
            let (permit, _turn) = match open.ok().filter(|open| **open) {
                Some(permit) => (permit, Some(turn)),
                None => {
                    drop(turn);
                    match self.gate_permit().await {
                        Ok((permit, seen)) => {
                            *mark = mark.or(seen);
                            (permit, None)
                        }
                        Err(response) => return response,
                    }
                }
            };
            let h = headers.clone();
            let addr = ip.clone();
            let attempts = self.gate.attempts.clone();
            let result = self
                .writer
                .write(move |db, actor| {
                    let response = prepared.run(db, actor, &h, &addr, &value, &attempts)?;
                    Ok((response, prepared, value, permit))
                })
                .await;
            match result {
                Ok((Some(response), ..)) => return response,
                Ok((None, retry, value, _)) => {
                    action = retry;
                    body = value;
                }
                Err(e) => return e.response(),
            }
        }
        busy()
    }

    // Конца загрузки не ждут заявка с формы сайта (её примет файл, leads.rs) и выход из CRM.
    fn diverts(&self, action: &Write) -> bool {
        action.signs_out() || action.form().is_some() && self.gate.leads.get().is_some()
    }

    // Выход при закрытых воротах: сеанс закрывается сразу, строка удаляется после долгой записи.
    // None — выход по ключу или с испорченной cookie: сеанса нет, запрос ждёт ворота как все.
    async fn sign_out(
        &self,
        action: &Write,
        headers: &HeaderMap,
        input: &body::Input,
        ip: &str,
    ) -> Option<Response> {
        let digest = crm_core::auth::session_digest(headers)?;
        if let body::Input::Json(raw, _) = input
            && let Err(r) = parse(raw, Parse::Syntax)
        {
            return Some(reply(r, false));
        }
        let (who, headers, ip) = (action.who(), headers.clone(), ip.to_owned());
        let known = self
            .readers
            .read(move |db| who.identify(db, &headers, &ip))
            .await;
        Some(match known {
            Err(e) => reply(e.response(), false),
            Ok(Err(refusal)) => reply(refusal, false),
            Ok(Ok(_)) => {
                crate::gate::Ended::close(&self.gate, self.writer.clone(), digest);
                reply(crm_core::auth::signed_out(), false)
            }
        })
    }

    // None — в файл нельзя (тело не объект, очередь полна): заявка ждёт ворота.
    async fn divert(
        &self,
        action: &Write,
        (uri, headers): (&Uri, &HeaderMap),
        input: &body::Input,
        ip: &str,
    ) -> Option<Response> {
        if action.signs_out() {
            return self.sign_out(action, headers, input, ip).await;
        }
        let (leads, token) = (self.gate.leads.get()?, action.form()?.to_owned());
        let body = match input {
            body::Input::Json(raw, _) => match parse(raw, Parse::Fields) {
                Ok(value) => value,
                Err(r) => return Some(reply(r, false)),
            },
            _ => return None,
        };
        if !body.is_object() {
            return None;
        }
        let ip = ip.to_owned();
        let checked = self
            .readers
            .read(move |db| Ok((crm_core::lead_divert(db, &token, &ip, &body)?, body)))
            .await;
        let body = match checked {
            Ok((None, body)) => body,
            Ok((Some(response), _)) => return Some(reply(response, false)),
            Err(e) => return Some(reply(e.response(), false)),
        };
        let agent = headers.get("user-agent");
        let agent = agent.map_or(String::new(), |v| {
            String::from_utf8_lossy(v.as_bytes()).into_owned()
        });
        let path = uri.path_and_query()?.to_string();
        if !leads.enqueue(path, agent, body).await {
            return None;
        }
        let mut r = crm_core::ok(serde_json::json!({"ok": true, "id": null, "queued": true}));
        r.status = 201;
        Some(reply(r, false))
    }

    pub(crate) async fn write(&self, req: &mut Request, access: Access) -> Option<Response> {
        if let Some(reply) = self.upload(req, access).await {
            return Some(reply);
        }
        if let Some(reply) = self.skin(req, access).await {
            return Some(reply);
        }
        if let Some(reply) = self.mail_file(req, access).await {
            return Some(reply);
        }
        if matches!(req.uri().path().split('/').nth(2), Some("v1" | "v4")) {
            return self.versioned(req, access).await;
        }
        let action = Write::parse(req.method(), req.uri())?;
        let migrates = action.migrates();
        if migrates == Some(crm_core::migration::desk::Step::Csv) {
            return self.migration_csv(action, req, access).await;
        }
        let ip = client_ip(req.headers(), access)?;
        let h = req.headers();
        if let Some(r) = site(h) {
            return Some(reply(r, false));
        }
        let (rate, key) = match self.rate(h, req.uri().path(), &ip, false).await {
            Ok(choice) => choice,
            Err(response) => return Some(response),
        };
        let wait = self.limit.take(&rate.bucket);
        if wait > 0. {
            return Some(reply(JsonResponse::too_many(wait), false));
        }
        if key.is_some() && action.open_route() {
            return Some(reply(crm_core::auth::keyless(), false));
        }
        // Идёт долгая запись: ждём здесь, до приёма тела. Опрос идущей
        // задачи, заявка с формы и выход не ждут, их путь ниже.
        let deadline = Instant::now() + GATE_WAIT;
        // Копирование и переезд ждут ворота сами: проверки у них идут раньше записи.
        let copies = action.copies() || migrates.is_some();
        if !copies
            && !self.gate.open.try_read().is_ok_and(|open| *open)
            && !(action.watching(&self.gate.desk) || self.diverts(&action))
            && let Err(r) = self.gate.wait(deadline).await
        {
            return Some(reply(r, false));
        }
        // До ожидания памяти нет ни слота отчётов, ни замка, ни разрешения ворот.
        // Отправителя тела, которое не пришло целиком сразу, опознаём до
        // приёма: его байты ждут в доле сотрудника или адреса. Проверка
        // сессии та же, что ниже, второй раз её не читаем.
        let mut early = None;
        let (who, headers) = (action.who(), req.headers().clone());
        let identify = async || {
            if key.is_some() {
                return body::Owner::known(&rate.client);
            }
            let addr = ip.clone();
            let check = self
                .readers
                .read(move |db| who.identify(db, &headers, &addr))
                .await;
            let owner = match &check {
                Ok(Ok(Some(id))) => body::Owner::known(&format!("u:{id}")),
                _ => body::Owner::address(&ip),
            };
            // Базу не прочитали: тело примем в долю адреса, вход проверим ещё раз ниже.
            early = check.ok();
            owner
        };
        let input = match body::prepare(req, body::Target::Write(&action), identify).await {
            Ok(input) => input,
            Err(response) => return Some(response),
        };
        if matches!(input, body::Input::Large) {
            // Место отчётов на время передачи не занимаем, но занятая очередь отказывает сразу.
            if action.heavy()
                && self.limit.enabled()
                && let Some(reason) = self.queue.refusal(Some(&rate.client))
            {
                return Some(crate::heavy::queued(reason, false));
            }
            return Some(body::oversize(req).await);
        }
        let fields = action.scalar_fields();
        let price = match &input {
            body::Input::Json(_, n) => *n,
            _ => 0,
        };
        let defer = !action.needs_password()
            && !action.heavy()
            && matches!(&input, body::Input::Missing | body::Input::Json(_, 0..=64));
        let short = matches!(&input,body::Input::Json(b,_) if b.len()<=1024);
        let defer = defer && (short || price == 0);
        // Для большой записи сначала определяем сотрудника. Все его сессии
        // и личные ключи ждут за одним местом, без занятого соединения БД.
        let (mut action, denied, client) = if defer || (action.open_route() && price <= 64) {
            (action, None, rate.client.clone())
        } else if let Some(check) = early {
            let client = match check {
                Ok(Some(id)) => format!("u:{id}"),
                _ => format!("ip:{ip}"),
            };
            (action, check.err(), client)
        } else {
            let headers = req.headers().clone();
            let addr = ip.clone();
            let checked = self
                .readers
                .read(move |db| {
                    let check = action.identify(db, &headers, &addr)?;
                    Ok((action, check))
                })
                .await;
            let (action, check) = match checked {
                Ok(checked) => checked,
                Err(e) => return Some(reply(e.response(), false)),
            };
            let client = match check {
                Ok(Some(id)) => format!("u:{id}"),
                _ => format!("ip:{ip}"),
            };
            (action, check.err(), client)
        };
        let _ticket = if action.heavy() && self.limit.enabled() {
            // Без входа запрос отчёт не меняет и получит отказ по сессии.
            // Ему достаточно немедленных отказов очереди, ждать с телом нельзя.
            let turn = if denied.is_some() {
                self.queue.refusal(Some(&rate.client)).map_or(Ok(None), Err)
            } else {
                crate::heavy::admit(&self.queue, &rate.client)
                    .await
                    .map(Some)
            };
            match turn {
                Ok(ticket) => ticket,
                Err(reason) => return Some(crate::heavy::queued(reason, false)),
            }
        } else {
            None
        };

        // Тяжёлый слот нельзя держать в очереди памяти. Если места нет,
        // освобождаем его сразу, как при отказе штатной очереди.
        let memory = if price == 0 {
            None
        } else {
            let immediate = _ticket.is_some() || req.extensions().get::<body::Internal>().is_some();
            let price = match &input {
                body::Input::Json(raw, _) if denied.is_some() => body::syntax_cost(raw),
                _ => price,
            };
            let Some(memory) = body::tree(
                price,
                body::client(req, &client),
                immediate,
                body::paid(req),
            )
            .await
            else {
                return Some(body::refused(false, self.gate.writing().await));
            };
            Some(memory)
        };
        if denied.is_none()
            && let body::Input::Json(raw, _) = &input
            && let Some(refusal) = self
                .bulk_room(req.method(), req.uri().path(), req.headers(), || {
                    let body = parse(raw, Parse::Fields).ok()?;
                    body["action"].as_str().map(str::to_owned)
                })
                .await
        {
            return Some(reply(refusal, false));
        }
        // Отбор по тексту читает индекс поиска: до выборки его догоняют, как перед обычным
        // поиском. Без этого только что созданная сделка не попала бы в действие.
        if action.filters()
            && denied.is_none()
            && let body::Input::Json(raw, _) = &input
            && parse(raw, Parse::Fields).is_ok_and(|value| Write::searches(&value))
            && let Err(refusal) = self.fresh_index().await
        {
            return Some(reply(refusal, false));
        }
        if copies {
            let body = match input {
                body::Input::Json(raw, _) => parse(&raw, Parse::fields(denied.is_some(), fields)),
                _ => Ok(Value::Null),
            };
            let body = match (body, denied) {
                (Err(r), _) | (_, Some(r)) => return Some(reply(r, false)),
                (Ok(body), None) => body,
            };
            let (server, headers) = (self.clone(), req.headers().clone());
            // Клиент может уйти: начатая копия всё равно допишется, повтор узнает её итог.
            let task = tokio::spawn(async move {
                if migrates.is_some() {
                    server.migrate(action, headers, ip, body, key, memory).await
                } else {
                    server.copy(action, headers, ip, body, key, memory).await
                }
            });
            return Some(reply(
                task.await.unwrap_or_else(|_| error(500, "Ошибка сервера")),
                false,
            ));
        }
        let permit = loop {
            // Опрос идущей задачи: писатель до её конца занят или не нужен.
            if action.watching(&self.gate.desk) {
                let (headers, ip, desk) =
                    (req.headers().clone(), ip.clone(), self.gate.desk.clone());
                let watched = self
                    .readers
                    .read(move |db| {
                        let found = action.follow(db, &headers, &ip, &desk)?;
                        Ok((action, found))
                    })
                    .await;
                let found = match watched {
                    Ok((back, found)) => {
                        action = back;
                        found
                    }
                    Err(e) => return Some(reply(e.response(), false)),
                };
                if let Some(response) = found {
                    return Some(reply(self.later(response).await, false));
                }
            }
            if let Ok(permit) = self.gate.open.clone().try_read_owned()
                && *permit
            {
                break permit;
            }
            if self.diverts(&action)
                && let Some(response) = self
                    .divert(&action, (req.uri(), req.headers()), &input, &ip)
                    .await
            {
                return Some(response);
            }
            if let Err(r) = self.gate.wait(deadline).await {
                return Some(reply(r, false));
            }
        };
        let (parsed, pending) = match input {
            body::Input::Json(raw, _) if defer => (None, raw),
            body::Input::Json(raw, _) => match parse(&raw, Parse::fields(denied.is_some(), fields))
            {
                Ok(value) => (Some(value), Default::default()),
                Err(r) => return Some(reply(r, false)),
            },
            body::Input::Missing => (Some(Value::Null), Default::default()),
            body::Input::Large => unreachable!(),
        };
        if let Some(r) = denied {
            return Some(reply(r, false));
        }
        if action.needs_password() {
            let body = parsed.expect("Пароль разбирается до расчёта");
            drop(permit);
            let server = self.clone();
            let headers = req.headers().clone();
            // Даже при отключении клиента завершаем учёт попытки. Бюджет
            // остаётся у задачи на всё время вычисления и ожидания ворот.
            let task = tokio::spawn(async move {
                let _memory = memory;
                server.password(action, headers, ip, body).await
            });
            return Some(reply(
                task.await.unwrap_or_else(|_| error(500, "Ошибка сервера")),
                false,
            ));
        }
        let headers = req.headers().clone();
        // Удаление из корзины и обслуживание идут несколькими шагами писателя:
        // файлы удаляются после COMMIT, журнал записи сбрасывается вне транзакции.
        // Долгая запись не начнётся до конца всех шагов.
        if action.upkeep() {
            // Синтаксис Express проверяет до входа, поэтому разбор и здесь до шагов.
            let body = match parsed.map_or_else(|| parse(&pending, Parse::Fields), Ok) {
                Ok(value) => value,
                Err(r) => return Some(reply(r, false)),
            };
            let result = self
                .writer
                .steps(move |steps| {
                    let _hold = (permit, memory);
                    action.run_upkeep(steps, &headers, &ip, &body)
                })
                .await;
            return Some(reply(result.unwrap_or_else(|e| e.response()), false));
        }
        // Передаём разрешение вместе с результатом через COMMIT. Даже если
        // клиент уйдёт, загрузка таблицы не начнётся посреди принятой транзакции.
        let gate = self.gate.clone();
        let (attempts, desk) = (gate.attempts.clone(), gate.desk.clone());
        let result = self
            .writer
            .write_then(
                move |db, actor| {
                    let _memory = memory;
                    let response = action
                        .run_with_body(
                            db,
                            actor,
                            &headers,
                            &ip,
                            |denied| {
                                parsed.map_or_else(
                                    || parse(&pending, Parse::fields(denied, fields)),
                                    Ok,
                                )
                            },
                            crm_core::personal::Services {
                                attempts: &attempts,
                                desk: &desk,
                            },
                        )?
                        .ok_or(rusqlite::Error::InvalidQuery)?;
                    Ok((response, permit))
                },
                move |(response, _)| {
                    // Как collectComms: откаченная запись событий не даёт.
                    for event in &response.comms {
                        gate.live.publish(event);
                    }
                    // Событие вебхука уходит сразу, не дожидаясь такта очереди.
                    if response.deliver {
                        crate::hooks::soon();
                    }
                    // Задача загрузки встаёт в очередь вместе с фиксацией статуса плана,
                    // даже если клиент уже ушёл.
                    if let Some(Later::Import(launch)) = response.later.as_deref()
                        && let Some(queue) = gate.imports.get()
                        && let Some(work) = launch.work()
                    {
                        let _ = queue.send(work);
                    }
                },
            )
            .await;
        // Разрешение ворот отпускаем до ожидания задачи: применение ждёт его само.
        let response = match result {
            Ok((r, permit)) => {
                drop(permit);
                r
            }
            Err(e) => e.response(),
        };
        Some(reply(self.later(response).await, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn array_is_data_only_for_api_batch() {
        let raw = br#"[{"id":7}]"#;
        assert_eq!(parse(raw, Parse::Batch).unwrap()[0]["id"], 7);
        assert_eq!(parse(raw, Parse::Fields).unwrap(), serde_json::json!([]));
        for mode in [Parse::Batch, Parse::Fields, Parse::Syntax] {
            assert_eq!(parse(b"[0,]", mode).unwrap_err().status, 400);
        }
    }

    #[test]
    fn source_precedence_and_port() {
        let mut h = HeaderMap::new();
        h.insert("host", "crm.test".parse().unwrap());
        h.insert("referer", "https://other.test/x".parse().unwrap());
        assert_eq!(site(&h).unwrap().status, 403);
        h.insert("origin", "http://CRM.TEST:80".parse().unwrap());
        assert!(site(&h).is_none());
        h.insert("origin", "https://crm.test:81".parse().unwrap());
        assert_eq!(site(&h).unwrap().status, 403);
        h.insert("origin", "null".parse().unwrap());
        assert!(site(&h).unwrap().body.contains("Неверный Origin"));
        h.remove("origin");
        h.insert("referrer", "https://crm.test/".parse().unwrap());
        assert!(site(&h).is_none());
        h.insert("sec-fetch-site", "same-site".parse().unwrap());
        assert_eq!(site(&h).unwrap().status, 403);
    }
}

#[cfg(test)]
#[test]
fn estimate_covers_live_allocations() {
    // Глобальный счётчик должен видеть только один тест. Отдельный процесс
    // позволяет сохранить параллельный запуск остальных проверок workspace.
    const ISOLATED: &str = "CRM_TEST_ESTIMATE_ONLY";
    if std::env::var_os(ISOLATED).is_none() {
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "estimate_covers_live_allocations",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(ISOLATED, "1")
            .status()
            .unwrap();
        assert!(run.success());
        return;
    }
    fn next(state: &mut usize) -> usize {
        *state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        *state >> 32
    }
    fn generate(state: &mut usize, depth: usize) -> String {
        match next(state) % if depth == 0 { 4 } else { 7 } {
            0 => "1.25e-16".into(),
            1 => r#""\u0414\u0430\ud83d\ude00""#.into(),
            2 => "null".into(),
            3 => format!(r#""{}""#, "x".repeat(next(state) % 512)),
            4 => format!("[{}]", generate(state, depth - 1)),
            kind => {
                let mut entries = Vec::new();
                // Широкие объекты и массивы, не только до семи полей.
                let width = if next(state).is_multiple_of(5) { 64 } else { 8 };
                for i in (0..next(state) % width).rev() {
                    let value = generate(state, depth - 1);
                    entries.push(if kind == 5 {
                        let key = [
                            "theme".to_owned(),
                            i.to_string(),
                            "к".repeat(next(state) % 512),
                        ][next(state) % 3]
                            .clone();
                        format!(r#""{key}":{value}"#)
                    } else {
                        value
                    });
                }
                let joined = entries.join(",");
                if kind == 5 {
                    format!("{{{joined}}}")
                } else {
                    format!("[{joined}]")
                }
            }
        }
    }

    let action = Write::parse(&Method::PUT, &"/api/me/theme".parse().unwrap()).unwrap();
    let mut cases = 0;
    let mut ratio = 0.;
    let mut check = |raw: &[u8], valid: bool| {
        for (target, mode) in [
            (body::Target::Api, Parse::Batch),
            (
                body::Target::Write(&action),
                Parse::Scalars(action.scalar_fields().unwrap()),
            ),
        ] {
            let Some(kib) = body::weight(raw, target) else {
                continue;
            };
            let (value, peak) = crate::budget::peak(|| parse(raw, mode));
            assert_eq!(value.is_ok(), valid);
            assert!(
                peak <= kib * 1024,
                "{} байт входа, пик {peak}, резерв {kib} КиБ",
                raw.len()
            );
            ratio = f64::max(ratio, peak as f64 / (kib * 1024) as f64);
            cases += 1;
        }
    };
    let mut seed = 271828;
    for _ in 0..1000 {
        let v = generate(&mut seed, 6);
        check(
            format!(r#"{{"theme":{v},"2":{v},"1":{v},"theme":1e2}}"#).as_bytes(),
            true,
        );
    }
    for i in 1..=127 {
        check(
            format!("{}0{}", "[".repeat(i), "]".repeat(i)).as_bytes(),
            true,
        );
    }
    for item in ["0", "[0]", "{}", "{\"\":0}", "[{},[0]]", r#""\u0438""#] {
        for n in [1, 5, 129, 4097, 65537, 110000] {
            let dense = format!("[{}{item}]", format!("{item},").repeat(n - 1));
            check(dense.as_bytes(), true);
            // Обрыв посередине и ошибочный байт в конце: разбор падает,
            // но память до ошибки тоже должна уложиться в резерв.
            check(&dense.as_bytes()[..dense.len() / 2], false);
            check(
                &[&dense.as_bytes()[..dense.len() - 1], b"\xff]"].concat(),
                false,
            );
        }
    }
    for item in [r#""\u0438""#, r#""{}""#] {
        check(
            format!(r#"{{"theme":"{}"}}"#, item.trim_matches('"').repeat(160000)).as_bytes(),
            true,
        );
    }
    check(
        format!(
            r#"{{"{}":0,"{}":1}}"#,
            "k".repeat(500000),
            "k".repeat(500000)
        )
        .as_bytes(),
        true,
    );
    check(
        &[b"[\"".as_slice(), &vec![255; 300000], b"\"]"].concat(),
        true,
    );
    // Большой объект с числовыми ключами в обратном порядке идёт через
    // сортировку normalize, как и широкий объект из строк.
    for n in [9, 1000, 40000] {
        let keys = (0..n).rev().map(|i| format!(r#""{i}":{i}"#));
        check(
            format!("{{{}}}", keys.collect::<Vec<_>>().join(",")).as_bytes(),
            true,
        );
        let words = (0..n).map(|i| format!(r#""к{i}":"{}""#, "я".repeat(i % 7)));
        check(
            format!("{{{}}}", words.collect::<Vec<_>>().join(",")).as_bytes(),
            true,
        );
    }
    eprintln!("{cases} разборов, максимум пик/резерв {ratio:.4}");
}
