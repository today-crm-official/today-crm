use super::*;
use axum::{body::Bytes, http::header};
use futures_util::StreamExt;
use std::sync::LazyLock;
use tokio::sync::Semaphore;
use tokio::time::{Duration, Instant, sleep, timeout_at};

static CONNECTIONS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(16));
const DEADLINE: &str = "Запрос занял слишком много времени";
const PAGE: &str = "CRM не ответила на запрос за 60 секунд";
const UNAVAILABLE: &str = "CRM не ответила, попробуйте ещё раз";
struct Answer {
    status: u16,
    text: String,
    retry: Option<u64>,
}

impl Answer {
    fn json(&self) -> Result<Value> {
        if self.status == 204 || self.text.is_empty() {
            return Ok(Value::Null);
        }
        // Не выдаём оборванную страницу за конец списка. Само тело может
        // содержать данные клиента, поэтому не включаем его в диагностику.
        serde_json::from_str(&self.text).map_err(|e| {
            if e.is_eof() {
                "Unexpected end of JSON input".into()
            } else {
                "CRM вернула некорректный JSON".into()
            }
        })
    }
}

// Ответ CRM в тестах инструментов: запрос не доходит до маршрутов.
#[cfg(test)]
pub(super) type Stub = Box<
    dyn Fn(Request) -> futures_util::future::BoxFuture<'static, axum::response::Response>
        + Send
        + Sync,
>;

pub(super) struct Io<'a> {
    pub ctx: &'a Context<'a>,
    pub tool: &'a catalog::Tool,
    deadline: Instant,
    #[cfg(test)]
    pub stub: Option<Stub>,
}
fn matches_route(template: &str, method: &str, path: &str) -> bool {
    let Some((verb, pattern)) = template.split_once(' ') else {
        return false;
    };
    let mut parts = path.split('/');
    method == verb
        && pattern.split('/').all(|segment| {
            parts.next().is_some_and(|s| {
                if segment == ":id" {
                    !s.is_empty()
                        && s.bytes()
                            .all(|c| c.is_ascii_digit() || matches!(c, b'-' | b'+' | b'e' | b'.'))
                        && s != "."
                        && s != ".."
                } else {
                    s == segment
                }
            })
        })
        && parts.next().is_none()
}
impl<'a> Io<'a> {
    pub fn new(ctx: &'a Context<'a>, tool: &'a catalog::Tool) -> Self {
        Self {
            ctx,
            tool,
            deadline: Instant::now() + Duration::from_secs(120),
            #[cfg(test)]
            stub: None,
        }
    }
    async fn send(&self, req: Request) -> axum::response::Response {
        #[cfg(test)]
        if let Some(stub) = &self.stub {
            return stub(req).await;
        }
        self.ctx
            .front
            .internal(req, self.ctx.reserved, self.ctx.paid)
            .await
    }
    async fn attempt(&self, method: &str, path: &str, payload: Option<&Bytes>) -> Result<Answer> {
        let _slot = CONNECTIONS.acquire().await.unwrap();
        // Не клонируем внешние заголовки: Cookie, Host и метки диагностики
        // не должны менять пользователя и адрес внутреннего запроса.
        let mut auth = self.ctx.headers[header::AUTHORIZATION].clone();
        auth.set_sensitive(true);
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, auth)
            .header(header::ACCEPT, "application/json")
            .header("x-forwarded-for", &self.ctx.ip);
        if let Some(body) = payload {
            builder = builder
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_LENGTH, body.len());
        }
        let req = builder
            .body(Body::from(payload.cloned().unwrap_or_default()))
            .map_err(|_| UNAVAILABLE)?;
        let response = self.send(req).await;
        let status = response.status().as_u16();
        let retry = response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .filter(|s| s.bytes().all(|c| c.is_ascii_digit()))
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&n| n <= 30 && matches!(status, 429 | 503));
        if status == 502 {
            eprintln!(
                "MCP: внутренний запрос {method} {}: нет ответа",
                path.split('?').next().unwrap_or_default()
            );
            return Err(UNAVAILABLE.into());
        }
        let mut bytes = Vec::new();
        let mut stream = response.into_body().into_data_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| UNAVAILABLE)?;
            if bytes.len() + chunk.len() > 16 * 1024 * 1024 {
                return Err("ответ CRM больше 16 МБ: сузьте запрос".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(Answer {
            status,
            text: String::from_utf8_lossy(&bytes).into_owned(),
            retry,
        })
    }
    async fn request(&self, method: &str, path: &str, body: Option<Value>) -> Result<Answer> {
        let pathname = path.split('?').next().unwrap_or_default();
        if !matches!(method, "GET" | "POST" | "PATCH")
            || !pathname.starts_with("/api/")
            || pathname.starts_with("/api/mcp")
            || !self
                .tool
                .routes
                .iter()
                .any(|r| matches_route(r, method, pathname))
        {
            return Err(format!(
                "запрос {method} {pathname} не входит в инструмент {}",
                self.tool.name()
            ));
        }
        // Повторы отправляют те же байты, дерево после сериализации не нужно.
        let payload = body.map(|v| Bytes::from(crm_core::json_bytes(v)));
        let mut attempt = 0;
        loop {
            let end = self.deadline.min(Instant::now() + Duration::from_secs(60));
            if end <= Instant::now() {
                return Err(DEADLINE.into());
            }
            let res = timeout_at(end, self.attempt(method, path, payload.as_ref()))
                .await
                .map_err(|_| if end == self.deadline { DEADLINE } else { PAGE })??;
            let Some(seconds) = res.retry.filter(|_| attempt < 5) else {
                return Ok(res);
            };
            timeout_at(self.deadline, sleep(Duration::from_secs(seconds)))
                .await
                .map_err(|_| DEADLINE)?;
            attempt += 1;
        }
    }
    pub async fn call(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        let res = self.request(method, path, body).await?;
        let import = path.starts_with("/api/import/");
        let status = res.status;
        if (200..300).contains(&status) {
            // importCall в Node отдельно допускает ответ без JSON.
            return if import {
                Ok(res.json().unwrap_or_default())
            } else {
                res.json()
            };
        }
        let cut = cut(&res.text);
        let parsed: Value = if import {
            serde_json::from_str(&res.text).unwrap_or_default()
        } else {
            serde_json::from_str(&cut).unwrap_or_default()
        };
        let msg = parsed["error"].as_str().unwrap_or(&cut);
        Err(match status {
            401 => format!("Ключ не действует: {msg}"),
            403 if import && method == "GET" && path.ends_with("/help") => {
                format!("today CRM ответила 403: {cut}")
            }
            403 => format!("Нет прав: {msg}"),
            409 if import && parsed["problems"].is_array() => {
                let mut detail = json!({});
                for key in ["status", "problems", "problems_total", "warnings"] {
                    if let Some(v) = parsed.get(key) {
                        detail[key] = v.clone();
                    }
                }
                format!("{msg}\n{}", stringify(&detail))
            }
            _ if import => msg.to_owned(),
            404 => "Не найдено или нет доступа".into(),
            _ => format!("today CRM ответила {status}: {msg}"),
        })
    }
    async fn page(&self, path: &str, q: &query::Query) -> Result<(Value, usize)> {
        let res = self
            .request("GET", &format!("/api/v4{path}{}", q.suffix()), None)
            .await?;
        if !(200..300).contains(&res.status) {
            if res.status == 404 && self.tool.name() == "list_communications" {
                return Err("Не найдено или нет доступа".into());
            }
            return Err(format!(
                "today CRM ответила {}: {}",
                res.status,
                cut(&res.text)
            ));
        }
        Ok((res.json()?, res.text.len()))
    }
    pub async fn get(&self, path: &str, q: &query::Query) -> Result<Value> {
        Ok(self.page(path, q).await?.0)
    }
    pub async fn collect(
        &self,
        path: &str,
        mut q: query::Query,
        key: &str,
        all: bool,
    ) -> Result<Value> {
        if !all {
            return self.get(path, &q).await;
        }
        let _slot = self
            .ctx
            .calls
            .enter(0)
            .ok_or("Подождите: CRM уже собирает много данных, попробуйте через минуту")?;
        q.start_pages(path);
        let mut items = Vec::new();
        let mut bytes = 0;
        let mut note = None;
        for n in 1..=201 {
            if n > 200 {
                note=Some("забрано 200 страниц, записей больше: сузьте фильтр или считайте через aggregate".to_string());
                break;
            }
            q.page(n);
            let stop = |why: &str| {
                format!(
                    "забрано страниц: {}, {why}: записей больше, сузьте фильтр или считайте через aggregate",
                    n - 1
                )
            };
            let (mut data, size) = match self.page(path, &q).await {
                Ok(v) => v,
                Err(e) if n > 1 && matches!(e.as_str(), DEADLINE | PAGE) => {
                    note = Some(if e == DEADLINE {
                        stop("время вызова вышло")
                    } else {
                        stop(&format!("страница {n} не ответила за 60 с"))
                    });
                    break;
                }
                Err(e) => return Err(e),
            };
            bytes += size;
            if bytes > 4 * 1024 * 1024 {
                note = Some(stop("дальше ответ больше 4 МБ"));
                break;
            }
            if let Some(list) = data
                .get_mut("_embedded")
                .and_then(|e| e.get_mut(key))
                .and_then(Value::as_array_mut)
            {
                items.append(list);
            }
            if data["_links"].get("next").is_none() {
                break;
            }
        }
        let mut out = json!({"_total_items":items.len()});
        if let Some(note) = note {
            out["_truncated"] = json!(true);
            out["_note"] = Value::String(note);
        }
        out["_embedded"] = Value::Object(
            [(key.to_owned(), Value::Array(items))]
                .into_iter()
                .collect(),
        );
        Ok(out)
    }
}
fn cut(text: &str) -> String {
    String::from_utf8_lossy(&text.as_bytes()[..text.len().min(300)]).into_owned()
}

#[test]
fn route_is_bound_to_tool_and_method() {
    for path in [
        "/api/deals/..",
        "/api/deals/%2e",
        "/api/deals/1/notes",
        "/api/mcp",
        "/api/users/1",
        "https://example.test/",
    ] {
        assert!(!matches_route("PATCH /api/deals/:id", "PATCH", path));
    }
    assert!(matches_route(
        "PATCH /api/deals/:id",
        "PATCH",
        "/api/deals/1"
    ));
    assert!(!matches_route(
        "PATCH /api/deals/:id",
        "POST",
        "/api/deals/1"
    ));
}
