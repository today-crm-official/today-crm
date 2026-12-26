//! Пока клиент передаёт тело, он занимает только свою долю и только тем, что
//! уже прислал. Место освобождает остановившаяся передача, а не самая старая.
use super::share::{Held, Owner, Refusal, Share};
use super::*;
use tokio::sync::oneshot;

const MIB: usize = MAX_JSON;
struct Class {
    large: Share,
    small: Share,
}
// Неопознанные: целое тело на адрес. Опознанные: два больших тела на владельца.
static SHARES: [Class; 2] = [
    Class {
        large: Share::new(4 * MIB, MIB),
        small: Share::new(256 * KIB, 64 * KIB),
    },
    Class {
        large: Share::new(16 * MIB, 2 * MIB),
        small: Share::new(MIB, 128 * KIB),
    },
];
// Короткая запись, пришедшая целиком с заголовками, не ждёт проверки сессии.
// Когда эта полоса занята, запись опознаётся и идёт в долю своего класса.
static LANE: Share = Share::new(256 * KIB, 256 * KIB);
pub(super) const TINY: usize = 1024;
// Опознанный клиент ждёт свою долю столько же, сколько запись у ворот.
pub(super) const PATIENCE: Duration = Duration::from_secs(90);

fn class(owner: &Owner) -> &'static Class {
    &SHARES[usize::from(owner.is_known())]
}

pub(super) fn usage() -> (usize, usize) {
    let mut sum = (LANE.used(), 0);
    for class in &SHARES {
        sum.0 += class.large.used() + class.small.used();
        sum.1 += class.large.transfers();
    }
    sum
}

// Буфер и его место в доле живут, пока жива последняя копия Bytes: Hyper
// Замок не нужен: доля выбрана до того, как байты стали общими.
struct Buffer {
    data: Vec<u8>,
    _held: Held,
    _turn: Option<Turn>,
}
type Turn = tokio::sync::OwnedSemaphorePermit;
impl AsRef<[u8]> for Buffer {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

fn wrap(data: Vec<u8>, held: Held, turn: Option<Turn>) -> Bytes {
    Bytes::from_owner(Buffer {
        data,
        _held: held,
        _turn: turn,
    })
}

fn place(owner: &Owner, n: usize) -> Option<Held> {
    let class = class(owner);
    if n <= SHORT
        && let Some(held) = class.small.take(owner.name(), n)
    {
        return Some(held);
    }
    class.large.take(owner.name(), n)
}

// Без места неопознанный получает отказ сразу, опознанный ждёт, пока
// освободится его доля: в руках у него одно тело, остальные ждут у отправителя.
async fn reserve(owner: &Owner, n: usize) -> Result<Held, StatusCode> {
    let end = tokio::time::Instant::now() + PATIENCE;
    let class = class(owner);
    loop {
        let large = class.large.freed().notified();
        let small = class.small.freed().notified();
        tokio::pin!(large, small);
        large.as_mut().enable();
        small.as_mut().enable();
        if let Some(held) = place(owner, n) {
            return Ok(held);
        }
        if !owner.is_known()
            || tokio::time::timeout_at(end, futures_util::future::select(large, small))
                .await
                .is_err()
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
}

// Целое тело держит ровно свою длину.
async fn settle(mut data: Vec<u8>, owner: &Owner, turn: Option<Turn>) -> Result<Bytes, StatusCode> {
    data.shrink_to_fit();
    let held = reserve(owner, data.capacity()).await?;
    Ok(wrap(data, held, turn))
}

// Исправленный текст живёт вместе с исходным буфером: место в доле и очередь адреса заняты до конца разбора.
pub(super) fn mended(data: Vec<u8>, source: Bytes) -> Bytes {
    struct Mended {
        data: Vec<u8>,
        _source: Bytes,
    }
    impl AsRef<[u8]> for Mended {
        fn as_ref(&self) -> &[u8] {
            &self.data
        }
    }
    Bytes::from_owner(Mended {
        data,
        _source: source,
    })
}

pub(super) async fn complete(data: Vec<u8>, owner: &Owner) -> Result<Bytes, StatusCode> {
    settle(data, owner, None).await
}

// Express дочитывает отвергнутое тело и оставляет соединение открытым.
// При раннем закрытии клиент получает EPIPE вместо ответа. Читаем без
// буфера и без мест в очередях. false означает обрыв или общий срок приёма.
pub(crate) async fn discard(req: &mut Request) -> bool {
    drain(std::mem::take(req.body_mut())).await
}

pub(crate) async fn drain(body: Body) -> bool {
    let mut frames = body.into_data_stream();
    timeout(RECEIVE, async {
        while let Some(frame) = frames.next().await {
            if frame.is_err() {
                return false;
            }
        }
        true
    })
    .await
    .unwrap_or(false)
}

async fn collect(req: &mut Request, owner: &Owner) -> Result<Bytes, StatusCode> {
    let declared = length(req.headers());
    // Опознанный владелец читает не больше двух тел сразу: обе передачи
    // помещаются в его долю, остальные ждут у отправителя, не отдав ни кадра.
    // Ждущих не больше WAITERS, дальше 503 сразу.
    let _reading = if owner.is_known() {
        let end = tokio::time::Instant::now() + PATIENCE;
        Some(admission::line(&format!("{}#read", owner.name()), Some(end)).await?)
    } else {
        None
    };
    // У адреса без входа одно тело за раз, от первого байта до освобождения
    // буфера. Остальные его запросы ждут у отправителя и ничего не держат:
    // так двадцать входов с одного адреса проходят, как в Node, по очереди.
    // Держатель очереди, который молчит или ползёт, уступает её ждущему
    // (см. frame), поэтому одно соединение с длиной без тела не держит адрес.
    let line = (!owner.is_known()).then(|| format!("{}#body", owner.name()));
    let turn = match &line {
        Some(name) => Some(admission::line(name, None).await?),
        None => None,
    };
    let began = tokio::time::Instant::now();
    let mut stream = std::mem::take(req.body_mut()).into_data_stream();
    let Some(first) = frame(&mut stream, line.as_deref(), began, 0).await? else {
        return settle(Vec::new(), owner, turn).await;
    };
    let first = first.map_err(|_| StatusCode::BAD_REQUEST)?;
    if first.len() > MAX_JSON {
        *req.body_mut() = Body::from_stream(stream);
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    if declared == Some(first.len()) {
        // Кадр переходит в буфер без второй копии: пока опознанный ждёт
        // места в доле (до 90 с), в памяти одно тело, а не кадр и его копия.
        return settle(Vec::from(first), owner, turn).await;
    }
    let (signal, mut evicted) = oneshot::channel();
    let class = class(owner);
    let share = &class.large;
    let transfer = share.open(owner.name(), signal);
    let end = tokio::time::Instant::now() + PATIENCE;
    let mut next = Some(first);
    let mut received = 0;
    loop {
        if let Some(chunk) = next.take() {
            received += chunk.len();
            if received > MAX_JSON {
                // Остаток слишком длинного потока дочитает отказ, уже без буфера.
                *req.body_mut() = Body::from_stream(stream);
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            loop {
                let freed = share.freed().notified();
                tokio::pin!(freed);
                freed.as_mut().enable();
                match transfer.append(&chunk, MAX_JSON, declared) {
                    Ok(()) => break,
                    Err(Refusal::Large) => {
                        *req.body_mut() = Body::from_stream(stream);
                        return Err(StatusCode::PAYLOAD_TOO_LARGE);
                    }
                    Err(Refusal::Slow) => return Err(StatusCode::REQUEST_TIMEOUT),
                    // Опознанный клиент не читает сокет дальше, пока занята его
                    // доля: остаток тела ждёт у отправителя, а не в памяти входа.
                    Err(Refusal::Full) if owner.is_known() => {
                        transfer.wait();
                        tokio::select! {
                            biased;
                            _ = &mut evicted => return Err(StatusCode::REQUEST_TIMEOUT),
                            wait = tokio::time::timeout_at(end, freed) => if wait.is_err() {
                                return Err(StatusCode::SERVICE_UNAVAILABLE);
                            },
                        }
                    }
                    Err(Refusal::Full) => return Err(StatusCode::SERVICE_UNAVAILABLE),
                }
            }
            if declared == Some(received) {
                return finish(transfer, class, owner, turn);
            }
        }
        let arrived = tokio::select! {
            biased;
            _ = &mut evicted => return Err(StatusCode::REQUEST_TIMEOUT),
            got = frame(&mut stream, line.as_deref(), began, received) => got?,
        };
        let Some(chunk) = arrived else {
            return finish(transfer, class, owner, turn);
        };
        next = Some(chunk.map_err(|_| StatusCode::BAD_REQUEST)?);
    }
}

// Держатель очереди адреса без входа уступает её, если кто-то из того же
// адреса ждёт, а сам он молчит дольше YIELD или с начала своей очереди шлёт
// медленнее 8 КиБ/с. Раньше соединение с Content-Length без тела держало
// очередь до общего срока 300 с, и все тела адреса получали 408.
const YIELD: Duration = Duration::from_secs(2);
const TICK: Duration = Duration::from_millis(250);
const FLOOR: u128 = 8 * KIB as u128;

async fn frame<S: futures_util::Stream + Unpin>(
    stream: &mut S,
    line: Option<&str>,
    began: tokio::time::Instant,
    received: usize,
) -> Result<Option<S::Item>, StatusCode> {
    let Some(line) = line else {
        return Ok(stream.next().await);
    };
    let silent = tokio::time::Instant::now();
    loop {
        tokio::select! {
            item = stream.next() => return Ok(item),
            _ = tokio::time::sleep(TICK) => {
                let now = tokio::time::Instant::now();
                let slow = now - began >= YIELD
                    && (received as u128) * 1000 < FLOOR * (now - began).as_millis();
                if (now - silent >= YIELD || slow) && admission::waiting(line) > 0 {
                    return Err(StatusCode::REQUEST_TIMEOUT);
                }
            }
        }
    }
}

fn finish(
    transfer: share::Incoming,
    class: &'static Class,
    owner: &Owner,
    turn: Option<Turn>,
) -> Result<Bytes, StatusCode> {
    let (data, mut held) = transfer.finish().ok_or(StatusCode::REQUEST_TIMEOUT)?;
    // Короткое тело уходит в малую долю и не держит место больших.
    if data.len() <= SHORT
        && let Some(small) = class.small.take(owner.name(), data.len())
    {
        held = small;
    }
    Ok(wrap(data, held, turn))
}

// Тело до 1 КиБ, пришедшее целиком первым кадром. None оставляет запрос
// нетронутым: его прочитает обычный приём после опознания отправителя.
// Пока первый кадр не пришёл, запрос ничего не держит, кроме сокета.
pub(super) async fn tiny(req: &mut Request) -> Result<Option<Bytes>, StatusCode> {
    let Some(declared) = length(req.headers()).filter(|n| *n <= TINY) else {
        return Ok(None);
    };
    let mut stream = std::mem::take(req.body_mut()).into_data_stream();
    let first = match timeout(RECEIVE, stream.next()).await {
        Err(_) => return Err(StatusCode::REQUEST_TIMEOUT),
        Ok(Some(Ok(first))) => first,
        Ok(Some(Err(_))) => return Err(StatusCode::BAD_REQUEST),
        Ok(None) => Bytes::new(),
    };
    if first.len() == declared
        && let Some(held) = LANE.take("", declared)
    {
        return Ok(Some(wrap(first.to_vec(), held, None)));
    }
    *req.body_mut() = Body::from_stream(futures_util::stream::iter([Ok(first)]).chain(stream));
    Ok(None)
}

pub(super) async fn read(
    req: &mut Request,
    duration: Duration,
    owner: &Owner,
) -> Result<Bytes, StatusCode> {
    timeout(duration, collect(req, owner))
        .await
        .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(body: Body, length: Option<usize>) -> Request {
        let mut req = Request::new(body);
        if let Some(n) = length {
            req.headers_mut()
                .insert(header::CONTENT_LENGTH, n.to_string().parse().unwrap());
        }
        req
    }

    #[tokio::test]
    async fn deadline_does_not_restart_on_progress() {
        let stream = futures_util::stream::unfold(0, |n| async move {
            tokio::time::sleep(Duration::from_millis(2)).await;
            Some((Ok::<_, std::io::Error>(Bytes::from_static(b"x")), n + 1))
        });
        let mut req = Request::new(Body::from_stream(stream));
        let owner = Owner::known("u:deadline");
        assert_eq!(
            read(&mut req, Duration::from_millis(30), &owner)
                .await
                .unwrap_err(),
            StatusCode::REQUEST_TIMEOUT
        );
        assert_eq!(SHARES[1].large.held_by(owner.name()), 0);
    }

    // Толпа без входа занимает только свою часть. Опознанному владельцу
    // хватает места, а сверх своей доли он ждёт, а не получает отказ.
    #[tokio::test]
    async fn classes_are_separate_and_an_owner_waits_for_its_own_share() {
        let body = || Body::from(vec![b' '; MIB]);
        let mut crowd = Vec::new();
        for i in 0..8 {
            let owner = Owner::address(&format!("crowd-{i}"));
            let mut req = request(body(), Some(MIB));
            crowd.push(read(&mut req, RECEIVE, &owner).await);
        }
        assert_eq!(crowd.iter().filter(|r| r.is_ok()).count(), 4);
        // Второе тело того же адреса ждёт своей очереди, не прочитав ни байта.
        let same = Owner::address("crowd-0");
        let mut req = request(body(), Some(MIB));
        assert!(
            timeout(Duration::from_millis(20), read(&mut req, RECEIVE, &same))
                .await
                .is_err()
        );
        let user = Owner::known("u:share-test");
        let mut held = Vec::new();
        for _ in 0..2 {
            let mut req = request(body(), Some(MIB));
            held.push(read(&mut req, RECEIVE, &user).await.unwrap());
        }
        let mut third = request(body(), Some(MIB));
        let mut waiting = Box::pin(read(&mut third, RECEIVE, &user));
        assert!(
            timeout(Duration::from_millis(20), &mut waiting)
                .await
                .is_err()
        );
        held.pop();
        assert_eq!(waiting.await.unwrap().len(), MIB);
        drop((crowd, held, third));
        assert_eq!(SHARES[1].large.held_by(user.name()), 0);
    }

    // Соединение с длиной 2000 и без тела держит очередь адреса, только пока
    // никто не ждёт. Пришёл второй запрос того же адреса — молчащий получает
    // 408 не позже чем через YIELD + TICK, второй читается сразу.
    #[tokio::test]
    async fn stalled_holder_yields_the_address_turn() {
        let owner = Owner::address("yield-test");
        let silent = futures_util::stream::pending::<Result<Bytes, std::io::Error>>();
        let mut stalled = request(Body::from_stream(silent), Some(2000));
        let mut holder = Box::pin(read(&mut stalled, RECEIVE, &owner));
        assert!(timeout(YIELD + TICK, &mut holder).await.is_err());
        let mut lead = request(Body::from(vec![b' '; 2000]), Some(2000));
        let started = tokio::time::Instant::now();
        let (stalled, lead) = tokio::join!(holder, read(&mut lead, RECEIVE, &owner));
        assert_eq!(stalled.unwrap_err(), StatusCode::REQUEST_TIMEOUT);
        assert_eq!(lead.unwrap().len(), 2000);
        assert!(started.elapsed() <= TICK * 2);
    }

    #[tokio::test]
    async fn short_lane_and_split_body() {
        let text = br#"{"theme":"auto"}"#;
        let mut req = request(Body::from(text.as_slice()), Some(text.len()));
        let before = LANE.used();
        let bytes = tiny(&mut req).await.unwrap().unwrap();
        assert_eq!(bytes, text.as_slice());
        assert_eq!(LANE.used(), before + text.len());
        drop(bytes);
        assert_eq!(LANE.used(), before);
        let user = Owner::known("u:lane-test");
        // Неполный первый кадр остаётся в запросе целиком.
        let parts = futures_util::stream::iter([Ok::<_, std::io::Error>("{\"a\""), Ok(":1}")]);
        let mut req = request(Body::from_stream(parts), Some(7));
        assert!(tiny(&mut req).await.unwrap().is_none());
        let bytes = read(&mut req, RECEIVE, &user).await.unwrap();
        assert_eq!(bytes, br#"{"a":1}"#.as_slice());
        assert_eq!(SHARES[1].small.held_by(user.name()), 7);
        let mut long = request(Body::from(vec![b' '; TINY + 1]), Some(TINY + 1));
        assert!(tiny(&mut long).await.unwrap().is_none());
    }
}
