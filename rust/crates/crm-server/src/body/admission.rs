//! Один большой запрос клиента может стоять в общей очереди. Следующий
//! ждёт своей очереди у клиента и не обходит ожидающих других сотрудников.
use super::*;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, Weak},
};
use tokio::sync::OwnedSemaphorePermit;

type Clients = Mutex<HashMap<String, Weak<Semaphore>>>;
static CLIENTS: LazyLock<Clients> = LazyLock::new(Clients::default);
static MEDIUM: Semaphore = Semaphore::const_new(8 * KIB);

pub(crate) struct Lease {
    _global: Option<Permit>,
    _client: Option<OwnedSemaphorePermit>,
}

impl Lease {
    // Очередь сотрудника нужна, пока тело ещё не стало деревом.
    pub(crate) fn release_turn(&mut self) {
        self._client = None;
    }
    // Лишнее после разбора возвращаем в пул сразу, не дожидаясь конца вызова.
    pub(crate) fn shrink(&mut self, keep: usize) {
        if let Some(global) = &mut self._global
            && global.num_permits() > keep
        {
            drop(global.split(global.num_permits() - keep));
        }
    }
}

// Сколько запросов ждут очереди чтения владельца или адреса. Ждущий не
// держит тела в долях, но держит сокет, буфер чтения hyper (max_buf_size
// 32 КиБ) и буферы ядра. Поэтому ждущих у одного владельца или адреса не
// больше WAITERS, остальным 503 сразу. 32 — запас над всплеском 30 запросов
// корзины Node (comms и сотрудники) и над двадцатью входами одного адреса
// из password-checks.
pub(super) const WAITERS: usize = 32;
static WAITING: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Mutex::default);

struct Waiting(String);
impl Drop for Waiting {
    fn drop(&mut self) {
        let mut waiting = WAITING.lock().unwrap();
        if let Some(n) = waiting.get_mut(&self.0) {
            *n -= 1;
            if *n == 0 {
                waiting.remove(&self.0);
            }
        }
    }
}

pub(super) fn waiting(line: &str) -> usize {
    WAITING
        .lock()
        .unwrap()
        .get(line)
        .copied()
        .unwrap_or_default()
}

// Очередь чтения тела. Без свободного места встаём в очередь, если в ней
// меньше WAITERS ждущих, иначе сразу 503. deadline None — ждём, сколько
// позволит общий срок приёма тела.
pub(super) async fn line(
    name: &str,
    deadline: Option<tokio::time::Instant>,
) -> Result<OwnedSemaphorePermit, StatusCode> {
    let queue = queue(name);
    if let Ok(turn) = queue.clone().try_acquire_owned() {
        return Ok(turn);
    }
    let _waiting = {
        let mut waiting = WAITING.lock().unwrap();
        let n = waiting.entry(name.to_owned()).or_default();
        if *n >= WAITERS {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        *n += 1;
        Waiting(name.to_owned())
    };
    let turn = queue.acquire_owned();
    match deadline {
        Some(end) => tokio::time::timeout_at(end, turn)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
        None => turn.await,
    }
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

pub(super) fn queue(client: &str) -> Arc<Semaphore> {
    let permits = if client.ends_with("#read") { 2 } else { 1 };
    let mut clients = CLIENTS.lock().unwrap();
    if let Some(queue) = clients.get(client).and_then(Weak::upgrade) {
        return queue;
    }
    clients.retain(|_, q| q.strong_count() > 0);
    let queue = Arc::new(Semaphore::new(permits));
    clients.insert(client.into(), Arc::downgrade(&queue));
    queue
}

async fn acquire(
    client: Option<&str>,
    pool: &'static Semaphore,
    price: usize,
    wait: Duration,
) -> Option<Lease> {
    let queue = client.map(|c| queue(c.strip_prefix("mcp:").unwrap_or(c)));
    if wait.is_zero() {
        let turn = match queue {
            Some(q) => Some(q.try_acquire_owned().ok()?),
            None => None,
        };
        return Some(Lease {
            _global: Some(pool.try_acquire_many(price as u32).ok()?),
            _client: turn,
        });
    }
    let end = tokio::time::Instant::now() + wait;
    let turn = if let Some(queue) = queue {
        Some(
            tokio::time::timeout_at(end, queue.acquire_owned())
                .await
                .ok()?
                .ok()?,
        )
    } else {
        None
    };
    let global = tokio::time::timeout_at(end, pool.acquire_many(price as u32))
        .await
        .ok()?
        .ok()?;
    Some(Lease {
        _global: Some(global),
        _client: turn,
    })
}

pub(crate) async fn tree(
    n: usize,
    client: Option<&str>,
    immediate: bool,
    paid: usize,
) -> Option<Lease> {
    // Вложенная запись MCP строит дерево из того, что внешний вызов уже
    // разобрал и оплатил: второй раз её не учитываем.
    if n <= paid {
        return Some(Lease {
            _global: None,
            _client: None,
        });
    }
    let pool = match n {
        0..=64 => &SHORT_TREE,
        65..=2048 => &MEDIUM,
        _ => &TREE,
    };
    let wait = if immediate { Duration::ZERO } else { WAIT };
    acquire(client.filter(|_| n > 64), pool, n, wait).await
}

pub(super) fn free() -> [usize; 3] {
    [
        TREE.available_permits(),
        SHORT_TREE.available_permits(),
        MEDIUM.available_permits(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn client_queue_precedes_global_queue() {
        static TEST: Semaphore = Semaphore::const_new(2);
        let first = acquire(Some("u:test"), &TEST, 1, WAIT).await.unwrap();
        let mut second = Box::pin(acquire(Some("mcp:u:test"), &TEST, 1, WAIT));
        assert!(
            timeout(Duration::from_millis(5), &mut second)
                .await
                .is_err()
        );
        let other = acquire(Some("u:other"), &TEST, 1, Duration::ZERO)
            .await
            .unwrap();
        drop(first);
        assert!(second.await.is_some());
        drop(other);
        assert_eq!(TEST.available_permits(), 2);
    }

    // Сверх WAITERS ждущих очередь чтения отвечает 503 сразу, а освободившийся
    // ждущий возвращает своё место в счёте.
    #[tokio::test]
    async fn readers_beyond_the_cap_are_refused_at_once() {
        // У чтения владельца два места: оба заняты.
        let name = "u:line-test#read";
        let held = (
            line(name, None).await.unwrap(),
            line(name, None).await.unwrap(),
        );
        let mut parked = Vec::new();
        for _ in 0..WAITERS {
            let mut wait = Box::pin(line(name, None));
            assert!(timeout(Duration::from_millis(1), &mut wait).await.is_err());
            parked.push(wait);
        }
        assert_eq!(waiting(name), WAITERS);
        assert_eq!(
            line(name, None).await.unwrap_err(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        drop(parked.pop());
        assert_eq!(waiting(name), WAITERS - 1);
        drop(held);
        let next = parked.remove(0).await.unwrap();
        assert_eq!(waiting(name), WAITERS - 2);
        drop((next, parked));
        assert_eq!(waiting(name), 0);
    }

    // Вызов MCP после разбора отдаёт лишнее и очередь, а вложенная запись
    // в пределах оплаченного не берёт нового резерва даже из пустого пула.
    #[tokio::test]
    async fn mcp_reservation_shrinks_and_pays_the_nested_tree_once() {
        let before = TREE.available_permits();
        let mut outer = tree(24 * KIB, Some("u:paid-test"), false, 0).await.unwrap();
        assert_eq!(TREE.available_permits(), before - 24 * KIB);
        // Вложенная запись с оценкой 12 МиБ при занятых 24 из 32 не поместилась бы.
        let nested = tree(12 * KIB, None, true, 12 * KIB).await.unwrap();
        assert_eq!(TREE.available_permits(), before - 24 * KIB);
        drop(nested);
        assert!(tree(12 * KIB, None, true, 0).await.is_none());
        // Пока очередь занята, вторая большая запись того же сотрудника ждёт.
        let mut same = Box::pin(tree(4 * KIB, Some("u:paid-test"), false, 0));
        assert!(timeout(Duration::from_millis(5), &mut same).await.is_err());
        outer.shrink(13 * KIB);
        outer.release_turn();
        let same = same.await.unwrap();
        assert_eq!(TREE.available_permits(), before - 17 * KIB);
        drop((outer, same));
        assert_eq!(TREE.available_permits(), before);
    }
}
