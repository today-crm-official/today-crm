use super::*;
use crate::files::redirect::not_found;
use axum::http::header;
use crm_core::{api, auth};

// Тело и тип — у page, остальные заголовки Express ставит до выбора маршрута, как у JSON.
fn plain(page: Response) -> Response {
    let (mut parts, body) = page.into_parts();
    let base = reply(JsonResponse::new(200, String::new()), true);
    for (name, value) in base.headers() {
        if name != header::ETAG && !parts.headers.contains_key(name) {
            parts.headers.insert(name, value.clone());
        }
    }
    Response::from_parts(parts, body)
}

// Express отвечает на OPTIONS сам: методы всех маршрутов адреса через запятую.
fn options(uri: &Uri) -> Response {
    let list = api::Request::methods(uri).join(", ");
    let page = Response::builder()
        .header(header::ALLOW, &list)
        .header(header::CONTENT_TYPE, "text/plain")
        .header(header::CONTENT_LENGTH, list.len())
        .body(axum::body::Body::from(list))
        .unwrap();
    plain(page)
}

impl Native {
    // Здесь и GET может писать last_used_at.
    // Отказ без ключа или с мёртвым ключом, неизвестный адрес и неизвестный метод
    // отвечают сразу: тело для них не нужно, ворота записи ждать незачем.
    pub(super) async fn versioned(&self, req: &mut Request, access: Access) -> Option<Response> {
        let h = req.headers();
        let head = req.method() == Method::HEAD;
        let action = Arc::new(api::Request::parse(req.method(), req.uri())?);
        let safe = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
        let ip = client_ip(h, access)?;
        if !safe && let Some(response) = site(h) {
            return early(response);
        }
        // Тяжёлые запросы и вложения писем выполняют их обработчики. Сюда доходит
        // только запрос без ключа.
        if action.deferred() && auth::bearer_digest(h).is_some() {
            return None;
        }
        let probe = Some(self.key_probe.clone().lock_owned().await);
        if !action.writes() {
            let writing = self.gate.writing().await;
            let (query, headers, addr, method, limit) = (
                action.clone(),
                h.clone(),
                ip.clone(),
                req.method().clone(),
                self.limit.clone(),
            );
            let check = self
                .readers
                .read(move |db| {
                    query.read(db, &headers, &addr, &method, writing, |bucket| {
                        let wait = limit.take(bucket);
                        drop(probe);
                        wait
                    })
                })
                .await;
            let check = match check {
                Ok(check) => check,
                Err(e) => return early(e.response()),
            };
            let (uri, method) = (req.uri(), req.method());
            let missing = || {
                if safe {
                    options(uri)
                } else {
                    plain(not_found(method.as_str(), uri.path()))
                }
            };
            let id = match check {
                api::Read::Ready(r) if safe => return Some(reply(conditional(r, h), head)),
                api::Read::Ready(r) => return early(r),
                api::Read::Touch(id) => id,
                api::Read::Missing => return Some(missing()),
            };
            if let Ok(permit) = self.gate.open.clone().try_read_owned()
                && *permit
            {
                let (action, h) = (action.clone(), h.clone());
                if let Err(e) = self
                    .writer
                    .write(move |db, _| {
                        action.touch(db, &h, id)?;
                        Ok(permit)
                    })
                    .await
                {
                    return Some(reply(e.response(), head));
                }
            }
            if action.missing(method) {
                return Some(missing());
            }
            let (headers, method) = (h.clone(), method.clone());
            let response = self
                .readers
                .read(move |db| action.run(db, &headers, &ip, &method, None))
                .await
                .unwrap_or_else(|e| e.response());
            return Some(reply(conditional(response, h), head));
        }
        let probed = {
            let (action, h, ip) = (action.clone(), h.clone(), ip.clone());
            self.readers
                .read(move |db| action.patch_probe(db, &h, &ip))
                .await
        };
        let (bucket, due) = match probed {
            Ok(probed) => probed,
            Err(e) => return early(e.response()),
        };
        // Место списываем сразу, медленный отправитель не держит очередь проверок ключей.
        let wait = self.limit.take(&bucket);
        drop(probe);
        if wait > 0. {
            return early(JsonResponse::too_many(wait));
        }
        // Express без Bearer сначала разобрал бы JSON и дождался ворот: 401 от этого не меняется.
        let due = match due {
            Err(refusal) if refusal.status == 401 => return early(refusal),
            due => due,
        };
        // Событие мостика не ждёт конца долгой записи: отказ сразу, мостик
        // повторит сам. Остальные записи ждут ворота.
        let deadline = Instant::now() + GATE_WAIT;
        if self.gate.mark().is_some() && due.is_ok() {
            if action.bridges() {
                return early(self.gate.busy());
            }
            if let Err(r) = self.gate.wait(deadline).await {
                return early(r);
            }
        }
        let limit = action.body_limit().unwrap_or(body::MAX_JSON);
        if body::length(h).is_some_and(|n| n > limit) {
            return Some(body::oversize(req).await);
        }
        let input =
            body::prepare(req, body::Target::Api, async || body::Owner::known(&bucket)).await;
        let (body, memory) = match input {
            Err(response) => return Some(response),
            Ok(body::Input::Large) => return Some(body::oversize(req).await),
            // Тела нет или оно не JSON: у маршрута пустые поля.
            Ok(body::Input::Missing) => (Value::Null, None),
            Ok(body::Input::Json(raw, _)) if raw.len() > limit => {
                return Some(body::oversize(req).await);
            }
            Ok(body::Input::Json(raw, price)) => {
                let denied = due.is_err();
                let Some(memory) = body::tree(
                    if denied {
                        body::syntax_cost(&raw)
                    } else {
                        price
                    },
                    body::client(req, &bucket),
                    req.extensions().get::<body::Internal>().is_some(),
                    body::paid(req),
                )
                .await
                else {
                    return Some(body::refused(false, self.gate.writing().await));
                };
                match parse(&raw, if denied { Parse::Syntax } else { Parse::Batch }) {
                    Ok(value) => (value, Some(memory)),
                    Err(response) => return Some(reply(response, false)),
                }
            }
        };
        let permit = loop {
            if let Some(permit) = self.gate.open.clone().try_read_owned().ok().filter(|v| **v) {
                break permit;
            }
            if action.bridges() {
                return Some(reply(self.gate.busy(), false));
            }
            if let Err(r) = self.gate.wait(deadline).await {
                return Some(reply(r, false));
            }
        };
        let h = req.headers();
        // Ошибки разбора тела и лимита имеют приоритет перед проверкой области.
        // У отказа по ключу нет отметки last_used_at, писатель ему не нужен.
        let due = match due {
            Ok(id) => id,
            Err(response) => return Some(reply(response, false)),
        };
        let (h, method, live) = (h.clone(), req.method().clone(), self.gate.live.clone());
        let mut response = self
            .writer
            .write_then(
                move |db, actor| {
                    let _memory = memory;
                    if let Some(id) = due {
                        action.touch(db, &h, id)?;
                    }
                    let response = action.run(db, &h, &ip, &method, Some((actor, &body)))?;
                    Ok((response, permit))
                },
                // События переписки ждущим вкладкам — только после COMMIT.
                move |(response, _)| {
                    for event in &response.comms {
                        live.publish(event);
                    }
                },
            )
            .await
            .map(|(response, _)| response)
            .unwrap_or_else(|e| e.response());
        if let Some(request) = response.autoreply.take() {
            self.autoreply(*request);
        }
        Some(reply(response, false))
    }
}
