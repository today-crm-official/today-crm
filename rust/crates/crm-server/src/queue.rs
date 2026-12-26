//! Очередь тяжёлых запросов: отчётов и выгрузок.
//! Место клиента занято с постановки в очередь до конца ответа, включая отмену. Кто не дождался и повторил запрос
//! вскоре после отказа, встаёт на прежнее место.
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

// Столько держится место после отказа. Браузер повторяет через 2 с; ушедший другим не мешает и здесь.
const KEEP: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub struct Queue(Arc<Mutex<State>>);

struct State {
    concurrency: f64,
    per_client: f64,
    lag_until: Instant,
    next: u64,
    waiting: VecDeque<u64>,
    kept: Vec<Kept>,
    clients: HashMap<String, usize>,
    running: usize,
}

struct Kept {
    client: String,
    id: u64,
    until: Instant,
}

pub struct Ticket {
    queue: Queue,
    pub id: u64,
    client: Option<String>,
    started: bool,
}

#[derive(Debug, PartialEq)]
pub enum Refused {
    Busy,
    Duplicate,
}

impl State {
    fn refusal(&self, client: Option<&str>) -> Option<Refused> {
        if Instant::now() < self.lag_until {
            return Some(Refused::Busy);
        }
        let key = client?;
        let n = self.clients.get(key).copied().unwrap_or_default();
        (n as f64 >= self.per_client).then_some(Refused::Duplicate)
    }

    // Прежнее место клиента, если он вернулся вовремя. Просроченные места убирает заодно.
    fn resume(&mut self, client: Option<&str>) -> Option<u64> {
        let now = Instant::now();
        let Self { kept, waiting, .. } = self;
        kept.retain(|k| {
            let fresh = now < k.until;
            if !fresh {
                waiting.retain(|id| *id != k.id);
            }
            fresh
        });
        let at = kept.iter().position(|k| Some(&*k.client) == client)?;
        Some(kept.remove(at).id)
    }

    // Первый из тех, кто сейчас ждёт: отошедшие место сохраняют, но очередь не держат.
    fn first(&self) -> Option<u64> {
        let away = |id: &u64| self.kept.iter().any(|k| k.id == *id);
        self.waiting.iter().copied().find(|id| !away(id))
    }
}

impl Queue {
    pub fn new() -> Self {
        // Два расчёта на одном ядре идут вдвое дольше каждый и вдвоём вытесняют базу из памяти. available_parallelism
        // видит и предел контейнера: у компании в облаке половина ядра.
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        Self::configured(
            crm_core::rate::setting("HEAVY_CONCURRENCY", cores.min(2) as f64),
            crm_core::rate::setting("HEAVY_PER_CLIENT", 1.),
        )
    }

    fn configured(concurrency: f64, per_client: f64) -> Self {
        Self(Arc::new(Mutex::new(State {
            concurrency,
            per_client,
            lag_until: Instant::now(),
            next: 0,
            waiting: VecDeque::new(),
            kept: Vec::new(),
            clients: HashMap::new(),
            running: 0,
        })))
    }

    pub fn lag(&self) {
        self.0.lock().unwrap().lag_until = Instant::now() + Duration::from_secs(2);
    }

    pub fn busy(&self) -> bool {
        Instant::now() < self.0.lock().unwrap().lag_until
    }

    // Немедленные отказы очереди без места в ней. Нужны и входу, который
    // отвечает на заведомо отвергаемый запрос и в очередь не встаёт.
    pub fn refusal(&self, client: Option<&str>) -> Option<Refused> {
        self.0.lock().unwrap().refusal(client)
    }

    // Поиск в списках ждёт общего места, но счётчик у него свой, вместе с /api/search.
    pub fn enter(&self, client: Option<&str>) -> Result<Ticket, Refused> {
        let mut s = self.0.lock().unwrap();
        if let Some(reason) = s.refusal(client) {
            return Err(reason);
        }
        if let Some(key) = client {
            *s.clients.entry(key.to_owned()).or_default() += 1;
        }
        let id = s.resume(client).unwrap_or_else(|| {
            s.next += 1;
            let id = s.next;
            s.waiting.push_back(id);
            id
        });
        Ok(Ticket {
            queue: self.clone(),
            id,
            client: client.map(str::to_owned),
            started: false,
        })
    }
}

impl Ticket {
    pub fn start(&mut self) -> bool {
        let mut s = self.queue.0.lock().unwrap();
        if self.started || s.running as f64 >= s.concurrency || s.first() != Some(self.id) {
            return false;
        }
        s.waiting.retain(|id| *id != self.id);
        self.started = true;
        s.running += 1;
        true
    }

    /// Уходит с отказом, но место в очереди остаётся за клиентом на KEEP.
    pub fn keep(self) {
        self.keep_until(Instant::now() + KEEP);
    }

    fn keep_until(self, until: Instant) {
        if let Some(client) = self.client.clone().filter(|_| !self.started) {
            let id = self.id;
            let mut s = self.queue.0.lock().unwrap();
            s.kept.push(Kept { client, id, until });
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut s = self.queue.0.lock().unwrap();
        if self.started {
            s.running -= 1
        } else {
            let State { waiting, kept, .. } = &mut *s;
            if !kept.iter().any(|k| k.id == self.id) {
                waiting.retain(|id| *id != self.id)
            }
        }
        if let Some(key) = &self.client {
            let n = s.clients.get_mut(key).unwrap();
            *n -= 1;
            if *n == 0 {
                s.clients.remove(key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fifo_counts_waiters_and_releases_cancelled() {
        let queue = Queue::configured(2., 1.);
        let mut a = queue.enter(Some("a")).unwrap();
        let mut b = queue.enter(None).unwrap();
        let c = queue.enter(Some("c")).unwrap();
        let mut d = queue.enter(Some("d")).unwrap();
        assert!(!b.start());
        assert!(a.start() && b.start());
        assert_eq!(queue.enter(Some("c")).err(), Some(Refused::Duplicate));
        assert_eq!(queue.refusal(Some("c")), Some(Refused::Duplicate));
        drop(c);
        // Проверка без входа не занимает ни места клиента, ни очереди.
        assert_eq!(queue.refusal(Some("c")), None);
        assert!(queue.enter(Some("c")).is_ok());
        assert!(!d.start());
        drop(a);
        assert!(d.start());
        queue.lag();
        assert_eq!(queue.enter(None).err(), Some(Refused::Busy));
        assert_eq!(queue.refusal(None), Some(Refused::Busy));
    }

    #[test]
    fn returning_client_keeps_the_place_and_blocks_nobody() {
        let queue = Queue::configured(1., 1.);
        let mut running = queue.enter(Some("a")).unwrap();
        assert!(running.start());
        queue.enter(Some("b")).unwrap().keep();
        let mut c = queue.enter(Some("c")).unwrap();
        // Вернулся до освобождения места: идёт раньше того, кто встал позже.
        let mut b = queue.enter(Some("b")).unwrap();
        drop(running);
        assert!(!c.start());
        assert!(b.start());
        // Ещё не вернулся: место достаётся следующему, очередь не стоит.
        let d = queue.enter(Some("d")).unwrap();
        let mut e = queue.enter(Some("e")).unwrap();
        c.keep();
        d.keep();
        drop(b);
        assert!(e.start());
        // Отошедшие помнят свой порядок.
        let mut d = queue.enter(Some("d")).unwrap();
        let mut c = queue.enter(Some("c")).unwrap();
        drop(e);
        assert!(!d.start());
        assert!(c.start());
        drop((c, d));
        let s = queue.0.lock().unwrap();
        assert!(s.waiting.is_empty() && s.kept.is_empty() && s.clients.is_empty());
    }

    #[test]
    fn expired_place_goes_to_the_back() {
        let queue = Queue::configured(1., 1.);
        queue.enter(Some("a")).unwrap().keep_until(Instant::now());
        let mut b = queue.enter(Some("b")).unwrap();
        let mut a = queue.enter(Some("a")).unwrap();
        assert!(!a.start());
        assert!(b.start());
        assert_eq!(queue.0.lock().unwrap().waiting.len(), 1);
        // Место без клиента хранить не для кого.
        drop((a, b));
        queue.enter(None).unwrap().keep();
        assert!(queue.0.lock().unwrap().waiting.is_empty());
    }
}
