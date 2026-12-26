//! Ворота записи. Применение загрузки таблицы, копирование сделок и переезд пишут долго и по одному:
//! пока идёт такая запись, остальные записи ждут здесь. Заодно общее состояние сервера, которое живёт
//! дольше одного запроса.
use crm_core::{db::Writer, import::desk::Desk};
use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::RwLock;

pub type Gate = Arc<Shared>;

pub struct Shared {
    pub calls: crate::mcp::Calls,
    pub open: Arc<RwLock<bool>>,
    pub ended: Ended,
    // Идёт долгая запись. Ставится раньше, чем закроются ворота: новые записи уже ждут, начатые заканчиваются.
    busy: AtomicBool,
    opened: tokio::sync::Notify,
    writer: Mutex<GateWriter>,
    pub index: OnceLock<Writer>,
    pub index_reader: OnceLock<crm_core::db::Readers>,
    pub refresh: tokio::sync::Mutex<Option<(std::time::Instant, crate::search::Progress)>>,
    pub drain: tokio::sync::Notify,
    pub drained: tokio::sync::Notify,
    pub search: crate::search::Queue,
    pub workers: crate::search_worker::Pool,
    pub attempts: Arc<crm_core::auth::Attempts>,
    pub live: Arc<crate::native::Live>,
    pub desk: Arc<Desk>,
    pub imports: OnceLock<crate::import::Queue>,
    pub leads: OnceLock<crate::leads::Leads>,
    pub copies: crate::copy::Copies,
    pub migration: OnceLock<Arc<crate::migration::runner::Runner>>,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            open: Arc::new(RwLock::new(true)),
            calls: Default::default(),
            ended: Default::default(),
            busy: Default::default(),
            opened: Default::default(),
            writer: Default::default(),
            index: Default::default(),
            index_reader: Default::default(),
            refresh: Default::default(),
            drain: Default::default(),
            drained: Default::default(),
            search: Default::default(),
            workers: Default::default(),
            attempts: Default::default(),
            live: Default::default(),
            desk: Default::default(),
            imports: Default::default(),
            leads: Default::default(),
            copies: Default::default(),
            migration: Default::default(),
        }
    }
}

// Сеансы, из которых вышли во время долгой записи. База занята, поэтому вход по ним закрыт здесь,
// а строка сеанса удаляется, когда ворота откроются.
#[derive(Default)]
pub struct Ended(Mutex<HashSet<String>>);

impl Ended {
    // Запрос с таким сеансом дальше идёт как запрос без входа.
    pub fn strip(&self, headers: &mut axum::http::HeaderMap) {
        let ended = self.0.lock().unwrap();
        if !ended.is_empty()
            && crm_core::auth::session_digest(headers).is_some_and(|digest| ended.contains(&digest))
        {
            headers.remove(axum::http::header::COOKIE);
        }
    }

    // Клиент ответа уже не ждёт, поэтому удаление повторяется до успеха.
    pub fn close(gate: &Gate, writer: Writer, digest: String) {
        if !gate.ended.0.lock().unwrap().insert(digest.clone()) {
            return;
        }
        let gate = gate.clone();
        tokio::spawn(async move {
            loop {
                let deadline = tokio::time::Instant::now() + Duration::from_secs(900);
                if let Some(permit) = gate.permit(deadline).await {
                    let row = digest.clone();
                    let done = writer
                        .write(move |db, _| {
                            let _permit = permit;
                            crm_core::auth::end_session(db, &row)
                        })
                        .await;
                    match done {
                        Ok(()) => break,
                        Err(e) => eprintln!("Выход из CRM: {e}"),
                    }
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
            gate.ended.0.lock().unwrap().remove(&digest);
        });
    }
}

// Текст и заголовки отказа ворот.
const BUSY_TEXT: &str =
    "Сейчас идёт загрузка таблицы: запись откроется, когда она закончится, повторите запрос";

const COPY_BUSY_TEXT: &str =
    "Сейчас идёт копирование сделок: запись откроется, когда оно закончится, повторите запрос";

#[derive(Default)]
struct GateWriter {
    copy: bool,
    started: i64,
    limit: i64,
}

impl GateWriter {
    fn start(command: &str) -> Self {
        let env = |name| std::env::var(name).unwrap_or_default();
        let limit = match command {
            "gate:copy" => writer_limit(&env("COPY_LIMIT_MS"), 600_000),
            "gate:migration" => writer_limit(&env("MIGRATION_PIPELINE_LIMIT_MS"), 600_000),
            _ => apply_limit(&env("IMPORT_APPLY_LIMIT_MS")),
        };
        Self {
            copy: command == "gate:copy",
            started: now(),
            limit,
        }
    }

    fn mark(&self) -> &'static str {
        if self.copy { "copy" } else { "1" }
    }
}

pub enum Wait {
    Open,
    Busy,
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

impl Shared {
    // Ждём без разрешения ворот. По окончании срока смотрим состояние ещё раз.
    pub async fn wait_open(&self, deadline: tokio::time::Instant) -> Wait {
        loop {
            let opened = self.opened.notified();
            if *self.open.read().await {
                return Wait::Open;
            }
            if tokio::time::timeout_at(deadline, opened).await.is_err() {
                return if *self.open.read().await {
                    Wait::Open
                } else {
                    Wait::Busy
                };
            }
        }
    }

    // Отметка X-Writing для ответа: её получают все ответы /api, пока идёт запись.
    pub fn mark(&self) -> Option<&'static str> {
        self.busy
            .load(Ordering::Acquire)
            .then(|| self.writer.lock().unwrap().mark())
    }

    // Ждать у ворот до срока. Err — готовый отказ 503.
    pub async fn wait(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<(), crm_core::auth::JsonResponse> {
        match self.wait_open(deadline).await {
            Wait::Open => Ok(()),
            Wait::Busy => Err(self.busy()),
        }
    }

    // Замок писателя для применения загрузки и копирования. Новые записи после смены владельца ждут,
    // начатые успевают закончиться.
    pub async fn lock(&self, command: &str) {
        loop {
            let opened = self.opened.notified();
            if !self.busy.swap(true, Ordering::AcqRel) {
                break;
            }
            opened.await;
        }
        *self.writer.lock().unwrap() = GateWriter::start(command);
        *self.open.write().await = false;
        // Срок для Retry-After считается от начала самой записи.
        *self.writer.lock().unwrap() = GateWriter::start(command);
    }

    pub async fn unlock(&self) {
        *self.open.write().await = true;
        self.busy.store(false, Ordering::Release);
        self.opened.notify_waiters();
    }

    // Разрешение на запись вне запроса: ждём открытых ворот до срока.
    pub async fn permit(
        &self,
        deadline: tokio::time::Instant,
    ) -> Option<tokio::sync::OwnedRwLockReadGuard<bool>> {
        loop {
            let permit = self.open.clone().read_owned().await;
            if *permit {
                return Some(permit);
            }
            drop(permit);
            if !matches!(self.wait_open(deadline).await, Wait::Open) {
                return None;
            }
        }
    }

    // Ворота открылись: повод вернуть заявки из файла.
    pub async fn reopened(&self) {
        self.opened.notified().await;
    }

    pub async fn writing(&self) -> Option<&'static str> {
        let open = self.open.read().await;
        (!*open).then(|| self.mark()).flatten()
    }

    // В момент отказа снова смотрим на текущего писателя. При переезде
    // текст совпадает с импортом, но остаток срока считается по одной воронке.
    pub fn busy(&self) -> crm_core::auth::JsonResponse {
        let writer = self.writer.lock().unwrap();
        let spent = now() - writer.started;
        let mut r = crm_core::error(
            503,
            if writer.copy {
                COPY_BUSY_TEXT
            } else {
                BUSY_TEXT
            },
        );
        r.headers
            .insert("retry-after", retry_after(writer.limit, spent).to_string());
        r.headers.insert("x-writing", writer.mark().into());
        r
    }
}

// Number.parseInt читает только ведущие цифры.
fn apply_limit(raw: &str) -> i64 {
    writer_limit(raw, 150_000)
}

fn writer_limit(raw: &str, fallback: i64) -> i64 {
    let raw = raw.trim_start();
    let raw = raw.strip_prefix('+').unwrap_or(raw);
    let digits = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
    raw[..digits]
        .parse()
        .ok()
        .filter(|limit| *limit > 0)
        .unwrap_or(fallback)
}

// Остаток предела в секундах с округлением вверх, не меньше 5 и не больше 60.
fn retry_after(limit: i64, spent: i64) -> i64 {
    limit
        .saturating_sub(spent)
        .saturating_add(999)
        .div_euclid(1000)
        .clamp(5, 60)
}

#[test]
fn gate_refusal_counts_the_rest_of_the_apply_limit() {
    for (raw, limit) in [
        ("", 150_000),
        ("120000", 120_000),
        (" +90000ms", 90_000),
        ("0", 150_000),
        ("-5", 150_000),
        ("abc", 150_000),
    ] {
        assert_eq!(apply_limit(raw), limit, "{raw:?}");
    }
    for (limit, spent, seconds) in [
        (150_000, 90_000, 60),
        (120_000, 90_001, 30),
        (120_000, 91_000, 29),
        (120_000, 119_000, 5),
        (120_000, 200_000, 5),
        (600_000, 0, 60),
    ] {
        assert_eq!(retry_after(limit, spent), seconds, "{limit} {spent}");
    }
}

#[tokio::test]
async fn writes_wait_for_the_long_one() {
    use std::time::Duration;
    use tokio::time::Instant;
    let gate = Gate::default();
    let soon = || Instant::now() + Duration::from_millis(30);
    assert_eq!(gate.mark(), None);
    assert!(matches!(gate.wait_open(soon()).await, Wait::Open));
    for (command, mark, text) in [
        ("gate:copy", "copy", COPY_BUSY_TEXT),
        ("gate:close", "1", BUSY_TEXT),
        ("gate:migration", "1", BUSY_TEXT),
    ] {
        gate.lock(command).await;
        assert_eq!(gate.mark(), Some(mark));
        assert_eq!(gate.writing().await, Some(mark));
        let refusal = gate.wait(soon()).await.unwrap_err();
        assert_eq!(refusal.status, 503);
        assert_eq!(refusal.headers["x-writing"], mark);
        assert!(refusal.body.contains(text));
        // Вторая долгая запись и обычная ждут открытия, а не срока.
        let second = {
            let gate = gate.clone();
            tokio::spawn(async move { gate.lock("gate:close").await })
        };
        let later = Instant::now() + Duration::from_secs(30);
        let write = {
            let gate = gate.clone();
            tokio::spawn(async move { gate.permit(later).await.is_some() })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!second.is_finished() && !write.is_finished());
        gate.unlock().await;
        second.await.unwrap();
        gate.unlock().await;
        assert!(write.await.unwrap());
        assert_eq!(gate.mark(), None);
    }
}

// Долгая запись начинается, когда закончились уже начатые.
#[tokio::test]
async fn long_write_waits_for_started_ones() {
    use std::time::Duration;
    let gate = Gate::default();
    let started = gate.open.clone().read_owned().await;
    let long = {
        let gate = gate.clone();
        tokio::spawn(async move { gate.lock("gate:close").await })
    };
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!long.is_finished());
    assert_eq!(gate.mark(), Some("1"));
    drop(started);
    long.await.unwrap();
    assert!(!*gate.open.read().await);
}
