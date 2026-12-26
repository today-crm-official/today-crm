//! Вход: адрес клиента, порядок обработчиков и отметка записи. Дальше отвечает Native.
mod socket;
use crate::native::{Native, reply};
use axum::{
    Extension, Router,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::Response,
};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    server::graceful::GracefulShutdown,
};
pub(crate) use socket::Delivery;
use std::{io, net::SocketAddr, time::Duration};
use tokio::net::TcpListener;
use tower_service::Service;

const MAX_HEADERS: usize = 2000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Direct,
    Proxied(usize),
}

#[derive(Clone)]
pub struct Front {
    access: Access,
    native: Native,
}

impl Access {
    // Дальше адрес клиента читают только из X-Forwarded-For.
    fn client_address(self, headers: &mut HeaderMap, peer: SocketAddr) {
        const XFF: &str = "x-forwarded-for";
        if self != Access::Direct
            && headers
                .get_all(XFF)
                .iter()
                .any(|v| v.as_bytes().iter().any(|b| !matches!(b, b' ' | b',')))
        {
            // Цепочку написал доверенный прокси.
            return;
        }
        // Напрямую заголовок мог подделать сам клиент. insert убирает все дубли.
        headers.insert(XFF, peer.ip().to_string().parse().unwrap());
    }
}

async fn answer(
    State(front): State<Front>,
    Extension(peer): Extension<SocketAddr>,
    mut req: Request,
) -> Response {
    front.access.client_address(req.headers_mut(), peer);
    front.native.gate.ended.strip(req.headers_mut());
    let path = req.uri().path();
    if path == "/api/_load/bodies" && std::env::var("NODE_ENV").as_deref() == Ok("test") {
        return reply(crate::body::counters(), false);
    }
    let response = if matches!(path, "/api/mcp" | "/api/mcp/") {
        front.native.mcp(&front, &mut req, front.access).await
    } else {
        front.dispatch(&mut req).await
    };
    // Отказ часто готов раньше тела. Если закрыть соединение на полуслове, отправитель получит
    // обрыв вместо ответа, поэтому остаток дочитываем без буфера.
    if !hyper::body::Body::is_end_stream(req.body()) {
        tokio::spawn(crate::body::drain(std::mem::take(req.body_mut())));
    }
    response
}

impl Front {
    pub fn new(access: Access, native: Native) -> Self {
        Self { access, native }
    }

    // Запрос инструмента MCP к обычному маршруту: без внешнего адреса и заголовков прокси.
    pub(crate) async fn internal(&self, mut req: Request, reserved: bool, paid: usize) -> Response {
        req.extensions_mut()
            .insert(crate::body::Internal(reserved, paid));
        let response = self.dispatch(&mut req).await;
        trace_v4(&req);
        response
    }

    // Пока идёт запись потоком, этим заголовком отмечен каждый ответ /api.
    // Ждавший у ворот запрос сохраняет отметку, с которой пришёл.
    // Ключ проверяется до ворот, поэтому отказ «Ключ не действует» идёт без неё.
    async fn dispatch(&self, req: &mut Request) -> Response {
        let (path, h) = (req.uri().path(), req.headers());
        // Обработчик читает первый из двух заголовков, Caddy пропускает по любому: «Basic …» и «Bearer …» вместе
        // не значат ни входа по паролю, ни входа по ключу.
        if path.starts_with("/api") && crm_core::auth::many_authorization(h) {
            return reply(
                crm_core::auth::one_authorization(),
                req.method() == Method::HEAD,
            );
        }
        let keyed = h.contains_key(header::AUTHORIZATION);
        let mark = path
            .starts_with("/api/")
            .then(|| self.native.gate.mark())
            .flatten();
        let mut response = self.native.answer(req, self.access).await;
        if let Some(mark) = mark
            && !(keyed && response.status() == StatusCode::UNAUTHORIZED)
        {
            response
                .headers_mut()
                .entry("x-writing")
                .or_insert(HeaderValue::from_static(mark));
        }
        response
    }
}

pub async fn serve(
    listener: TcpListener,
    front: Front,
    connections: &GracefulShutdown,
) -> io::Result<()> {
    let app = Router::new().fallback(answer).with_state(front);
    let mut http = http1::Builder::new();
    // Срок приёма тела задаём отдельно. Выгрузка CSV и ожидание записи могут идти минутами.
    http.timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(90))
        .max_buf_size(32 * 1024)
        .preserve_header_case(true)
        .max_headers(MAX_HEADERS);
    loop {
        let (socket, peer) = match listener.accept().await {
            Ok(pair) => pair,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(e) => return Err(e),
        };
        let _ = socket.set_nodelay(true);
        let router = app.clone();
        let watch = socket::Watch::default();
        let writer = socket::Socket::new(socket, watch.clone());
        let service = service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
            req.extensions_mut().insert(peer);
            let head = req.method() == axum::http::Method::HEAD;
            let watch = watch.clone();
            let response = router.clone().call(req);
            async move {
                let mut res = response.await?;
                watch.start(res.extensions_mut().remove::<Delivery>());
                // axum добавляет пустому телу HEAD длину 0. На 204 и 304 Express снимает
                // длину представления, и подставлять вместо неё длину тела нельзя.
                if head
                    && matches!(
                        res.status(),
                        StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED
                    )
                    && res
                        .headers()
                        .get(header::CONTENT_LENGTH)
                        .is_some_and(|v| v == "0")
                {
                    res.headers_mut().remove(header::CONTENT_LENGTH);
                }
                Ok::<_, std::convert::Infallible>(res)
            }
        });
        tokio::spawn(connections.watch(http.serve_connection(TokioIo::new(writer), service)));
    }
}

// Сверка MCP сравнивает последовательность внутренних обращений с Node: метод и хеш адреса, без заголовков
// и текста поиска.
fn trace_v4(req: &Request) {
    use sha2::{Digest, Sha256};
    use std::{env, fs::OpenOptions, io::Write};
    if !req.uri().path().starts_with("/api/v4/") || env::var("NODE_ENV").as_deref() != Ok("test") {
        return;
    }
    let Some(mut file) = env::var_os("MCP_TRACE") else {
        return;
    };
    file.push(".v4");
    if let Ok(mut trace) = OpenOptions::new().append(true).open(file) {
        let url = req.uri().path_and_query().expect("Внутренний путь API");
        let line = format!("{} {:x}\n", req.method(), Sha256::digest(url.as_str()));
        let _ = trace.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests;
