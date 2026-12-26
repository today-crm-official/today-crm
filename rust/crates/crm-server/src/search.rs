//! Общая очередь к актуальному снимку: новый поиск вкладки заменяет её прежний, ещё не начатый.
use crate::native::{Native, conditional, reply};
use axum::{
    http::{HeaderMap, Method, Uri},
    response::Response,
};
use crm_core::{
    auth::{JsonResponse, Rate},
    db,
    rate::setting,
    routes::Request,
    sql::search,
};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;

#[derive(Default)]
struct State {
    next: u64,
    running: Option<u64>,
    waiting: VecDeque<(u64, i64, String)>,
    clients: HashMap<String, usize>,
}

#[derive(Clone)]
pub struct Queue {
    state: Arc<Mutex<State>>,
    notify: watch::Sender<()>,
    max: usize,
    per_client: f64,
}
impl Default for Queue {
    fn default() -> Self {
        Self {
            state: Arc::default(),
            notify: watch::channel(()).0,
            max: std::env::var("SEARCH_WAITING")
                .ok()
                .and_then(|s| crm_core::query::decimal(&s))
                .filter(|n| *n > 0)
                .unwrap_or(32) as usize,
            per_client: setting("SEARCH_PER_CLIENT", 3.),
        }
    }
}
pub struct Slot {
    id: u64,
    queue: Queue,
}
pub struct Client(Queue, String);
impl Drop for Client {
    fn drop(&mut self) {
        let mut s = self.0.state.lock().unwrap();
        if let Some(n) = s.clients.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                s.clients.remove(&self.1);
            }
        }
    }
}
impl Queue {
    pub fn client(&self, key: &str) -> Option<Client> {
        let mut s = self.state.lock().unwrap();
        let n = s.clients.entry(key.to_owned()).or_default();
        if *n as f64 >= self.per_client {
            return None;
        }
        *n += 1;
        Some(Client(self.clone(), key.to_owned()))
    }
    pub fn reserve(&self, user: i64, tab: &str) -> Option<Slot> {
        let mut s = self.state.lock().unwrap();
        s.waiting.retain(|(_, u, t)| *u != user || t != tab);
        if s.waiting.iter().filter(|(_, u, ..)| *u == user).count() >= 6
            && let Some(i) = s.waiting.iter().position(|(_, u, ..)| *u == user)
        {
            s.waiting.remove(i);
        }
        if s.waiting.len() >= self.max {
            return None;
        }
        s.next += 1;
        let id = s.next;
        if s.running.is_none() {
            s.running = Some(id)
        } else {
            s.waiting.push_back((id, user, tab.to_owned()))
        }
        self.notify.send_replace(());
        Some(Slot {
            id,
            queue: self.clone(),
        })
    }
}
#[derive(Debug, PartialEq)]
enum Turn {
    Wait,
    Run,
    // Ту же вкладку занял новый поиск.
    Replaced,
}
impl Slot {
    fn status(&self) -> Turn {
        let s = self.queue.state.lock().unwrap();
        if s.running == Some(self.id) {
            Turn::Run
        } else if s.waiting.iter().any(|(id, ..)| *id == self.id) {
            Turn::Wait
        } else {
            Turn::Replaced
        }
    }
    // true — очередь подошла, false — поиск заменён.
    async fn ready(&self) -> bool {
        let mut wake = self.queue.notify.subscribe();
        loop {
            match self.status() {
                Turn::Run => return true,
                Turn::Replaced => return false,
                // Отправитель живёт в самой очереди и не закрывается, пока жив слот.
                Turn::Wait => {
                    let _ = wake.changed().await;
                }
            }
        }
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        let mut s = self.queue.state.lock().unwrap();
        if s.running == Some(self.id) {
            s.running = s.waiting.pop_front().map(|(id, ..)| id);
        } else {
            s.waiting.retain(|(id, ..)| *id != self.id);
        }
        self.queue.notify.send_replace(());
    }
}

// Кроме одного работающего и 32 ожидающих общих поисков оставляем
// место спискам. Ограничение действует и при выключенном RATE_LIMIT.
pub(super) fn admission(
    uri: &Uri,
    headers: &HeaderMap,
) -> Option<tokio::sync::SemaphorePermit<'static>> {
    static REQUESTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(40);
    let bytes = uri.path().len()
        + uri.query().unwrap_or_default().len()
        + headers
            .iter()
            .map(|(key, value)| key.as_str().len() + value.len())
            .sum::<usize>();
    if bytes > 32 * 1024 {
        return None;
    }
    REQUESTS.try_acquire().ok()
}

pub(super) fn failed() -> JsonResponse {
    crm_core::error(503, "Поиск не выполнился, повторите")
}
pub(super) fn busy() -> JsonResponse {
    let mut r = crm_core::error(503, "Сервер занят поиском, повторите через пару секунд");
    r.headers.insert("retry-after", "2".into());
    r
}
pub fn many() -> JsonResponse {
    let mut r=JsonResponse::new(429,serde_json::json!({"error":"Слишком много поисков разом. Повторите через 2 с","retry_after":2}).to_string());
    r.headers.insert("retry-after", "2".into());
    r
}

// После импорта и при старте есть только один фоновый проход. Считаем паузу с учётом COMMIT и возможного checkpoint.
pub async fn drain(gate: crate::gate::Gate) {
    loop {
        gate.drain.notified().await;
        let mut limit = 128;
        loop {
            let start = Instant::now();
            let result = batch(&gate, limit).await;
            if matches!(result, Ok((_, 0))) {
                gate.drained.notify_waiters();
            }
            let elapsed = start.elapsed().max(Duration::from_millis(1));
            tokio::time::sleep(elapsed.max(Duration::from_millis(10))).await;
            match result {
                Ok((done, left)) if left > 0 => {
                    // Оставляем время на фиксацию и не удваиваем объём больше
                    // одного раза за порцию при переходе между типами записей.
                    let estimate = (done as f64 * 0.065 / elapsed.as_secs_f64()) as u32;
                    limit = estimate.clamp(1, (limit * 2).min(search::BATCH));
                }
                Ok(_) => break,
                Err(e) => {
                    eprintln!("Фоновый пересчёт индекса: {e}");
                    break;
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Progress {
    Ready,
    Pending(u32),
    Finishing(u32),
}

fn retry_seconds(left: usize, done: usize, elapsed: Duration) -> u32 {
    // Половину времени оставляем писателям. Долгое ожидание оцениваем
    // заново не реже раза в минуту, поскольку состав меток меняется.
    ((2. * elapsed.as_secs_f64() * left as f64 / done.max(1) as f64).ceil() as u32).clamp(2, 60)
}

// Поиск и массовая правка разбирают не более двух полных порций.
// 1200 контактов уже дают 2400 меток.
pub(super) async fn foreground(gate: &crate::gate::Gate) -> Result<Progress, db::Error> {
    let arrival = Instant::now();
    let mut previous = gate.refresh.lock().await;
    // Одна волна запросов ждёт двух транзакций на всех. При большой
    // очереди следующие полсекунды оставляем фоновому проходу и записям.
    if let Some((finished, result)) = *previous
        && (finished >= arrival
            || matches!(result, Progress::Pending(3..))
                && finished.elapsed() < Duration::from_millis(500))
    {
        return Ok(result);
    }
    let result = refresh(gate).await?;
    *previous = Some((Instant::now(), result));
    Ok(result)
}

async fn refresh(gate: &crate::gate::Gate) -> Result<Progress, db::Error> {
    let start = Instant::now();
    let (n, more) = batch(gate, search::BATCH).await?;
    if more == 0 {
        return Ok(Progress::Ready);
    }
    let (m, more) = batch(gate, search::BATCH).await?;
    if more == 0 {
        return Ok(Progress::Ready);
    }
    let elapsed = start.elapsed();
    // Для срока повтора достаточно нижней оценки. До запуска читателей
    // сообщаем верхнюю границу, не открывая ещё одно соединение.
    let Some(reader) = gate.index_reader.get() else {
        gate.drain.notify_one();
        return Ok(Progress::Pending(60));
    };
    let left = reader
        .read(|db| {
            db.query_row(
                "SELECT count(*) FROM (SELECT 1 FROM search_dirty LIMIT 100000)",
                [],
                |r| r.get::<_, i64>(0),
            )
        })
        .await;
    gate.drain.notify_one();
    let left = left? as usize;
    if left == 0 {
        return Ok(Progress::Ready);
    }
    let seconds = retry_seconds(left, n + m, elapsed);
    Ok(
        if left <= 128 && n + m + left <= 2 * search::BATCH as usize {
            Progress::Finishing(seconds)
        } else {
            Progress::Pending(seconds)
        },
    )
}

pub(super) async fn batch(
    gate: &crate::gate::Gate,
    limit: u32,
) -> Result<(usize, usize), db::Error> {
    let Ok(permit) = gate.open.clone().try_read_owned() else {
        return Ok((0, 0));
    };
    if !*permit {
        return Ok((0, 0));
    }
    // Разрешение остаётся у писателя до COMMIT даже после ухода клиента.
    let (n, more, _permit) = gate
        .index
        .get()
        .ok_or(db::Error::Closed)?
        .write(move |db, _| {
            let (n, check) =
                search::refresh_until(db, limit, Some(Instant::now() + Duration::from_millis(75)))?;
            let left = usize::from(check && search::pending(db)?);
            Ok((n, left, permit))
        })
        .await?;
    Ok((n, more))
}

impl Native {
    pub(super) async fn global(
        &self,
        method: &Method,
        uri: &Uri,
        headers: &HeaderMap,
        ip: String,
        request: Request,
        (rate, key): (Rate, Option<i64>),
    ) -> Response {
        let head = *method == Method::HEAD;
        let wait = self.limit.take(&rate.bucket);
        if wait > 0. {
            return reply(JsonResponse::too_many(wait), head);
        }
        let client = if self.limit.enabled() {
            if self.queue.busy() {
                return crate::heavy::refused(crate::queue::Refused::Busy, head);
            }
            let Some(client) = self.gate.search.client(&rate.client) else {
                return reply(many(), head);
            };
            Some(client)
        } else {
            None
        };
        if let Some(id) = key
            && let Err(e) = self.touch(id, headers).await
        {
            return reply(e, head);
        }
        let h = headers.clone();
        let m = method.clone();
        let start = self
            .readers
            .read(move |db| {
                let owner = request.search_owner(db, &h, &ip, &m)?;
                Ok((owner, crm_core::auth::JobAccess::lookup(db, &h)?))
            })
            .await;
        let json = match start {
            Err(e) => e.response(),
            Ok((Err(r), ..)) => r,
            Ok((Ok(user), access)) => {
                let Some(lease) = self.gate.workers.admit(user, uri, headers, client) else {
                    return reply(busy(), head);
                };
                let tab = headers
                    .get("x-tab")
                    .and_then(|s| s.to_str().ok())
                    .filter(|s| {
                        s.len() <= 40
                            && s.bytes().all(|c| c.is_ascii_alphanumeric())
                            && headers.get_all("x-tab").iter().nth(1).is_none()
                    })
                    .unwrap_or("");
                let Some(slot) = self.gate.search.reserve(user, tab) else {
                    return reply(busy(), head);
                };
                if slot.ready().await {
                    return self
                        .search_job(uri, headers, access, head, true, lease)
                        .await;
                }
                crm_core::error(409, "Поиск заменён новым")
            }
        };
        reply(conditional(json, headers), head)
    }

    // Один поиск делает не более одной попытки пересчёта. Метки новой
    // записи после COMMIT останутся до следующего поиска.
    pub(super) async fn search_job(
        &self,
        uri: &Uri,
        headers: &HeaderMap,
        access: crm_core::auth::JobAccess,
        head: bool,
        indexed: bool,
        lease: crate::search_worker::Lease,
    ) -> Response {
        if indexed && let Err(refusal) = self.fresh_index().await {
            return reply(refusal, head);
        }
        self.gate
            .workers
            .execute(uri, headers, access, head, lease)
            .await
    }

    // Индекс с учётом последних правок или отказ, если его ещё пересчитывают.
    pub(crate) async fn fresh_index(&self) -> Result<(), JsonResponse> {
        match self.refresh_once().await {
            Err(e) => {
                eprintln!("Пересчёт индекса: {e}");
                Err(failed())
            }
            Ok(Progress::Pending(seconds) | Progress::Finishing(seconds)) => {
                let mut r = crm_core::error(
                    503,
                    "После загрузки данных обновляется индекс поиска. Повторите запрос позже",
                );
                r.headers.insert("retry-after", seconds.to_string());
                Err(r)
            }
            Ok(Progress::Ready) => Ok(()),
        }
    }

    async fn refresh_once(&self) -> Result<Progress, db::Error> {
        let reader = &self.readers;
        if !reader.read(search::pending).await? {
            return Ok(Progress::Ready);
        }
        // Пауза до следующего периода квоты бывает длиннее всей порции.
        // Для нескольких обычных правок ждём окончания уже запущенного фона
        // без новой транзакции от клиента.
        let drained = self.gate.drained.notified();
        let progress = foreground(&self.gate).await?;
        if matches!(progress, Progress::Finishing(_))
            && tokio::time::timeout(Duration::from_millis(500), drained)
                .await
                .is_ok()
            && !reader.read(search::pending).await?
        {
            return Ok(Progress::Ready);
        }
        Ok(progress)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retry_includes_writer_pauses() {
        assert_eq!(retry_seconds(1, 4000, Duration::from_secs(2)), 2);
        assert_eq!(retry_seconds(10001, 4000, Duration::from_secs(2)), 11);
        assert_eq!(retry_seconds(1000000, 4000, Duration::from_secs(2)), 60);
    }

    #[test]
    fn replace_only_waiting() {
        let q = Queue::default();
        let a = q.reserve(1, "a").unwrap();
        let b = q.reserve(1, "a").unwrap();
        let c = q.reserve(2, "a").unwrap();
        let d = q.reserve(1, "a").unwrap();
        assert_eq!(a.status(), Turn::Run);
        assert_eq!(b.status(), Turn::Replaced);
        drop(a);
        assert_eq!(c.status(), Turn::Run);
        drop(c);
        assert_eq!(d.status(), Turn::Run);
        let tabs: Vec<_> = (0..7)
            .map(|i| q.reserve(1, &i.to_string()).unwrap())
            .collect();
        assert_eq!(tabs[0].status(), Turn::Replaced);
        assert_eq!(tabs[1].status(), Turn::Wait);
    }
}
