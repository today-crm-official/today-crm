use super::{Access, Native, Parse, client_ip, reply};
use crate::body;
use crate::{front::Front, mcp::Input};
use axum::{
    extract::Request,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use crm_core::{
    auth::{self, JsonResponse, Principal, Route},
    error,
};

fn decode(input: &body::Input) -> Input {
    match input {
        body::Input::Missing => Input::Invalid,
        body::Input::Large => Input::Large,
        body::Input::Json(raw, _) => {
            super::parse(raw, Parse::Fields).map_or(Input::Invalid, Input::Json)
        }
    }
}

#[cfg(test)]
use {crate::body::MAX_JSON, axum::body::Body};

#[cfg(test)]
async fn input(req: &mut Request) -> Input {
    let who = async || body::Owner::known("k:test");
    decode(&body::prepare(req, body::Target::Mcp, who).await.unwrap())
}

impl Native {
    pub(crate) async fn mcp(&self, front: &Front, req: &mut Request, access: Access) -> Response {
        let gate = &self.gate;
        let catalog = crate::mcp::catalog();
        let head = req.method() == Method::HEAD;
        let h = req.headers();
        let Some(ip) = client_ip(h, access) else {
            return reply(error(400, "Не удалось определить адрес отправителя"), head);
        };
        if auth::many_authorization(h) {
            return reply(auth::one_authorization(), head);
        }
        if !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS)
            && let Some(r) = super::site(h)
        {
            return reply(r, head);
        }
        // Даже при наличии cookie без Bearer ответ не зависит от тела.
        // Списываем запрос до первой порции, иначе медленный клиент удержит буфер бесплатно.
        if let Some(rate) = auth::browser_rate(h, req.uri().path(), &ip) {
            let wait = self.limit.take(&rate.bucket);
            if wait > 0. {
                return reply(JsonResponse::too_many(wait), head);
            }
            let mut denied = error(401, "Нужен действующий ключ API");
            if let Some(mark) = gate.writing().await {
                denied.headers.insert("x-writing", mark.into());
            }
            return reply(denied, head);
        }
        // Проверки незнакомых ключей идут по одной: место в корзине адреса списано до следующей.
        let known = {
            let _probe = self.key_probe.lock().await;
            let known = match auth::bearer_digest(h) {
                Some(digest) => self.readers.key_exists(digest).await,
                None => Ok(false),
            };
            match known {
                Ok(true) => true,
                Ok(false) => {
                    let wait = self.limit.take(&format!("ip:{ip}"));
                    if wait > 0. {
                        return reply(JsonResponse::too_many(wait), head);
                    }
                    false
                }
                Err(e) => return reply(e.response(), head),
            }
        };
        if !known {
            return reply(auth::dead_key(), head);
        }
        let (headers, addr) = (h.clone(), ip.clone());
        let first = self
            .readers
            .read(move |db| {
                auth::authenticate(db, &headers, "/api/mcp", &addr, Route::ApiKey("crm:read"))
            })
            .await;
        let first = match first {
            Ok(first) => first,
            Err(e) => return reply(e.response(), head),
        };
        let bucket = first.rate.map_or_else(|| format!("ip:{ip}"), |r| r.bucket);
        let wait = self.limit.take(&bucket);
        if wait > 0. {
            return reply(JsonResponse::too_many(wait), head);
        }
        if let Err(r) = first.outcome
            && r.status == 401
        {
            return reply(r, head);
        }
        let input = if req.method() == Method::POST {
            let who = async || body::Owner::known(&bucket);
            match body::prepare(req, body::Target::Tools(catalog), who).await {
                Ok(input) => input,
                Err(r) => return r,
            }
        } else {
            body::Input::Missing
        };
        let writing = gate.writing().await;
        // Express дочитывает слишком большое тело до ответа протокола.
        // Здесь оно уже оплачено и не занимает ни буфера, ни резерва.
        if matches!(input, body::Input::Large) && !body::discard(req).await {
            return StatusCode::REQUEST_TIMEOUT.into_response();
        }
        let mut memory = if let body::Input::Json(_, price) = &input {
            let Some(lease) = body::tree(*price, Some(&bucket), false, 0).await else {
                return body::refused(true, writing);
            };
            Some(lease)
        } else {
            None
        };
        let reserved = matches!(input, body::Input::Json(_, 65..));
        let body = decode(&input);
        // Дерево построено, исходные байты больше не нужны. Резерв сжимаем
        // до разобранного дерева и половины оценки: она оплачивает одно
        // вложенное дерево инструмента. Очередь сотрудника освобождаем:
        // его браузер не ждёт, пока идёт вызов.
        let mut paid = 0;
        if let (Some(lease), body::Input::Json(_, price), Input::Json(tree)) =
            (&mut memory, &input, &body)
        {
            paid = price / 2;
            lease.shrink((*price).min(body::footprint(tree).div_ceil(1024) + paid));
            lease.release_turn();
        }
        drop(input);
        let send = |mut r: JsonResponse| {
            if let Some(mark) = writing {
                r.headers.insert("x-writing", mark.into());
            }
            reply(r, head)
        };
        let (headers, addr) = (req.headers().clone(), ip.clone());
        let instructions = matches!(&body,Input::Json(v) if matches!(v["method"].as_str(),Some("initialize"|"server/discover")));
        let state = self
            .readers
            .read(move |db| {
                let a =
                    auth::authenticate(db, &headers, "/api/mcp", &addr, Route::ApiKey("crm:read"))?;
                let principal = match a.outcome {
                    Ok(p) => p,
                    // Живой personal отмечается до отказа keyRule или проверки вида.
                    Err(r) if r.status == 403 => {
                        let (_, key) = auth::key_rate(db, &headers, "", &addr, Route::SignedIn)?;
                        return Ok(match key {
                            Ok(Some(id)) => Ok((id, Err(r))),
                            _ => Err(r),
                        });
                    }
                    Err(r) => return Ok(Err(r)),
                };
                let Principal::Employee {
                    key_id: Some(id),
                    via: Some(auth::Via::Mcp),
                    user,
                } = &principal
                else {
                    return Ok(Err(auth::dead_key()));
                };
                let view = catalog.view(db, &principal, user, instructions)?;
                Ok(Ok((*id, Ok(view))))
            })
            .await;
        let (id, view) = match state {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => return send(e),
            Err(e) => return send(e.response()),
        };
        if writing.is_none()
            && let Err(e) = self.touch(id, req.headers()).await
        {
            return send(e);
        }
        let view = match view {
            Ok(v) => v,
            Err(e) => return send(e),
        };
        if req.method() != Method::POST {
            let mut r = error(405, "Адрес MCP принимает только POST");
            r.headers.insert("allow", "POST".into());
            return send(r);
        }
        let ctx = crate::mcp::Context {
            reserved,
            paid,
            front,
            headers: req.headers(),
            ip,
            catalog,
            calls: &gate.calls,
            view,
        };
        send(ctx.respond(body).await)
    }
}

#[tokio::test]
async fn body_boundary_and_odd_json() {
    for n in [MAX_JSON, MAX_JSON + 1] {
        let body = format!("{{\"v\":\"{}\"}}", "a".repeat(n - 8));
        let mut req = Request::post("/api/mcp")
            .header("content-type", "application/json")
            .header("content-length", n)
            .body(Body::from(body))
            .unwrap();
        assert_eq!(matches!(input(&mut req).await, Input::Large), n > MAX_JSON);
    }
    let read = async |raw: String| {
        let mut req = Request::post("/api/mcp")
            .header("content-type", "application/json")
            .header("content-length", raw.len())
            .body(Body::from(raw))
            .unwrap();
        input(&mut req).await
    };
    // Половинка суррогатной пары читается знаком замены, слишком глубокое тело — не JSON.
    let Input::Json(half) = read(r#"{"s":"\ud800"}"#.to_owned()).await else {
        panic!("тело не принято");
    };
    assert_eq!(half["s"], "\u{fffd}");
    let deep = format!("{{\"a\":{}0{}}}", "[".repeat(800), "]".repeat(800));
    assert!(matches!(read(deep).await, Input::Invalid));
}
