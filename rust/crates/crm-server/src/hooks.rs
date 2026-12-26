//! Очередь вебхуков. Событие кладётся в
//! webhook_events, триггер базы раскладывает его по адресам в webhook_deliveries;
//! здесь доставки забираются пачкой и отправляются с подписью HMAC. Сбой —
//! повтор через 5 с, 30 с, 2 мин и 10 мин, после пятой попытки «не доставлено».
//! Строку забирает UPDATE с locked_until: немедленная доставка и такт одну доставку
//! дважды не отправят.
use crate::gate::Gate;
use crm_core::{db::Writer, outbound};
use hyper::{Request, client::conn::http1};
use hyper_util::rt::TokioIo;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, pki_types::ServerName},
};

const ATTEMPTS: i64 = 5;
const RETRY_AFTER_MS: [i64; 5] = [0, 5000, 30000, 120000, 600000];
const LOCK_MS: i64 = 30000;
const TIMEOUT: Duration = Duration::from_millis(5000);
const BATCH: i64 = 10;
const EXPIRED_ERROR: &str = "Срок запроса истёк, не отправлено";
const DUE: &str = "d.status='pending' AND w.active=1 AND d.next_attempt_at<=?1 AND (d.locked_until IS NULL OR d.locked_until<?1)";

fn setting(name: &str) -> Option<String> {
    env::var(format!("TODAY_CRM_{name}"))
        .or_else(|_| env::var(format!("OPENCRM_{name}")))
        .ok()
}

/// В тестах очередь включает сам тест. Без неё нет и немедленной доставки.
pub fn enabled() -> bool {
    env::var("NODE_ENV").as_deref() != Ok("test")
        || setting("WEBHOOK_WORKER").as_deref() == Some("1")
}

/// TODAY_CRM_WEBHOOK_TICK=0 выключает только такт:
/// немедленная доставка после «Написать» остаётся, её ждут тесты мостика.
pub fn ticking() -> bool {
    enabled() && setting("WEBHOOK_TICK").as_deref() != Some("0")
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

struct Item {
    id: i64,
    event_id: i64,
    attempts: i64,
    url: String,
    secret: String,
    event_type: String,
    payload: String,
    created_at: Value,
}

fn batch(db: &Connection, now: i64) -> rusqlite::Result<Vec<Item>> {
    let sql = format!(
        "SELECT d.id,d.event_id,d.attempts,w.url,w.secret,e.event_type,e.payload_json,e.created_at
         FROM webhook_deliveries d
         JOIN webhook_endpoints w ON w.id=d.endpoint_id
         JOIN webhook_events e ON e.id=d.event_id
         WHERE {DUE} ORDER BY d.id LIMIT ?2"
    );
    db.prepare_cached(&sql)?
        .query_map(params![now, BATCH], |r| {
            Ok(Item {
                id: r.get(0)?,
                event_id: r.get(1)?,
                attempts: r.get(2)?,
                url: r.get(3)?,
                secret: r.get(4)?,
                event_type: r.get(5)?,
                payload: r.get(6)?,
                created_at: crm_core::object(r)?["created_at"].clone(),
            })
        })?
        .collect()
}

fn hmac(secret: &[u8], message: &[u8]) -> String {
    let mut key = [0u8; 64];
    if secret.len() > 64 {
        key[..32].copy_from_slice(&Sha256::digest(secret));
    } else {
        key[..secret.len()].copy_from_slice(secret);
    }
    let pad = |byte: u8| key.map(|k| k ^ byte);
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(message)
        .finalize();
    let outer = Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize();
    outer.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn tls() -> Option<TlsConnector> {
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = ClientConfig::builder_with_provider(
        tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().into(),
    )
    .with_safe_default_protocol_versions()
    .ok()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Some(TlsConnector::from(Arc::new(config)))
}

async fn exchange<S>(socket: S, request: Request<String>) -> Result<u16, String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = http1::handshake(TokioIo::new(socket))
        .await
        .map_err(|e| e.to_string())?;
    tokio::spawn(connection);
    let response = sender
        .send_request(request)
        .await
        .map_err(|e| e.to_string())?;
    Ok(response.status().as_u16())
}

// resolvePublicAddress: имя резолвится перед каждой отправкой, соединение идёт ровно
// на проверенный IPv4-адрес. local — список внутренних имён: вебхуков или записи и вложений.
pub(crate) async fn resolve(
    host: &str,
    port: u16,
    local: fn(&str) -> bool,
) -> Result<SocketAddr, String> {
    const REFUSED: &str = "Адрес должен вести на публичный IPv4-адрес или разрешённый хост";
    let found = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| e.to_string())?
        .filter(|a| a.is_ipv4())
        .collect::<Vec<_>>();
    let local = local(host);
    let public = |a: &SocketAddr| matches!(a.ip(), IpAddr::V4(ip) if outbound::public_v4(ip));
    if found.is_empty() || (!local && !found.iter().all(public)) {
        return Err(REFUSED.into());
    }
    Ok(found[0])
}

async fn deliver(tls: &Option<TlsConnector>, item: &Item) -> Result<u16, String> {
    if !outbound::allowed_url(&item.url) {
        return Err("Недопустимый адрес webhook".into());
    }
    let url = url::Url::parse(&item.url).map_err(|e| e.to_string())?;
    let host = url.host_str().unwrap_or_default().to_owned();
    let https = url.scheme() == "https";
    let port = url.port().unwrap_or(if https { 443 } else { 80 });
    let address = resolve(&host, port, outbound::local_host).await?;
    let data: Value = serde_json::from_str(&item.payload).map_err(|e| e.to_string())?;
    let body = String::from_utf8(crm_core::json_bytes(json!({
        "id": item.event_id,
        "type": item.event_type,
        "created_at": item.created_at,
        "data": data,
    })))
    .map_err(|e| e.to_string())?;
    let timestamp = (now_ms() / 1000).to_string();
    let signature = hmac(
        item.secret.as_bytes(),
        format!("{timestamp}.{body}").as_bytes(),
    );
    let authority = match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.clone(),
    };
    let path = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_owned(),
    };
    let request = Request::post(path)
        .header("host", authority)
        .header("content-type", "application/json")
        .header("content-length", body.len())
        .header("x-today-crm-event", &item.event_type)
        .header("x-today-crm-delivery", item.id.to_string())
        .header("x-today-crm-timestamp", &timestamp)
        .header("x-today-crm-signature", format!("sha256={signature}"))
        .body(body)
        .map_err(|e| e.to_string())?;
    let stream = TcpStream::connect(address)
        .await
        .map_err(|e| e.to_string())?;
    if https {
        let tls = tls.as_ref().ok_or("TLS недоступен")?;
        let name = ServerName::try_from(host).map_err(|e| e.to_string())?;
        let socket = tls.connect(name, stream).await.map_err(|e| e.to_string())?;
        exchange(socket, request).await
    } else {
        exchange(stream, request).await
    }
}

fn cut(s: &str, n: usize) -> String {
    String::from_utf16_lossy(&s.encode_utf16().take(n).collect::<Vec<_>>())
}

// Запись очереди ждёт конца загрузки таблицы и не даёт новой начаться посреди себя:
// ответ получателя уже есть, терять его из-за занятой базы нельзя.
async fn write<T: Send + 'static>(
    writer: &Writer,
    gate: &Gate,
    change: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
) -> Result<T, crm_core::db::Error> {
    let permit = gate
        .permit(tokio::time::Instant::now() + Duration::from_secs(900))
        .await;
    writer
        .write(move |db, _| {
            let _permit = permit;
            change(db)
        })
        .await
}

// Одна попытка: забрать строку, отправить, записать итог. false — строку уже забрали.
async fn attempt(writer: &Writer, gate: &Gate, tls: &Option<TlsConnector>, item: Item) -> bool {
    let now = now_ms();
    let expires = outbound::expires_at(&item.payload);
    let id = item.id;
    if expires.is_some_and(|at| now >= at) {
        return write(writer, gate, move |db| {
                db.execute(
                    "UPDATE webhook_deliveries SET status='failed',last_error=?,locked_until=NULL WHERE id=? AND status='pending' AND (locked_until IS NULL OR locked_until<?)",
                    params![EXPIRED_ERROR, id, now],
                )
            })
            .await
            .is_ok_and(|n| n > 0);
    }
    let claimed = write(writer, gate, move |db| {
            db.execute(
                "UPDATE webhook_deliveries SET locked_until=?,attempts=attempts+1 WHERE id=? AND status='pending' AND (locked_until IS NULL OR locked_until<?)",
                params![now + LOCK_MS, id, now],
            )
        })
        .await
        .is_ok_and(|n| n > 0);
    if !claimed {
        return false;
    }
    let (status, error) = match tokio::time::timeout(TIMEOUT, deliver(tls, &item)).await {
        Ok(Ok(status)) if (200..300).contains(&status) => (Some(status), String::new()),
        Ok(Ok(status)) => (Some(status), format!("HTTP {status}")),
        Ok(Err(e)) => (None, cut(&e, 300)),
        Err(_) => (None, "Webhook: превышено время ожидания".into()),
    };
    let next = item.attempts + 1;
    let wait = RETRY_AFTER_MS[(next as usize).min(RETRY_AFTER_MS.len() - 1)];
    let result = write(writer, gate, move |db| {
            if error.is_empty() {
                return db.execute(
                    "UPDATE webhook_deliveries SET status='delivered',response_status=?,last_error='',locked_until=NULL,delivered_at=CURRENT_TIMESTAMP WHERE id=?",
                    params![status, id],
                );
            }
            let later = now_ms() + wait;
            // Следующая попытка пришлась бы после срока события — это была последняя.
            let last = next >= ATTEMPTS || expires.is_some_and(|at| later >= at);
            db.execute(
                "UPDATE webhook_deliveries SET status=?,response_status=?,last_error=?,next_attempt_at=?,locked_until=NULL WHERE id=?",
                params![if last { "failed" } else { "pending" }, status, error, later, id],
            )
        })
        .await;
    if let Err(e) = result {
        eprintln!("Webhook delivery: {e}");
    }
    true
}

async fn tick(writer: &Writer, tls: &Option<TlsConnector>, gate: &Gate) {
    // Пока поток загрузки держит базу, такт пропускается.
    if !*gate.open.read().await {
        return;
    }
    let now = now_ms();
    let items = match write(writer, gate, move |db| batch(db, now)).await {
        Ok(items) => items,
        Err(e) => return eprintln!("Webhook delivery: {e}"),
    };
    for item in items {
        attempt(writer, gate, tls, item).await;
    }
}

// Старьё: события без недоставленных доставок и ключи повторной отправки старше месяца. Удаление перебирает таблицы
// целиком и держит запись (300 000 событий — 28 мс на машине разработчика, на боевом ядре около трети секунды),
// поэтому идёт раз в час, а не каждым тактом.
const CLEAN_EVERY: Duration = Duration::from_secs(3600);
// false — базу держит долгая загрузка: ждать её у ворот незачем, уборка пройдёт следующим тактом.
async fn clean(writer: &Writer, gate: &Gate) -> bool {
    if !*gate.open.read().await {
        return false;
    }
    let cleaned = write(writer, gate, |db| {
            db.execute(
                "DELETE FROM webhook_events WHERE created_at<datetime('now','-30 days') AND NOT EXISTS (SELECT 1 FROM webhook_deliveries d WHERE d.event_id=webhook_events.id AND d.status='pending')",
                [],
            )?;
            db.execute(
                "DELETE FROM api_idempotency WHERE created_at<datetime('now','-30 days')",
                [],
            )
        })
        .await;
    if let Err(e) = cleaned {
        eprintln!("Webhook delivery: {e}");
    }
    true
}

// Новое событие уходит сразу, не дожидаясь такта. Пачка забирает
// все готовые доставки, и это событие среди них.
static SOON: tokio::sync::Notify = tokio::sync::Notify::const_new();
pub(crate) fn soon() {
    SOON.notify_one();
}

/// Такт очереди: первая пачка через секунду после запуска, дальше каждые 5 секунд.
/// Без такта (ticking() ложно) пачку будит только soon().
pub fn start(writer: Writer, gate: Gate) {
    let ticking = ticking();
    tokio::spawn(async move {
        let tls = tls();
        let mut ticks = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(1),
            Duration::from_secs(5),
        );
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut cleaned: Option<tokio::time::Instant> = None;
        loop {
            tokio::select! {
                _ = ticks.tick(), if ticking => (),
                () = SOON.notified() => (),
            }
            tick(&writer, &tls, &gate).await;
            if cleaned.is_none_or(|at| at.elapsed() >= CLEAN_EVERY) && clean(&writer, &gate).await {
                cleaned = Some(tokio::time::Instant::now());
            }
        }
    });
}

// Имя проверяем по адресу, на который оно ведёт: внутренний открывает только список.
#[tokio::test]
async fn resolved_address_is_checked() {
    assert!(resolve("localhost", 80, |_| false).await.is_err());
    let address = resolve("localhost", 80, |host| host == "localhost").await;
    assert_eq!(address.unwrap(), "127.0.0.1:80".parse().unwrap());
    assert!(resolve("10.0.0.5", 443, |_| false).await.is_err());
}
