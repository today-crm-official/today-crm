use super::*;
use tokio::sync::oneshot;

pub(crate) struct Fixture {
    pub(crate) native: Native,
    path: std::path::PathBuf,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
impl Fixture {
    pub(crate) async fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("crm-native-{}-{name}.db", std::process::id()));
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL").unwrap();
        let schema: std::collections::BTreeMap<String, String> =
            serde_json::from_str(include_str!("../../../crm-core/fixtures/schema.json")).unwrap();
        for (table, columns) in schema {
            db.execute_batch(&format!("CREATE TABLE {table} ({columns})"))
                .unwrap();
        }
        db.execute_batch(
            "INSERT INTO search_meta(key,value) VALUES ('version','9');
            INSERT INTO dup_guard_version VALUES (3)",
        )
        .unwrap();
        let gate = Gate::default();
        let native = Native {
            telegram: None,
            readers: Readers::open(&path).await.unwrap(),
            writer: Writer::open(&path).await.unwrap(),
            key_probe: Arc::default(),
            files: Arc::new(Files::from_env()),
            limit: Limiter::from_env(),
            queue: crate::queue::Queue::new(),
            gate,
        };
        Self { native, path }
    }

    // Сигнал приходит, только когда оба потока заняты внутри снимка WAL.
    async fn occupy_readers(&self) -> Vec<std::sync::mpsc::Sender<()>> {
        let mut guards = vec![];
        for _ in 0..2 {
            let (entered, wait) = oneshot::channel();
            let (release, hold) = std::sync::mpsc::channel();
            let pool = self.native.readers.clone();
            tokio::spawn(async move {
                pool.read(move |_| {
                    let _ = entered.send(());
                    let _ = hold.recv();
                    Ok(())
                })
                .await
                .unwrap()
            });
            wait.await.unwrap();
            guards.push(release);
        }
        guards
    }
}

#[tokio::test]
async fn bearer_before_readers() {
    let f = Fixture::new("bearer").await;
    let busy = f.occupy_readers().await;
    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-for", "127.0.0.1".parse().unwrap());
    let uri = "/api/me".parse().unwrap();
    let key = format!("Bearer tcrm_{}", "A".repeat(43));
    headers.insert("authorization", key.parse().unwrap());
    let mut post = axum::extract::Request::builder()
        .method("POST")
        .uri("/api/me/presence")
        .header("x-forwarded-for", "127.0.0.1")
        .header("authorization", &key)
        .header("origin", "https://foreign.invalid")
        .body(Body::empty())
        .unwrap();
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let mut write = std::pin::pin!(f.native.write(&mut post, Access::Direct));
    let std::task::Poll::Ready(Some(r)) = write.as_mut().poll(&mut cx) else {
        panic!("Проверка сайта ждала чтения ключа");
    };
    assert_eq!(r.status(), 403);
    headers.insert("authorization", "Bearer invalid".parse().unwrap());
    let mut malformed =
        std::pin::pin!(
            f.native
                .handle(&Method::GET, &uri, &headers, Access::Direct)
        );
    assert!(malformed.as_mut().poll(&mut cx).is_ready());
    let mut valid_shape = headers.clone();
    valid_shape.insert("authorization", key.parse().unwrap());
    let mut probe =
        std::pin::pin!(
            f.native
                .handle(&Method::GET, &uri, &valid_shape, Access::Direct)
        );
    assert!(probe.as_mut().poll(&mut cx).is_pending());
    assert!(f.native.key_probe.try_lock().is_err());
    drop(busy);
    assert_eq!(probe.await.unwrap().status(), 401);
    assert!(f.native.key_probe.try_lock().is_ok());
}

// Оба места отчётов заняты. Запрос без входа не должен ждать в очереди
// с принятым телом: отчёт он не изменит, ответ ему известен.
#[tokio::test]
async fn unsigned_report_settings_skip_heavy_wait() {
    let f = Fixture::new("heavy").await;
    let mut running = vec![];
    for client in ["s:first", "s:second"] {
        let mut ticket = f.native.queue.enter(Some(client)).unwrap();
        assert!(ticket.start());
        running.push(ticket);
    }
    let body = r#"{"state":{}}"#;
    let mut put = axum::extract::Request::builder()
        .method("PUT")
        .uri("/api/reports/settings")
        .header("x-forwarded-for", "127.0.0.1")
        .header("content-type", "application/json")
        .header("content-length", body.len())
        .body(Body::from(body))
        .unwrap();
    let write = f.native.write(&mut put, Access::Direct);
    let reply = tokio::time::timeout(std::time::Duration::from_secs(2), write)
        .await
        .expect("Запрос без входа ждал место отчётов")
        .unwrap();
    assert_eq!(reply.status(), 401);
    // Очередь он не занимал: следующий отчёт встанет первым.
    drop(running);
    assert!(f.native.queue.enter(Some("s:third")).unwrap().start());
}

// Идёт загрузка таблицы. Событие мостика не ждёт у ворот: мостик повторит его
// сам, а ждущий запрос держал бы у него очередь до полутора минут.
#[tokio::test]
async fn bridge_is_refused_at_once_during_import() {
    let f = Fixture::new("bridge").await;
    let key = format!("tcrm_{}", "B".repeat(43));
    let hash = {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(&key))
    };
    f.native
        .writer
        .write(move |db, _| {
            db.execute(
                "INSERT INTO api_keys (id,name,prefix,token_hash,scopes_json,kind)
                 VALUES (1,'Мостик','tcrm_BBBBBBBB',?,'[\"comms:write\"]','integration')",
                [hash],
            )
        })
        .await
        .unwrap();
    f.native.gate.lock("gate:close").await;
    let mut call = axum::extract::Request::builder()
        .method("POST")
        .uri("/api/v1/calls")
        .header("x-forwarded-for", "127.0.0.1")
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let reply = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        f.native.write(&mut call, Access::Direct),
    )
    .await
    .expect("Событие мостика ждало ворота")
    .unwrap();
    assert_eq!(reply.status(), 503);
    let wait: u64 = reply.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(wait >= 1);
}
