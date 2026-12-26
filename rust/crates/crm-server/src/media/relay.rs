//! Запрос к сервису записей и вложений.
//! Адрес проверяется при каждом запросе, имя резолвится, и соединение идёт ровно на
//! проверенный публичный адрес (hooks::resolve). Перенаправлений нет. Ответ идёт потоком
//! без буфера в памяти, больше 50 МБ — обрыв.
use super::send::{self, set};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, header::*},
    response::Response,
};
use hyper::{
    Request,
    body::{Bytes, Incoming},
    client::conn::http1,
};
use hyper_util::rt::TokioIo;
use std::{
    collections::HashMap,
    pin::Pin,
    sync::{LazyLock, Mutex},
    time::Duration,
};
use tokio::{net::TcpStream, sync::mpsc, time::timeout};
use tokio_rustls::{TlsConnector, rustls::pki_types::ServerName};

pub const MAX_BYTES: u64 = 50 * 1024 * 1024;
const STREAMS_PER_USER: usize = 2;
const STREAMS_TOTAL: usize = 20;
// Поток целиком: запись в 50 МБ на медленном канале идёт минуты, дольше не держим.
const STREAM: Duration = Duration::from_secs(600);
// OUTBOUND_TIMEOUT_MS: ожидание DNS и данных сервиса.
pub const OUTBOUND: Duration = Duration::from_millis(5000);
pub const RETRY_AFTER: &str = "5";
pub const UNAVAILABLE: &str = "Сервис не отдал файл";
pub const LATE: &str = "Сервис не ответил вовремя";

static TLS: LazyLock<Option<TlsConnector>> = LazyLock::new(crate::hooks::tls);

pub enum Refused {
    // Сервис или его DNS не ответили вовремя: 504.
    Late,
    // Любая другая ошибка до ответа сервиса: 502.
    Unavailable,
}

// --- пределы потоков ---

#[derive(Default)]
struct Streams {
    total: usize,
    by_user: HashMap<i64, usize>,
}
static STREAMS: LazyLock<Mutex<Streams>> = LazyLock::new(Mutex::default);

// Место потока: отпускается при любом конце ответа, в том числе при уходе браузера.
pub struct Slot(i64);
impl Drop for Slot {
    fn drop(&mut self) {
        let mut s = STREAMS.lock().unwrap();
        s.total -= 1;
        if let Some(n) = s.by_user.get_mut(&self.0) {
            *n -= 1;
            if *n == 0 {
                s.by_user.remove(&self.0);
            }
        }
    }
}

// takeStream: 2 потока у сотрудника (429) и 20 на всю CRM (503).
pub fn take(user: i64) -> Result<Slot, (u16, &'static str)> {
    let mut s = STREAMS.lock().unwrap();
    let mine = s.by_user.get(&user).copied().unwrap_or_default();
    if mine >= STREAMS_PER_USER {
        return Err((
            429,
            "Уже открыто два потока записи или файла: дождитесь конца или закройте лишний",
        ));
    }
    if s.total >= STREAMS_TOTAL {
        return Err((503, "Сервер занят выдачей записей и файлов, повторите"));
    }
    s.total += 1;
    *s.by_user.entry(user).or_default() += 1;
    Ok(Slot(user))
}

// --- запрос к сервису ---

// Range браузера: один диапазон байтов, остальное сервису не передаётся.
pub fn range_of(h: &HeaderMap) -> Option<String> {
    let value = h.get(RANGE)?.to_str().ok()?;
    let rest = value.strip_prefix("bytes=")?;
    let (a, b) = rest.split_once('-')?;
    let digits = |s: &str| s.len() <= 15 && s.bytes().all(|c| c.is_ascii_digit());
    (digits(a) && digits(b) && value != "bytes=-").then(|| value.to_owned())
}

pub struct Upstream {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: Incoming,
}

// GET к сервису по проверенному адресу, ответ — после заголовков.
pub async fn open(raw: &str, range: Option<&str>) -> Result<Upstream, Refused> {
    use Refused::*;
    if !crm_core::outbound::media_url(raw) {
        return Err(Unavailable);
    }
    let url = url::Url::parse(raw).map_err(|_| Unavailable)?;
    let host = url.host_str().unwrap_or_default().to_owned();
    let https = url.scheme() == "https";
    let port = url.port().unwrap_or(if https { 443 } else { 80 });
    let address = timeout(
        OUTBOUND,
        crate::hooks::resolve(&host, port, crm_core::outbound::media_host),
    )
    .await
    .map_err(|_| Late)?
    .map_err(|_| Unavailable)?;
    let authority = match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.clone(),
    };
    let path = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_owned(),
    };
    let mut request = Request::get(path)
        .header(HOST, authority)
        .header(USER_AGENT, "today-crm")
        .header(ACCEPT, "*/*")
        .header(ACCEPT_ENCODING, "identity");
    if let Some(range) = range {
        request = request.header(RANGE, range);
    }
    // Своё соединение на запрос, как agent: false в Node.
    let request = request
        .header(CONNECTION, "close")
        .body(String::new())
        .map_err(|_| Unavailable)?;
    // Без данных дольше предела до заголовков — 504.
    let stream = timeout(OUTBOUND, TcpStream::connect(address))
        .await
        .map_err(|_| Late)?
        .map_err(|_| Unavailable)?;
    let response = if https {
        let tls = TLS.as_ref().ok_or(Unavailable)?;
        let name = ServerName::try_from(host).map_err(|_| Unavailable)?;
        let socket = timeout(OUTBOUND, tls.connect(name, stream))
            .await
            .map_err(|_| Late)?
            .map_err(|_| Unavailable)?;
        exchange(socket, request).await?
    } else {
        exchange(stream, request).await?
    };
    let (parts, body) = response.into_parts();
    Ok(Upstream {
        status: parts.status.as_u16(),
        headers: parts.headers,
        body,
    })
}

async fn exchange<S>(
    socket: S,
    request: Request<String>,
) -> Result<hyper::Response<Incoming>, Refused>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = timeout(OUTBOUND, http1::handshake(TokioIo::new(socket)))
        .await
        .map_err(|_| Refused::Late)?
        .map_err(|_| Refused::Unavailable)?;
    tokio::spawn(connection);
    timeout(OUTBOUND, sender.send_request(request))
        .await
        .map_err(|_| Refused::Late)?
        .map_err(|_| Refused::Unavailable)
}

// Следующая часть тела сервиса: None — конец, Err — обрыв.
pub async fn chunk(body: &mut Incoming) -> Option<Result<Bytes, ()>> {
    loop {
        let frame =
            std::future::poll_fn(|cx| hyper::body::Body::poll_frame(Pin::new(&mut *body), cx))
                .await?;
        match frame {
            Ok(frame) => {
                if let Ok(data) = frame.into_data() {
                    return Some(Ok(data));
                }
            }
            Err(_) => return Some(Err(())),
        }
    }
}

fn number(v: Option<&HeaderValue>) -> Option<u64> {
    let s = v?.to_str().ok()?;
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().unwrap_or(u64::MAX))
}

// CONTENT_RANGE: «bytes a-b/всего» или со звёздочками.
fn content_range(v: &str) -> Option<Option<u64>> {
    let rest = v.strip_prefix("bytes ")?;
    let (span, total) = rest.split_once('/')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let span_ok = span == "*"
        || span
            .split_once('-')
            .is_some_and(|(a, b)| digits(a) && digits(b));
    if !span_ok {
        return None;
    }
    match total {
        "*" => Some(None),
        t if digits(t) => Some(Some(t.parse().unwrap_or(u64::MAX))),
        _ => None,
    }
}

// declaredTooBig: длина тела и полный размер из Content-Range. Number() в Node
// понимает и пробелы, и 1e9: такие длины разбирает тот же Number.
fn declared_too_big(h: &HeaderMap) -> bool {
    let length = h
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(crm_core::query::number);
    if length.is_some_and(|n| n.is_finite() && n > MAX_BYTES as f64) {
        return true;
    }
    h.get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(content_range)
        .flatten()
        .is_some_and(|total| total > MAX_BYTES)
}

// Тип и Content-Disposition по заголовкам ответа сервиса.
pub type Kind<'a> = Box<dyn FnOnce(&HeaderMap) -> (String, String) + Send + 'a>;

pub struct Relay<'a> {
    pub not_found: &'a str,
    pub kind: Kind<'a>,
}

// relay: поток от сервиса браузеру. Место потока уже занято вызывающим.
pub async fn relay(slot: Slot, raw: &str, req: &HeaderMap, head: bool, how: Relay<'_>) -> Response {
    let deadline = tokio::time::Instant::now() + STREAM;
    let base = send::base();
    let range = range_of(req);
    let opened = tokio::time::timeout_at(deadline, open(raw, range.as_deref())).await;
    let upstream = match opened {
        Ok(Ok(u)) => u,
        Ok(Err(Refused::Late)) => return send::fail(504, LATE, base, head),
        Ok(Err(Refused::Unavailable)) | Err(_) => {
            return send::fail(502, UNAVAILABLE, base, head);
        }
    };
    let status = upstream.status;
    if status == 404 || status == 410 {
        return send::fail(404, how.not_found, base, head);
    }
    if status == 416 {
        return send::fail(416, "Неверный диапазон", base, head);
    }
    // Перенаправление не выполняем: новый адрес не проверен.
    if status != 200 && status != 206 {
        return send::fail(502, UNAVAILABLE, base, head);
    }
    if declared_too_big(&upstream.headers) {
        return send::fail(502, "Файл больше 50 МБ", base, head);
    }
    let (ty, shown) = (how.kind)(&upstream.headers);
    let mut h = base;
    set(&mut h, CACHE_CONTROL, "no-store");
    set(&mut h, X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(
        &mut h,
        CONTENT_SECURITY_POLICY,
        "default-src 'none'; sandbox",
    );
    set(&mut h, CONTENT_TYPE, &send::content_type(&ty));
    set(&mut h, CONTENT_DISPOSITION, &shown);
    if let Some(length) = upstream.headers.get(CONTENT_LENGTH)
        && number(Some(length)).is_some()
    {
        h.insert(CONTENT_LENGTH, length.clone());
    }
    if status == 206
        && let Some(cr) = upstream.headers.get(CONTENT_RANGE)
        && cr.to_str().ok().and_then(content_range).is_some()
    {
        h.insert(CONTENT_RANGE, cr.clone());
    }
    if upstream
        .headers
        .get(ACCEPT_RANGES)
        .is_some_and(|v| v == "bytes")
    {
        h.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    }
    let mut res = Response::new(Body::empty());
    *res.status_mut() = axum::http::StatusCode::from_u16(status).unwrap();
    *res.headers_mut() = h;
    // HEAD: заголовков хватает, тело у сервиса не читаем. Без длины у сервиса
    // пустое тело неизвестной длины: иначе hyper допишет Content-Length: 0.
    if head {
        if !res.headers().contains_key(CONTENT_LENGTH) {
            *res.body_mut() =
                Body::from_stream(futures_util::stream::empty::<Result<Bytes, std::io::Error>>());
        }
        return res;
    }
    *res.body_mut() = pump(slot, upstream.body, deadline);
    res
}

// Насос держит место потока. Нет данных от сервиса или браузер не забирает часть
// дольше OUTBOUND, превышен размер или срок — обрыв ответа, как pipeline в Node:
// плеер на паузе не держит место, при продолжении он запросит остаток с Range.
fn pump(slot: Slot, mut body: Incoming, deadline: tokio::time::Instant) -> Body {
    let (tx, mut rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(1);
    tokio::spawn(async move {
        let _slot = slot;
        let cut = || std::io::Error::other("поток прерван");
        let work = async {
            let mut sent = 0u64;
            loop {
                // Браузер закрыл плеер, а сервис молчит: место отпускаем сразу, не через OUTBOUND.
                let read = tokio::select! {
                    read = timeout(OUTBOUND, chunk(&mut body)) => read,
                    () = tx.closed() => return,
                };
                let next = match read {
                    Ok(Some(Ok(data))) => data,
                    Ok(None) => return,
                    Ok(Some(Err(()))) | Err(_) => {
                        let _ = tx.send(Err(cut())).await;
                        return;
                    }
                };
                sent += next.len() as u64;
                if sent > MAX_BYTES {
                    let _ = tx.send(Err(cut())).await;
                    return;
                }
                match timeout(OUTBOUND, tx.send(Ok(next))).await {
                    Ok(Ok(())) => (),
                    _ => return,
                }
            }
        };
        if tokio::time::timeout_at(deadline, work).await.is_err() {
            let _ = tx.try_send(Err(cut()));
        }
    });
    Body::from_stream(futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_and_limits_follow_node() {
        let mut h = HeaderMap::new();
        for (value, ok) in [
            ("bytes=0-", true),
            ("bytes=-5", true),
            ("bytes=-", false),
            ("bytes=1-2,3-4", false),
            ("bytes= 1-2", false),
            ("items=1-2", false),
        ] {
            h.insert(RANGE, value.parse().unwrap());
            assert_eq!(range_of(&h).is_some(), ok, "{value}");
        }
        assert_eq!(content_range("bytes 0-9/100"), Some(Some(100)));
        assert_eq!(content_range("bytes */*"), Some(None));
        assert_eq!(content_range("bytes 0-9"), None);
        let mut h = HeaderMap::new();
        h.insert(CONTENT_LENGTH, "52428801".parse().unwrap());
        assert!(declared_too_big(&h));
        h.insert(CONTENT_LENGTH, "10".parse().unwrap());
        h.insert(CONTENT_RANGE, "bytes 0-9/52428801".parse().unwrap());
        assert!(declared_too_big(&h));
        let slots = [take(7), take(7)];
        assert!(slots.iter().all(Result::is_ok));
        assert_eq!(take(7).err().map(|e| e.0), Some(429));
        drop(slots);
        assert!(take(7).is_ok());
    }
}
