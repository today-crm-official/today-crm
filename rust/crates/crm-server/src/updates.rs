//! Запрос к ленте выпусков для «Обновлений».
//! Разбор выпуска, память о проверке и заявка — в crm_core::updates; здесь только
//! сеть и такт: первая проверка через 30 с после запуска, дальше раз в 6 часов.
use crm_core::updates;
use hyper::{Request, client::conn::http1};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::net::TcpStream;
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, pki_types::ServerName},
};

const TIMEOUT: Duration = Duration::from_secs(8);
// Выпуск GitHub с описанием — десятки КБ; больше мегабайта ленте не нужно.
const MAX_BYTES: usize = 1024 * 1024;

/// Ответ раздела: при force или устаревшей проверке сначала идём в ленту.
pub(crate) async fn view(force: bool) -> Value {
    if !updates::feed_url().is_empty() && (force || !updates::fresh()) {
        updates::store(fetch(&updates::feed_url()).await);
    }
    updates::view()
}

async fn fetch(feed: &str) -> Result<Value, String> {
    // file:/путь.json — для тестов и своих сборок без сети.
    if let Some(path) = feed.strip_prefix("file:") {
        let text = std::fs::read_to_string(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                format!("ENOENT: no such file or directory, open '{path}'")
            }
            _ => e.to_string(),
        })?;
        return serde_json::from_str(&text).map_err(|e| e.to_string());
    }
    if !feed.starts_with("https://") {
        return Err("Лента выпусков — только https".into());
    }
    // Тексты ошибок — как у fetch в Node: их видит администратор в разделе.
    tokio::time::timeout(TIMEOUT, get(feed))
        .await
        .map_err(|_| "The operation was aborted due to timeout".to_owned())?
}

async fn get(feed: &str) -> Result<Value, String> {
    const FAILED: &str = "fetch failed";
    let url = url::Url::parse(feed).map_err(|_| FAILED)?;
    let host = url.host_str().ok_or(FAILED)?.to_owned();
    let port = url.port().unwrap_or(443);
    let address = tokio::net::lookup_host((host.as_str(), port))
        .await
        .map_err(|_| FAILED)?
        .next()
        .ok_or(FAILED)?;
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = ClientConfig::builder_with_provider(
        tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().into(),
    )
    .with_safe_default_protocol_versions()
    .map_err(|_| FAILED)?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let stream = TcpStream::connect(address).await.map_err(|_| FAILED)?;
    let name = ServerName::try_from(host.clone()).map_err(|_| FAILED)?;
    let socket = TlsConnector::from(Arc::new(config))
        .connect(name, stream)
        .await
        .map_err(|_| FAILED)?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(socket))
        .await
        .map_err(|_| FAILED)?;
    tokio::spawn(connection);
    let path = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_owned(),
    };
    let authority = match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host,
    };
    let request = Request::get(path)
        .header("host", authority)
        .header("accept", "application/vnd.github+json")
        .header("user-agent", "today-crm")
        .body(String::new())
        .map_err(|_| FAILED)?;
    let response = sender.send_request(request).await.map_err(|_| FAILED)?;
    let status = response.status();
    // Перенаправление fetch в Node выполнил бы; у ленты GitHub его нет, а для
    // своей ленты нужен прямой адрес.
    if !status.is_success() {
        return Err(format!("Лента выпусков ответила {}", status.as_u16()));
    }
    let body = axum::body::to_bytes(axum::body::Body::new(response.into_body()), MAX_BYTES)
        .await
        .map_err(|_| FAILED)?;
    serde_json::from_slice(&body).map_err(|e| e.to_string())
}

/// Такт проверки, как startUpdateChecks: через 30 с после запуска и раз в 6 часов.
pub(crate) fn start() {
    tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(30)).await;
        let mut ticks = tokio::time::interval(Duration::from_millis(updates::CACHE_MS as u64));
        loop {
            ticks.tick().await;
            view(false).await;
        }
    });
}
