//! Страница подключения Telegram живёт в коннекторе, браузер ходит на неё через CRM по адресу /telegram/.
//! Коннектору уходят метод, тело формы до 16 КБ, X-Telegram-View, тип тела
//! и одна кука сессии. Владельца и право на интеграции он проверяет сам, спрашивая CRM по этой куке.
use axum::{
    body::Body,
    extract::Request,
    http::{
        HeaderMap, HeaderValue, Method,
        header::{ALLOW, CACHE_CONTROL, CONTENT_TYPE, COOKIE, HOST, LOCATION, ORIGIN, REFERER},
    },
    response::Response,
};
use crm_core::{auth::JsonResponse, error};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use std::{env, time::Duration};
use tokio::{net::TcpStream, time::timeout};
use url::{Position, Url};

const FORM: usize = 16 * 1024;
// Страница с QR-кодом занимает десятки килобайт. Больший ответ коннектора — ошибка, а не страница.
const PAGE: usize = 4 << 20;
const FORM_WAIT: Duration = Duration::from_secs(30);
// Вход по коду и QR ждут ответа Telegram: дольше обычного запроса, но не бесконечно.
const WAIT: Duration = Duration::from_secs(90);

pub(crate) struct Portal {
    // host:port коннектора
    authority: String,
}

impl Portal {
    // Без адреса маршрута нет: облако ведёт /telegram/ своим прокси.
    pub fn from_env() -> Result<Option<Self>, String> {
        let raw = env::var("TODAY_CRM_TELEGRAM_URL")
            .or_else(|_| env::var("OPENCRM_TELEGRAM_URL"))
            .unwrap_or_default();
        if raw.is_empty() {
            return Ok(None);
        }
        Self::parse(&raw).map(Some).ok_or_else(|| {
            "TODAY_CRM_TELEGRAM_URL: адрес коннектора вида http://telegram:3087, без пути".into()
        })
    }

    fn parse(raw: &str) -> Option<Self> {
        let authority = raw.strip_prefix("http://")?;
        let (host, port) = authority.split_once(':')?;
        let named = !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'));
        let numbered = (1..=5).contains(&port.len()) && port.bytes().all(|b| b.is_ascii_digit());
        (named && numbered && port.parse::<u16>().is_ok()).then(|| Self {
            authority: authority.into(),
        })
    }

    // None — адрес не наш. Переход с /telegram на /telegram/ отвечает раздача файлов.
    pub async fn handle(&self, req: &mut Request) -> Option<Response> {
        let post = req.method() == Method::POST;
        // Маршруты Express не различают адрес с последней чертой и без неё.
        let ours = match req.uri().path() {
            "/telegram/" => true,
            "/telegram" => !matches!(*req.method(), Method::GET | Method::HEAD),
            _ => false,
        };
        // Остальные методы получают 405 от раздачи файлов.
        if !ours || !(post || req.method() == Method::GET) {
            return None;
        }
        let mut response = match self.page(req, post).await {
            Ok(page) => page,
            Err(refusal) => crate::native::reply(refusal, false),
        };
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
        response.headers_mut().remove(ALLOW);
        Some(response)
    }

    async fn page(&self, req: &mut Request, post: bool) -> Result<Response, JsonResponse> {
        let h = req.headers();
        if post && !same_site(h) {
            return Err(error(403, "Запрос не со страницы этой CRM"));
        }
        let mut out = Request::builder()
            .method(req.method())
            .uri("/telegram/crm/")
            .header(HOST, &self.authority);
        if let Some(cookie) = session(h) {
            out = out.header(COOKIE, format!("today_session={cookie}"));
        }
        if let Some(view) = h.get("x-telegram-view").filter(|v| !v.is_empty()) {
            out = out.header("x-telegram-view", view);
        }
        if post && let Some(kind) = h.get(CONTENT_TYPE).filter(|v| !v.is_empty()) {
            out = out.header(CONTENT_TYPE, kind);
        }
        let body = if post {
            form(req).await?
        } else {
            axum::body::Bytes::new()
        };
        let silent = |_| {
            error(
                502,
                "Коннектор Telegram не отвечает. Проверьте контейнер telegram.",
            )
        };
        let out = out.body(Body::from(body)).map_err(|_| silent(()))?;
        let answer = timeout(WAIT, self.exchange(out)).await;
        let (parts, page) = answer.ok().flatten().ok_or_else(|| silent(()))?;
        // Заголовки безопасности у страницы те же, что у остальных ответов CRM.
        let mut response = crate::native::reply(JsonResponse::new(200, String::new()), true);
        *response.status_mut() = parts.status;
        let headers = response.headers_mut();
        for name in ["etag", "content-length", "content-type"] {
            headers.remove(name);
        }
        if let Some(kind) = parts.headers.get(CONTENT_TYPE) {
            headers.insert(CONTENT_TYPE, kind.clone());
        }
        if let Some(to) = parts.headers.get(LOCATION) {
            // Переходы коннектора — только внутри CRM: на /settings#telegram.
            let inside = to.as_bytes().starts_with(b"/") && !to.as_bytes().starts_with(b"//");
            let to = if inside {
                to.clone()
            } else {
                HeaderValue::from_static("/")
            };
            headers.insert(LOCATION, to);
        }
        *response.body_mut() = Body::from(page);
        Ok(response)
    }

    async fn exchange(
        &self,
        req: Request,
    ) -> Option<(axum::http::response::Parts, axum::body::Bytes)> {
        let stream = TcpStream::connect(&self.authority).await.ok()?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.ok()?;
        tokio::spawn(connection);
        let (parts, body) = sender.send_request(req).await.ok()?.into_parts();
        let page = axum::body::to_bytes(Body::new(body), PAGE).await.ok()?;
        Some((parts, page))
    }
}

async fn form(req: &mut Request) -> Result<axum::body::Bytes, JsonResponse> {
    let unread = |status| error(status, "Не удалось прочитать форму.");
    let declared = req
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
    // Тело остаётся в запросе: его дочитает общий путь после ответа.
    if declared.is_some_and(|n| n > FORM) {
        return Err(unread(413));
    }
    let body = std::mem::take(req.body_mut());
    match timeout(FORM_WAIT, axum::body::to_bytes(body, FORM)).await {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(_)) => Err(unread(if declared.is_none() { 413 } else { 400 })),
        Err(_) => Err(unread(408)),
    }
}

// Коннектор Origin не сверяет: адреса, по которому открывают CRM, он не знает.
fn same_site(h: &HeaderMap) -> bool {
    if h.get("sec-fetch-site")
        .is_some_and(|v| v == "cross-site" || v == "same-site")
    {
        return false;
    }
    let address = [ORIGIN, REFERER]
        .into_iter()
        .filter_map(|name| h.get(name)?.to_str().ok())
        .find(|v| !v.is_empty());
    let Some(url) = address.and_then(|v| Url::parse(v).ok()) else {
        return false;
    };
    let host = &url[Position::BeforeHost..Position::AfterPort];
    h.get(HOST).is_some_and(|h| h == host)
}

fn session(h: &HeaderMap) -> Option<&str> {
    h.get_all(COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|part| part.trim_start().strip_prefix("today_session="))
        .find(|v| {
            v.len() == 64
                && v.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

#[test]
fn connector_address_has_no_path_or_tls() {
    for good in ["http://telegram:3087", "http://10.0.0.1:80"] {
        assert!(Portal::parse(good).is_some(), "{good}");
    }
    for bad in [
        "https://telegram:3087",
        "http://telegram:3087/",
        "http://telegram",
        "http://u:p@telegram:3087",
        "http://Telegram:3087",
        "http://telegram:99999",
        "telegram:3087",
    ] {
        assert!(Portal::parse(bad).is_none(), "{bad}");
    }
}
