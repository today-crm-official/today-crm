//! Доли байтов тел по классам. Неопознанные клиенты делят малую часть между
//! адресами, опознанные — большую между сотрудниками и ключами. Ни один
//! владелец и никакая толпа без входа не занимают того, что нужно остальным.
use super::*;
use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::sync::{Notify, oneshot};

/// Кто прислал тело: сотрудник или ключ после проверки по базе, иначе адрес.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Owner {
    name: String,
    known: bool,
}

impl Owner {
    pub(crate) fn known(name: &str) -> Self {
        // Корзина внешнего запроса MCP принадлежит тому же сотруднику.
        let name = name.strip_prefix("mcp:").unwrap_or(name);
        Self {
            name: name.to_owned(),
            known: !name.starts_with("ip:"),
        }
    }
    pub(crate) fn address(ip: &str) -> Self {
        Self {
            name: format!("ip:{ip}"),
            known: false,
        }
    }
    pub(crate) fn name(&self) -> &str {
        &self.name
    }
    pub(crate) fn is_known(&self) -> bool {
        self.known
    }
}

// Передача без кадров дольше секунды или медленнее 8 КиБ/с уступает первой.
// Новая передача первую секунду ещё не показала темпа и уступает второй.
const STALL: Duration = Duration::from_secs(1);
const FLOOR: usize = 8 * KIB;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Pace {
    Stalled,
    Fresh,
    Steady,
}

struct Transfer {
    holder: String,
    data: Vec<u8>,
    start: Instant,
    last: Instant,
    mark: (Instant, usize),
    slow: bool,
    // Сервер сам перестал читать: доля владельца занята. Такая передача
    // не считается остановившейся и не уступает место.
    waiting: bool,
    _signal: oneshot::Sender<()>,
}

impl Transfer {
    fn pace(&self, now: Instant) -> Pace {
        if self.waiting {
            Pace::Steady
        } else if self.slow || now.saturating_duration_since(self.last) >= STALL {
            Pace::Stalled
        } else if now.saturating_duration_since(self.start) < STALL {
            Pace::Fresh
        } else {
            Pace::Steady
        }
    }
}

type Rank = (Pace, std::cmp::Reverse<usize>, std::cmp::Reverse<Duration>);

#[derive(Default)]
struct State {
    used: usize,
    holders: BTreeMap<String, usize>,
    id: u64,
    transfers: BTreeMap<u64, Transfer>,
    closed: u64,
}

impl State {
    fn add(&mut self, holder: &str, n: usize) {
        self.used += n;
        if n > 0 {
            *self.holders.entry(holder.to_owned()).or_default() += n;
        }
    }
    fn sub(&mut self, holder: &str, n: usize) {
        self.used -= n;
        if n > 0 {
            let left = self.holders.get_mut(holder).unwrap();
            *left -= n;
            if *left == 0 {
                self.holders.remove(holder);
            }
        }
    }
    fn held(&self, holder: &str) -> usize {
        self.holders.get(holder).copied().unwrap_or_default()
    }
    fn remove(&mut self, id: u64) -> Option<Transfer> {
        let transfer = self.transfers.remove(&id)?;
        self.closed += 1;
        self.sub(&transfer.holder, transfer.data.capacity());
        Some(transfer)
    }
    fn rank(&self, t: &Transfer, now: Instant) -> Rank {
        (
            t.pace(now),
            std::cmp::Reverse(self.held(&t.holder)),
            std::cmp::Reverse(now.saturating_duration_since(t.last)),
        )
    }
    // Кого закрыть ради места. Порядок: остановившиеся, затем новые, затем
    // у кого больше байтов, затем кто дольше молчит. Идущую ровно не закрываем
    // никогда, и закрываем только того, кто в этом порядке хуже просящего.
    fn victim(&self, id: u64, now: Instant) -> Option<u64> {
        let own = self.rank(&self.transfers[&id], now);
        self.transfers
            .iter()
            .filter(|(other, t)| **other != id && t.pace(now) != Pace::Steady)
            .map(|(other, t)| (self.rank(t, now), *other))
            .min()
            .filter(|(rank, _)| *rank < own)
            .map(|(_, other)| other)
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Refusal {
    /// Места нет, и освободить его некем: решает ожидание или 503.
    Full,
    /// Сама передача шла медленнее всех или уже закрыта: 408.
    Slow,
    /// Длина превысила предел маршрута.
    Large,
}

pub(super) struct Share {
    total: usize,
    each: usize,
    state: Mutex<State>,
    freed: Notify,
}

/// Байты готового тела. Возвращаются доле при освобождении буфера.
pub(super) struct Held {
    share: &'static Share,
    holder: String,
    n: usize,
}

impl Drop for Held {
    fn drop(&mut self) {
        self.share.state.lock().unwrap().sub(&self.holder, self.n);
        self.share.freed.notify_waiters();
    }
}

impl Share {
    pub(super) const fn new(total: usize, each: usize) -> Self {
        Self {
            total,
            each,
            state: Mutex::new(State {
                used: 0,
                holders: BTreeMap::new(),
                id: 0,
                transfers: BTreeMap::new(),
                closed: 0,
            }),
            freed: Notify::const_new(),
        }
    }

    #[cfg(test)]
    pub(super) fn held_by(&self, holder: &str) -> usize {
        self.state.lock().unwrap().held(holder)
    }
    pub(super) fn used(&self) -> usize {
        self.state.lock().unwrap().used
    }
    pub(super) fn transfers(&self) -> usize {
        self.state.lock().unwrap().transfers.len()
    }
    pub(super) fn freed(&self) -> &Notify {
        &self.freed
    }

    // Готовое тело никого не вытесняет: его отправитель уже ничего не ждёт.
    pub(super) fn take(&'static self, holder: &str, n: usize) -> Option<Held> {
        let mut state = self.state.lock().unwrap();
        if state.held(holder) + n > self.each || state.used + n > self.total {
            return None;
        }
        state.add(holder, n);
        Some(Held {
            share: self,
            holder: holder.to_owned(),
            n,
        })
    }

    pub(super) fn open(&'static self, holder: &str, signal: oneshot::Sender<()>) -> Incoming {
        let now = Instant::now();
        let mut state = self.state.lock().unwrap();
        state.id += 1;
        let id = state.id;
        state.transfers.insert(
            id,
            Transfer {
                holder: holder.to_owned(),
                data: Vec::new(),
                start: now,
                last: now,
                mark: (now, 0),
                slow: false,
                waiting: false,
                _signal: signal,
            },
        );
        Incoming { share: self, id }
    }

    fn append(
        &self,
        id: u64,
        chunk: &[u8],
        limit: usize,
        declared: Option<usize>,
        now: Instant,
    ) -> Result<(), Refusal> {
        let mut state = self.state.lock().unwrap();
        let state = &mut *state;
        let transfer = state.transfers.get_mut(&id).ok_or(Refusal::Slow)?;
        if chunk.len() > limit - transfer.data.len().min(limit) {
            return Err(Refusal::Large);
        }
        let (len, before) = (transfer.data.len(), transfer.data.capacity());
        // Удвоение не выходит за объявленную длину: доля считает ёмкость,
        // а не обещание, и тело в 513 КиБ не держит целый мегабайт.
        let size = if len + chunk.len() > before {
            (len + chunk.len())
                .max(before * 2)
                .min(declared.unwrap_or(limit).clamp(len + chunk.len(), limit))
        } else {
            before
        };
        let holder = transfer.holder.clone();
        let extra = size - before;
        loop {
            let own = state.held(&holder) + extra > self.each;
            if !own && state.used + extra <= self.total {
                break;
            }
            // Свою долю владелец освобождает сам, когда его готовые тела
            // разобраны: свои передачи не закрываем, даже медленные. Под
            // нагрузкой пауза в секунду бывает и у честного отправителя.
            let victim = if own { None } else { state.victim(id, now) };
            let Some(victim) = victim else {
                // Закрыть некого: остановившийся просящий уходит сам, остальные
                // ждут места (опознанные) или получают отказ.
                if !own && state.transfers[&id].pace(now) == Pace::Stalled {
                    state.remove(id);
                    return Err(Refusal::Slow);
                }
                return Err(Refusal::Full);
            };
            state.remove(victim);
        }
        let transfer = state.transfers.get_mut(&id).unwrap();
        transfer.data.reserve_exact(size - len);
        transfer.data.extend_from_slice(chunk);
        let grown = transfer.data.capacity() - before;
        if transfer.waiting {
            // Время ожидания доли не идёт в темп отправителя.
            transfer.waiting = false;
            transfer.mark = (now, transfer.data.len() - chunk.len());
        }
        transfer.last = now;
        let window = now.saturating_duration_since(transfer.mark.0);
        if window >= STALL {
            let got = transfer.data.len() - transfer.mark.1;
            transfer.slow = (got as u128) * 1000 < FLOOR as u128 * window.as_millis();
            transfer.mark = (now, transfer.data.len());
        }
        state.add(&holder, grown);
        Ok(())
    }
}

/// Незавершённая передача. Таблица доли владеет буфером, чтобы закрытие
/// чужим запросом освобождало память сразу, а не когда проснётся задача.
pub(super) struct Incoming {
    share: &'static Share,
    id: u64,
}

impl Incoming {
    pub(super) fn append(
        &self,
        chunk: &[u8],
        limit: usize,
        declared: Option<usize>,
    ) -> Result<(), Refusal> {
        let before = self.share.state.lock().unwrap().closed;
        let result = self
            .share
            .append(self.id, chunk, limit, declared, Instant::now());
        // Закрытые передачи вернули байты: ждущие своей доли могут продолжить.
        // Без закрытий не будим никого, в том числе себя: иначе ожидание
        // места превращается в холостой цикл.
        if self.share.state.lock().unwrap().closed != before {
            self.share.freed.notify_waiters();
        }
        result
    }

    pub(super) fn wait(&self) {
        if let Some(t) = self.share.state.lock().unwrap().transfers.get_mut(&self.id) {
            t.waiting = true;
        }
    }

    // Байты остаются за владельцем: готовое тело держит ровно свою длину.
    pub(super) fn finish(self) -> Option<(Vec<u8>, Held)> {
        let share = self.share;
        let mut state = share.state.lock().unwrap();
        let mut transfer = state.transfers.remove(&self.id)?;
        let before = transfer.data.capacity();
        transfer.data.shrink_to_fit();
        let n = transfer.data.capacity();
        state.sub(&transfer.holder, before - n);
        drop(state);
        if before != n {
            share.freed.notify_waiters();
        }
        Some((
            transfer.data,
            Held {
                share,
                holder: transfer.holder,
                n,
            },
        ))
    }
}

impl Drop for Incoming {
    fn drop(&mut self) {
        if self.share.state.lock().unwrap().remove(self.id).is_some() {
            self.share.freed.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(share: &'static Share, holder: &str) -> (Incoming, oneshot::Receiver<()>) {
        let (signal, closed) = oneshot::channel();
        (share.open(holder, signal), closed)
    }
    fn gone(closed: &mut oneshot::Receiver<()>) -> bool {
        closed.try_recv() == Err(oneshot::error::TryRecvError::Closed)
    }
    fn age(share: &Share, t: &Incoming, start: Duration, last: Duration, slow: bool) {
        let mut state = share.state.lock().unwrap();
        let transfer = state.transfers.get_mut(&t.id).unwrap();
        let now = Instant::now();
        transfer.start = now - start;
        transfer.last = now - last;
        transfer.slow = slow;
    }

    #[test]
    fn strangers_never_take_an_identified_share() {
        static ANON: Share = Share::new(64, 32);
        static KNOWN: Share = Share::new(64, 32);
        let crowd = (0..8)
            .filter_map(|i| ANON.take(&format!("ip:{i}"), 16))
            .collect::<Vec<_>>();
        assert_eq!(crowd.len(), 4);
        assert!(ANON.take("ip:9", 1).is_none());
        // Один владелец не занимает больше своей доли, второй получает свою.
        let first = KNOWN.take("u:1", 32).unwrap();
        assert!(KNOWN.take("u:1", 1).is_none());
        let second = KNOWN.take("u:2", 32).unwrap();
        drop((crowd, first, second));
        assert_eq!((ANON.used(), KNOWN.used()), (0, 0));
        assert!(ANON.state.lock().unwrap().holders.is_empty());
    }

    #[test]
    fn stalled_then_fresh_then_largest_holder() {
        static POOL: Share = Share::new(100, 60);
        let sec = Duration::from_secs;
        // Честная передача идёт ровно уже три секунды.
        let (honest, mut honest_closed) = open(&POOL, "ip:honest");
        honest.append(&[0; 30], 1000, None).unwrap();
        age(&POOL, &honest, sec(3), Duration::ZERO, false);
        // Чужая остановилась, ещё одна только что пришла.
        let (stalled, mut stalled_closed) = open(&POOL, "ip:a");
        stalled.append(&[0; 30], 1000, None).unwrap();
        age(&POOL, &stalled, sec(5), sec(2), false);
        let (fresh, mut fresh_closed) = open(&POOL, "ip:b");
        fresh.append(&[0; 30], 1000, None).unwrap();
        // Четвёртой нужно 30: первой уходит остановившаяся.
        let (next, mut next_closed) = open(&POOL, "ip:c");
        next.append(&[0; 30], 1000, None).unwrap();
        assert!(gone(&mut stalled_closed));
        assert!(!gone(&mut honest_closed) && !gone(&mut fresh_closed));
        // Теперь остановившихся нет. Место уступает новая передача того,
        // у кого больше байтов, а не идущая ровно и не тот, кто просит.
        let (more, _more_closed) = open(&POOL, "ip:b");
        more.append(&[0; 20], 1000, None).unwrap();
        assert!(gone(&mut fresh_closed));
        assert!(!gone(&mut honest_closed) && !gone(&mut next_closed));
        // Когда остались только идущие ровно, новая передача отказа ждёт сама.
        age(&POOL, &next, sec(3), Duration::ZERO, false);
        age(&POOL, &more, sec(3), Duration::ZERO, false);
        let (late, _late_closed) = open(&POOL, "ip:d");
        assert_eq!(late.append(&[0; 30], 1000, None), Err(Refusal::Full));
        assert!(!gone(&mut honest_closed));
        // Медленная струйка считается остановившейся, даже если кадры идут.
        age(&POOL, &more, sec(3), Duration::ZERO, true);
        late.append(&[0; 30], 1000, None).unwrap();
        assert!(!gone(&mut honest_closed) && !gone(&mut next_closed));
        assert_eq!(more.append(&[0], 1000, None), Err(Refusal::Slow));
        drop((honest, stalled, fresh, next, more, late));
        assert_eq!((POOL.used(), POOL.transfers()), (0, 0));
    }

    #[test]
    fn own_share_closes_nobody_and_counts_real_bytes() {
        static POOL: Share = Share::new(1000, 100);
        let (other, mut other_closed) = open(&POOL, "u:2");
        other.append(&[0; 90], 1000, None).unwrap();
        age(
            &POOL,
            &other,
            Duration::from_secs(9),
            Duration::from_secs(8),
            false,
        );
        let (a, mut a_closed) = open(&POOL, "u:1");
        a.append(&[0; 60], 1000, None).unwrap();
        age(
            &POOL,
            &a,
            Duration::from_secs(4),
            Duration::from_secs(2),
            false,
        );
        let (b, _b_closed) = open(&POOL, "u:1");
        // Доля переполнена своя: ни своя медленная, ни чужая остановившаяся
        // передача не закрываются, просящий ждёт или получает отказ.
        assert_eq!(b.append(&[0; 60], 1000, None), Err(Refusal::Full));
        assert!(!gone(&mut a_closed) && !gone(&mut other_closed));
        // Объявленная длина ограничивает удвоение ёмкости.
        let (c, _c_closed) = open(&POOL, "u:3");
        c.append(&[0; 40], 1000, Some(70)).unwrap();
        c.append(&[0; 10], 1000, Some(70)).unwrap();
        assert_eq!(POOL.state.lock().unwrap().held("u:3"), 70);
        assert_eq!(c.append(&[0; 21], 70, Some(70)), Err(Refusal::Large));
        // Готовое тело держит свою длину, а не ёмкость роста.
        let (data, held) = c.finish().unwrap();
        assert_eq!((data.len(), held.n), (50, 50));
        assert_eq!(POOL.state.lock().unwrap().held("u:3"), 50);
        // Готовое тело не вытесняется: владелец сверх доли получает отказ.
        let ready = POOL.take("u:3", 50).unwrap();
        let (d, _d_closed) = open(&POOL, "u:3");
        assert_eq!(d.append(&[0; 1], 1000, None), Err(Refusal::Full));
        drop((other, a, b, d, held, ready));
        assert_eq!((POOL.used(), POOL.transfers()), (0, 0));
    }

    #[test]
    fn churn_of_new_connections_does_not_close_a_steady_upload() {
        static POOL: Share = Share::new(4096, 1024);
        let (honest, mut honest_closed) = open(&POOL, "ip:honest");
        honest.append(&[0; 100], 4096, Some(900)).unwrap();
        let mut held = Vec::new();
        for round in 0..200 {
            age(
                &POOL,
                &honest,
                Duration::from_millis(100 * round),
                Duration::ZERO,
                false,
            );
            let pair = open(&POOL, &format!("ip:{}", round % 7));
            // Нападающий присылает больше половины объявленного и молчит.
            let _ = pair.0.append(&[0; 520], 4096, Some(1000));
            held.push(pair);
            for (t, _) in &held {
                let mut state = POOL.state.lock().unwrap();
                if let Some(transfer) = state.transfers.get_mut(&t.id) {
                    transfer.last -= Duration::from_millis(100);
                    transfer.start -= Duration::from_millis(100);
                }
            }
            if round % 25 == 24 {
                honest.append(&[0; 100], 4096, Some(900)).unwrap();
            }
            assert!(!gone(&mut honest_closed), "круг {round}");
            assert!(POOL.used() <= 4096);
        }
        let (data, _held) = honest.finish().unwrap();
        assert_eq!(data.len(), 900);
    }
}
