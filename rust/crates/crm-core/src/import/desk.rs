//! Кто сейчас считает: одна задача в работе, очередь ограничена, у сотрудника не
//! больше одной задачи. Сам процесс расчёта ведёт
//! crm-server. Место занимают внутри транзакции, которая меняет статус плана:
//! откат транзакции возвращает место вместе со статусом.
use super::Job;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::sync::watch;

pub struct Desk {
    state: Mutex<State>,
    waiting: usize,
}

#[derive(Default)]
struct State {
    // Работающая задача и ждущие вместе.
    total: usize,
    users: HashSet<i64>,
    running: HashMap<(i64, bool), watch::Receiver<()>>,
}

impl Default for Desk {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            waiting: setting("IMPORT_POOL_WAITING", 2) as usize,
        }
    }
}

/// Настройки пула читаются, как Number.parseInt в Node: только ведущие цифры.
pub fn setting(name: &str, fallback: u64) -> u64 {
    let raw = std::env::var(name).unwrap_or_default();
    let raw = raw.trim_start();
    let raw = raw.strip_prefix('+').unwrap_or(raw);
    let end = raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len());
    raw[..end]
        .parse()
        .ok()
        .filter(|n| *n > 0)
        .unwrap_or(fallback)
}

impl Desk {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn full(&self) -> bool {
        self.state().total > self.waiting
    }

    pub(super) fn busy(&self, user: i64) -> bool {
        self.state().users.contains(&user)
    }

    pub(super) fn follow(&self, plan: i64, apply: bool) -> Option<watch::Receiver<()>> {
        self.state().running.get(&(plan, apply)).cloned()
    }

    pub fn running(&self, plan: i64, apply: bool) -> bool {
        self.state().running.contains_key(&(plan, apply))
    }

    // Проверки full и busy делает маршрут: он единственный занимает места, и все
    // такие маршруты идут через один поток писателя.
    pub(super) fn enter(self: &Arc<Self>, user: i64, plan: i64, apply: bool) -> Ticket {
        let (done, wait) = watch::channel(());
        let mut state = self.state();
        state.total += 1;
        state.users.insert(user);
        state.running.insert((plan, apply), wait);
        Ticket {
            desk: self.clone(),
            user,
            key: (plan, apply),
            _done: done,
        }
    }
}

/// Место задачи. Пока оно живо, расчёт считается идущим. Drop освобождает
/// сотрудника и очередь, а следом (закрытием канала) будит ждущие ответы.
pub struct Ticket {
    desk: Arc<Desk>,
    user: i64,
    key: (i64, bool),
    _done: watch::Sender<()>,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut state = self.desk.state();
        state.total -= 1;
        state.users.remove(&self.user);
        state.running.remove(&self.key);
    }
}

/// Что сделать после COMMIT: поставить задачу (один раз) и дождаться её конца.
pub struct Launch {
    pub plan: i64,
    pub user: i64,
    pub apply: bool,
    // Опрос уже идущей задачи. Первому ответу применения Node даёт 409 при
    // отказе, повторному — просто план.
    pub polled: bool,
    done: watch::Receiver<()>,
    work: Mutex<Option<(Job, Ticket)>>,
}

impl Launch {
    pub(super) fn start(job: Job, ticket: Ticket) -> Self {
        Self {
            plan: job.plan_id,
            user: ticket.user,
            apply: job.apply,
            polled: false,
            done: ticket._done.subscribe(),
            work: Mutex::new(Some((job, ticket))),
        }
    }

    pub(super) fn poll(plan: i64, user: i64, apply: bool, done: watch::Receiver<()>) -> Self {
        Self {
            plan,
            user,
            apply,
            polled: true,
            done,
            work: Mutex::default(),
        }
    }

    pub fn work(&self) -> Option<(Job, Ticket)> {
        self.work.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Ждёт конца задачи: Ticket освобождён.
    pub async fn finished(&mut self) {
        while self.done.changed().await.is_ok() {}
    }
}

#[test]
fn seats_are_freed_and_waiters_woken() {
    let desk = Arc::new(Desk {
        state: Mutex::default(),
        waiting: 1,
    });
    let first = desk.enter(1, 10, false);
    assert!(!desk.full() && desk.busy(1) && desk.running(10, false) && !desk.running(10, true));
    let second = desk.enter(2, 11, true);
    assert!(desk.full());
    let wait = desk.follow(10, false).unwrap();
    assert!(wait.has_changed().is_ok());
    drop(first);
    assert!(wait.has_changed().is_err());
    assert!(!desk.full() && !desk.busy(1) && desk.follow(10, false).is_none());
    drop(second);
    assert_eq!(desk.state().total, 0);
}
