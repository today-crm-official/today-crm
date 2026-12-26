//! Запросы переезда наружу. Без прокси соединение идёт прямо к
//! источнику, а для файлов — ровно на проверенный публичный адрес. В облаке наружу смотрит только
//! прокси: он сам разрешает имя и отбрасывает частные адреса, сюда доходит готовый туннель, и TLS
//! проверяет сертификат уже источника. Переходов здесь нет: их разбирает клиент.
use super::error::{Cancel, Error, Stop, code};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Uri, header};
use hyper::{
    Request,
    body::{Bytes, Incoming},
};
use hyper_util::{
    client::legacy::{
        Client,
        connect::{Connected, Connection},
    },
    rt::{TokioExecutor, TokioIo},
};
use serde::Deserialize;
use std::{
    env, fmt, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::{Arc, LazyLock, Mutex, PoisonError},
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::{
    TlsConnector,
    rustls::{
        ClientConfig, RootCertStore,
        pki_types::{CertificateDer, ServerName, pem::PemObject},
    },
};
use url::Url;

// Предел соединения у fetch в Node. Срок всего запроса задаёт клиент.
const CONNECT: Duration = Duration::from_secs(10);
// Прокси отвечает на CONNECT, только когда сам соединился с источником.
const TUNNEL: Duration = Duration::from_secs(30);
const PROXY_HEAD: usize = 8192;

// --- частные сети ---

/// Адрес в частной, служебной или широковещательной сети.
pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => private_v4(ip),
        IpAddr::V6(ip) => private_v6(ip),
    }
}
fn private_v4(ip: Ipv4Addr) -> bool {
    let n = u32::from(ip);
    [
        ([0, 0, 0, 0], 8),
        ([10, 0, 0, 0], 8),
        ([100, 64, 0, 0], 10),
        ([127, 0, 0, 0], 8),
        ([169, 254, 0, 0], 16),
        ([172, 16, 0, 0], 12),
        ([192, 168, 0, 0], 16),
        ([224, 0, 0, 0], 4),
        ([240, 0, 0, 0], 4),
    ]
    .into_iter()
    .any(|(base, bits)| (n ^ u32::from_be_bytes(base)) >> (32 - bits) == 0)
}
fn private_v6(ip: Ipv6Addr) -> bool {
    let h = ip.segments();
    let tail = Ipv4Addr::from((u32::from(h[6]) << 16) | u32::from(h[7]));
    let zeros = |n: usize| h[..n].iter().all(|x| *x == 0);
    // ::, ::1, ::a.b.c.d, ::ffff:a.b.c.d и NAT64 (64:ff9b::/96) несут внутри адрес IPv4
    if zeros(6)
        || (zeros(5) && h[5] == 0xffff)
        || (h[0] == 0x64 && h[1] == 0xff9b && h[2..6].iter().all(|x| *x == 0))
    {
        return private_v4(tail);
    }
    h[0] & 0xfe00 == 0xfc00 || h[0] & 0xffc0 == 0xfe80 || h[0] & 0xff00 == 0xff00
}

// --- крючок тестов ---

/// Тесты переезда подставляют свой сервер вместо источника. Переменная читается
/// только при NODE_ENV=test, а адрес — только петля этой машины: боевой сервер ни токен, ни запрос
/// по ней никуда не отправит.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct Test {
    /// Сервер без TLS вместо любого узла источника; имя узла остаётся в заголовке Host.
    origin: Option<SocketAddr>,
    /// Свой корневой сертификат (PEM) для источника за прокси.
    ca: Option<String>,
    /// Узлы, чьё имя ведёт во внутреннюю сеть, и узлы без адреса.
    private: Vec<String>,
    missing: Vec<String>,
    /// Паузы не ждать, а прибавлять к часам: видно, сколько клиент ждал бы.
    skip_pauses: bool,
}
impl Test {
    fn load() -> Self {
        if env::var("NODE_ENV").as_deref() != Ok("test") {
            return Self::default();
        }
        let test: Self = env::var("MIGRATION_TEST_NET")
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        if test.origin.is_some_and(|at| !at.ip().is_loopback()) {
            return Self::default();
        }
        test
    }
}

/// Прокси облака; None — прямые соединения.
pub fn proxy_url() -> Option<String> {
    env::var("TODAY_CRM_EGRESS_PROXY")
        .ok()
        .filter(|raw| !raw.is_empty())
}
// Прокси задаёт администратор: адрес с путём, паролем или https — ошибка настройки, а не повод идти в обход.
fn proxy_address(raw: &str) -> Option<(String, u16)> {
    let url = Url::parse(raw).ok()?;
    let plain = url.scheme() == "http"
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none();
    let host = url.host_str()?.trim_matches(['[', ']']).to_owned();
    plain.then_some((host, url.port().unwrap_or(80)))
}

// --- соединение ---

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}
struct Wire(Box<dyn Stream>);
impl AsyncRead for Wire {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}
impl AsyncWrite for Wire {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}
impl Connection for Wire {
    fn connected(&self) -> Connected {
        Connected::new()
    }
}

/// Почему нет ответа.
#[derive(Debug, Clone, PartialEq)]
pub enum Miss {
    Proxy(Option<u16>),
    /// Имя узла не нашлось.
    Unknown,
    /// Имя узла ведёт во внутреннюю сеть.
    Private,
    /// Связи нет: только код, текст ошибки мог бы нести адрес.
    Lost(String),
    Stopped(Stop),
}
impl fmt::Display for Miss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Miss {}
fn lost(error: &io::Error) -> Miss {
    Miss::Lost(code(error))
}

struct Route {
    proxy: Option<Option<(String, u16)>>,
    test: Test,
    tls: Option<TlsConnector>,
}
impl Route {
    async fn open(&self, host: &str, port: u16, public: bool) -> Result<Wire, Miss> {
        if let Some(proxy) = &self.proxy {
            let (at, proxy_port) = proxy.as_ref().ok_or(Miss::Proxy(None))?;
            // Любая неудача до туннеля — беда прокси: повторять запрос к источнику без толку.
            let socket = timeout(TUNNEL, tunnel(at, *proxy_port, host))
                .await
                .map_err(|_| Miss::Proxy(None))??;
            return self.secure(host, socket).await;
        }
        if public && self.test.private.iter().any(|h| h == host) {
            return Err(Miss::Private);
        }
        if self.test.missing.iter().any(|h| h == host) {
            return Err(Miss::Unknown);
        }
        if let Some(origin) = self.test.origin {
            let socket = TcpStream::connect(origin).await.map_err(|e| lost(&e))?;
            return Ok(Wire(Box::new(socket)));
        }
        let mut found = tokio::net::lookup_host((host, port))
            .await
            .map_err(|_| Miss::Unknown)?
            .collect::<Vec<_>>();
        if found.is_empty() {
            return Err(Miss::Unknown);
        }
        if public && found.iter().any(|a| is_private(a.ip())) {
            return Err(Miss::Private);
        }
        // В контейнере IPv6 часто нет: сначала IPv4. Соединение идёт на проверенный адрес,
        // второй раз имя не разрешается.
        found.sort_by_key(SocketAddr::is_ipv6);
        let mut last = Miss::Lost("ETIMEDOUT".into());
        for address in found {
            match timeout(CONNECT, TcpStream::connect(address)).await {
                Ok(Ok(socket)) => {
                    let _ = socket.set_nodelay(true);
                    return self.secure(host, socket).await;
                }
                Ok(Err(error)) => last = lost(&error),
                Err(_) => (),
            }
        }
        Err(last)
    }

    async fn secure(&self, host: &str, socket: TcpStream) -> Result<Wire, Miss> {
        let name = ServerName::try_from(host.to_owned()).map_err(|_| Miss::Unknown)?;
        let tls = self.tls.as_ref().ok_or(Miss::Lost("TLS".into()))?;
        let socket = timeout(CONNECT, tls.connect(name, socket))
            .await
            .map_err(|_| Miss::Lost("ETIMEDOUT".into()))?
            .map_err(|e| match e.raw_os_error() {
                Some(_) => lost(&e),
                None => Miss::Lost("TLS".into()),
            })?;
        Ok(Wire(Box::new(socket)))
    }
}

async fn tunnel(at: &str, port: u16, host: &str) -> Result<TcpStream, Miss> {
    let down = |_| Miss::Proxy(None);
    let mut socket = TcpStream::connect((at, port)).await.map_err(down)?;
    let ask =
        format!("CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\nConnection: close\r\n\r\n");
    socket.write_all(ask.as_bytes()).await.map_err(down)?;
    let mut head = Vec::with_capacity(256);
    let mut part = [0; 1024];
    let end = loop {
        let n = socket.read(&mut part).await.map_err(down)?;
        if n == 0 || head.len() + n > PROXY_HEAD {
            return Err(Miss::Proxy(None));
        }
        head.extend(&part[..n]);
        if let Some(at) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let status = std::str::from_utf8(&head[..end])
        .ok()
        .and_then(|text| text.split(' ').nth(1))
        .and_then(|text| text.trim().parse::<u16>().ok());
    // Байты вслед за ответом прокси прислал не источник: он до ClientHello молчит.
    if status != Some(200) || head.len() > end {
        return Err(Miss::Proxy(status));
    }
    Ok(socket)
}

fn tls(ca: Option<&str>) -> Option<TlsConnector> {
    let mut roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(path) = ca {
        roots.add(CertificateDer::from_pem_file(path).ok()?).ok()?;
    }
    let config = ClientConfig::builder_with_provider(
        tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().into(),
    )
    .with_safe_default_protocol_versions()
    .ok()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Some(TlsConnector::from(Arc::new(config)))
}

#[derive(Clone)]
struct Dial {
    route: Arc<Route>,
    // Только публичные адреса: ссылка на файл приходит из ответа источника.
    public: bool,
}
impl tower_service::Service<Uri> for Dial {
    type Response = TokioIo<Wire>;
    type Error = Miss;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Miss>> + Send>>;
    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Miss>> {
        Poll::Ready(Ok(()))
    }
    fn call(&mut self, uri: Uri) -> Self::Future {
        let dial = self.clone();
        Box::pin(async move {
            let host = uri.host().unwrap_or_default();
            // Клиенты пускают только https без порта; прокси открывает только 443.
            if uri.scheme_str() != Some("https") || uri.port().is_some() {
                return Err(Miss::Unknown);
            }
            dial.route
                .open(host, 443, dial.public)
                .await
                .map(TokioIo::new)
        })
    }
}

// --- часы и паузы ---

/// Часы очереди запросов. В тестах паузы не ждут, а складываются: видно их порядок и длину,
/// а прогон не длится часами.
pub struct Pace {
    skipped: Option<Mutex<(f64, Vec<f64>)>>,
}
impl Pace {
    /// Миллисекунды от общей точки: очередь Битрикс24 одна на все клиенты портала.
    pub fn now(&self) -> f64 {
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        match &self.skipped {
            Some(skipped) => skipped.lock().unwrap_or_else(PoisonError::into_inner).0,
            None => START.elapsed().as_secs_f64() * 1000.,
        }
    }
    pub async fn sleep(&self, ms: f64, cancel: &Cancel) -> Result<(), Error> {
        cancel.check()?;
        if let Some(skipped) = &self.skipped {
            let mut skipped = skipped.lock().unwrap_or_else(PoisonError::into_inner);
            skipped.0 += ms;
            skipped.1.push(ms);
            return Ok(());
        }
        cancel
            .guard(tokio::time::sleep(Duration::from_secs_f64(ms / 1000.)))
            .await
    }
    /// Пропущенные паузы: по ним тесты видят, сколько клиент ждал бы.
    #[cfg(test)]
    pub fn skipped(&self) -> Vec<f64> {
        self.skipped.as_ref().map_or_else(Vec::new, |s| {
            s.lock().unwrap_or_else(PoisonError::into_inner).1.clone()
        })
    }
}

// --- запрос ---

/// Сеть одного клиента источника: соединения с API переиспользуются, через прокси — по одному на
/// запрос, как в Node.
pub struct Net {
    api: Client<Dial, String>,
    files: Client<Dial, String>,
    pub pace: Pace,
}
impl Default for Net {
    fn default() -> Self {
        Self::with(&Test::load(), proxy_url())
    }
}
impl Net {
    fn with(test: &Test, proxy: Option<String>) -> Self {
        let route = Arc::new(Route {
            tls: tls(test.ca.as_deref()),
            proxy: proxy.as_deref().map(proxy_address),
            test: test.clone(),
        });
        let client = |public| {
            Client::builder(TokioExecutor::new())
                .pool_max_idle_per_host(usize::from(proxy.is_none()))
                .build(Dial {
                    route: route.clone(),
                    public,
                })
        };
        Self {
            api: client(false),
            files: client(true),
            pace: Pace {
                skipped: test.skip_pauses.then(Mutex::default),
            },
        }
    }
}

pub struct Ask<'a> {
    pub url: &'a Url,
    pub method: Method,
    pub headers: Vec<(HeaderName, HeaderValue)>,
    pub body: String,
    /// Файл: адрес узла проверяется перед соединением.
    pub file: bool,
    /// Срок запроса вместе с чтением тела.
    pub limit: Duration,
}

impl Net {
    pub async fn send(&self, ask: Ask<'_>, cancel: &Cancel) -> Result<Reply, Miss> {
        let until = Instant::now() + ask.limit;
        let mut request = Request::builder()
            .method(ask.method)
            .uri(ask.url.as_str())
            .header(header::USER_AGENT, "today-crm")
            // Распаковки здесь нет, поэтому сжатый ответ не просим.
            .header(header::ACCEPT_ENCODING, "identity");
        for (name, value) in ask.headers {
            request = request.header(name, value);
        }
        let request = request
            .body(ask.body)
            .map_err(|_| Miss::Lost("ERR_INVALID_URL".into()))?;
        let client = if ask.file { &self.files } else { &self.api };
        let sent = tokio::time::timeout_at(until.into(), client.request(request));
        let answer = match cancel.guard(sent).await {
            Err(Error::Stopped(stop)) => return Err(Miss::Stopped(stop)),
            Err(_) | Ok(Err(_)) => return Err(Miss::Lost("TimeoutError".into())),
            Ok(Ok(answer)) => answer.map_err(|error| cause(&error))?,
        };
        let (parts, body) = answer.into_parts();
        Ok(Reply {
            status: parts.status.as_u16(),
            headers: parts.headers,
            body,
            until,
        })
    }
}

// Причина лежит в цепочке источников ошибки: своя (Miss), системная или обрыв соединения.
fn cause(error: &(dyn std::error::Error + 'static)) -> Miss {
    let mut at = Some(error);
    while let Some(error) = at {
        if let Some(miss) = error.downcast_ref::<Miss>() {
            return miss.clone();
        }
        if let Some(error) = error.downcast_ref::<io::Error>() {
            return lost(error);
        }
        at = error.source();
    }
    Miss::Lost("ECONNRESET".into())
}

pub struct Reply {
    pub status: u16,
    headers: HeaderMap,
    body: Incoming,
    until: Instant,
}
/// Обрыв тела: Lost повторяется вместе с запросом.
pub enum Broken {
    Lost(String),
    Failed(Error),
}
impl From<Error> for Broken {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}
impl Reply {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    /// Заголовок, байты — как Latin-1 (так их отдаёт fetch).
    pub fn header(&self, name: HeaderName) -> Option<String> {
        let value = self.headers.get(name)?.as_bytes();
        Some(value.iter().map(|b| char::from(*b)).collect())
    }
    pub fn location(&self) -> Option<String> {
        self.header(header::LOCATION).filter(|s| !s.is_empty())
    }
    pub fn length(&self) -> Option<u64> {
        self.header(header::CONTENT_LENGTH)?.trim().parse().ok()
    }
    /// Следующая часть тела, None — конец.
    pub async fn chunk(&mut self, cancel: &Cancel) -> Result<Option<Bytes>, Broken> {
        loop {
            let frame = std::future::poll_fn(|cx| {
                hyper::body::Body::poll_frame(Pin::new(&mut self.body), cx)
            });
            let frame = tokio::time::timeout_at(self.until.into(), frame);
            match cancel.guard(frame).await? {
                Err(_) => return Err(Broken::Lost("TimeoutError".into())),
                Ok(None) => return Ok(None),
                Ok(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        return Ok(Some(data));
                    }
                }
                Ok(Some(Err(error))) => {
                    return Err(Broken::Lost(match cause(&error) {
                        Miss::Lost(code) => code,
                        _ => "ECONNRESET".into(),
                    }));
                }
            }
        }
    }
    /// Тело целиком. Второе значение — ложь, если оно длиннее limit и обрезано.
    pub async fn bytes(
        &mut self,
        limit: usize,
        cancel: &Cancel,
    ) -> Result<(Vec<u8>, bool), Broken> {
        let mut out = Vec::new();
        while let Some(part) = self.chunk(cancel).await? {
            out.extend(&part);
            if out.len() > limit {
                return Ok((out, false));
            }
        }
        Ok((out, true))
    }
}

/// Источник на петле этой машины: клиент ходит к нему настоящими запросами, ответы — по сценарию.
#[cfg(test)]
pub mod fake {
    use super::*;
    use std::collections::VecDeque;
    use tokio::net::TcpListener;

    /// Запрос клиента; адрес — тот, что он просил, а не петля.
    #[derive(Clone, Debug)]
    pub struct Seen {
        pub method: String,
        pub url: String,
        pub auth: Option<String>,
        pub body: String,
    }
    type Check = Box<dyn Fn() -> bool + Send>;
    pub struct Answer {
        status: u16,
        headers: Vec<(&'static str, String)>,
        body: Vec<u8>,
        // Обещанная длина; больше тела — обрыв посреди ответа.
        length: usize,
        // Остальное тело — после того, как условие сбудется.
        rest: Option<(Check, Vec<u8>)>,
        endless: bool,
    }
    impl Answer {
        pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
            let body = body.into();
            Self {
                status,
                headers: vec![],
                length: body.len(),
                body,
                rest: None,
                endless: false,
            }
        }
        pub fn json(body: &serde_json::Value) -> Self {
            Self::new(200, body.to_string())
        }
        pub fn to(location: &str) -> Self {
            Self::new(302, "").with("location", location)
        }
        pub fn with(mut self, name: &'static str, value: &str) -> Self {
            self.headers.push((name, value.to_owned()));
            self
        }
        pub fn promising(mut self, length: usize) -> Self {
            self.length = length;
            self
        }
        pub fn then(mut self, when: impl Fn() -> bool + Send + 'static, rest: Vec<u8>) -> Self {
            self.length += rest.len();
            self.rest = Some((Box::new(when), rest));
            self
        }
        pub fn is_endless(&self) -> bool {
            self.endless
        }
        /// Тело без конца и без обещанной длины.
        pub fn endless() -> Self {
            Self {
                endless: true,
                ..Self::new(200, "")
            }
        }
        async fn send(self, socket: &mut TcpStream) -> io::Result<()> {
            let mut head = format!("HTTP/1.1 {} X\r\nconnection: close\r\n", self.status);
            for (name, value) in &self.headers {
                head += &format!("{name}: {value}\r\n");
            }
            if !self.endless && self.status != 204 {
                head += &format!("content-length: {}\r\n", self.length);
            }
            socket.write_all(format!("{head}\r\n").as_bytes()).await?;
            socket.write_all(&self.body).await?;
            if let Some((when, rest)) = self.rest {
                while !when() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                socket.write_all(&rest).await?;
            }
            if self.endless {
                loop {
                    socket.write_all(&[7; 1000]).await?;
                }
            }
            socket.shutdown().await
        }
    }

    #[derive(Default)]
    struct Script {
        answers: VecDeque<Answer>,
        seen: Vec<Seen>,
        // Клиент закрыл соединение, не дочитав тело.
        cut: usize,
    }
    pub struct Source {
        at: SocketAddr,
        script: Arc<Mutex<Script>>,
    }
    impl Source {
        pub async fn new(answers: impl IntoIterator<Item = Answer>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let at = listener.local_addr().unwrap();
            let script = Arc::new(Mutex::new(Script {
                answers: answers.into_iter().collect(),
                ..Script::default()
            }));
            let shared = script.clone();
            // Живёт до конца теста вместе с его средой.
            tokio::spawn(async move {
                while let Ok((socket, _)) = listener.accept().await {
                    tokio::spawn(serve(socket, shared.clone()));
                }
            });
            Self { at, script }
        }
        /// Сеть клиента: все узлы ведут сюда, паузы не ждут, а складываются.
        pub fn net(&self, private: &[&str]) -> Net {
            let test = Test {
                origin: Some(self.at),
                private: private.iter().map(|h| (*h).to_owned()).collect(),
                skip_pauses: true,
                ..Test::default()
            };
            Net::with(&test, None)
        }
        pub fn seen(&self) -> Vec<Seen> {
            self.script.lock().unwrap().seen.clone()
        }
        pub fn cut(&self) -> usize {
            self.script.lock().unwrap().cut
        }
    }
    async fn serve(mut socket: TcpStream, script: Arc<Mutex<Script>>) {
        let mut raw = vec![];
        let (head, size) = loop {
            let mut part = [0; 4096];
            match socket.read(&mut part).await {
                Ok(n) if n > 0 => raw.extend(&part[..n]),
                _ => return,
            }
            if let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8(raw[..end].to_vec()).unwrap();
                break (head, end + 4);
            }
        };
        let header = |name: &str| {
            head.lines().skip(1).find_map(|line| {
                let (key, value) = line.split_once(": ")?;
                key.eq_ignore_ascii_case(name).then(|| value.to_owned())
            })
        };
        let length = header("content-length").map_or(0, |n| n.parse().unwrap());
        while raw.len() < size + length {
            let mut part = [0; 4096];
            match socket.read(&mut part).await {
                Ok(n) if n > 0 => raw.extend(&part[..n]),
                _ => return,
            }
        }
        let mut first = head.lines().next().unwrap().split(' ');
        let (method, path) = (first.next().unwrap(), first.next().unwrap());
        let seen = Seen {
            method: method.to_owned(),
            url: format!("https://{}{path}", header("host").unwrap()),
            auth: header("authorization"),
            body: String::from_utf8(raw[size..].to_vec()).unwrap(),
        };
        let answer = {
            let mut script = script.lock().unwrap();
            script.seen.push(seen);
            script.answers.pop_front()
        };
        // Сценарий кончился — соединение закрывается без ответа: так выглядит и обрыв связи.
        if let Some(answer) = answer
            && answer.send(&mut socket).await.is_err()
        {
            script.lock().unwrap().cut += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_networks() {
        for ip in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::10.0.0.1",
            "::ffff:10.0.0.5",
            "::ffff:127.0.0.1",
            "64:ff9b::a00:1",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(is_private(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "93.184.216.34",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.0.1",
            "172.32.0.1",
            "192.0.2.1",
            "223.255.255.255",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "2a00:1450:4001::1",
        ] {
            assert!(!is_private(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn proxy_is_a_plain_http_address() {
        assert_eq!(
            proxy_address("http://edge:3128"),
            Some(("edge".into(), 3128))
        );
        assert_eq!(proxy_address("http://edge/"), Some(("edge".into(), 80)));
        assert_eq!(proxy_address("http://[::1]:9"), Some(("::1".into(), 9)));
        for raw in [
            "https://edge:3128",
            "http://user@edge:3128",
            "http://:p@edge:3128",
            "http://edge/path",
            "http://edge/?q=1",
            "http://edge/#x",
            "edge:3128",
        ] {
            assert_eq!(proxy_address(raw), None, "{raw}");
        }
    }

    // Клиент ходит только на https без порта: иначе токен ушёл бы открытым текстом.
    #[tokio::test]
    async fn only_https_without_a_port_is_dialled() {
        let net = Net::default();
        for raw in ["http://demo.amocrm.ru/", "https://demo.amocrm.ru:8443/"] {
            let ask = Ask {
                url: &Url::parse(raw).unwrap(),
                method: Method::GET,
                headers: vec![],
                body: String::new(),
                file: false,
                limit: Duration::from_secs(1),
            };
            let miss = net.send(ask, &Cancel::default()).await.err();
            assert_eq!(miss, Some(Miss::Unknown), "{raw}");
        }
    }

    // Без сценария сверки: имя, которое ведёт внутрь, отсеивает само разрешение адреса.
    #[tokio::test]
    async fn file_host_inside_the_network_is_refused() {
        let route = Route {
            proxy: None,
            test: Test::default(),
            tls: tls(None),
        };
        let miss = route.open("localhost", 443, true).await.err();
        assert_eq!(miss, Some(Miss::Private));
    }
}
