//! Пока клиент не читает, Hyper может уже забрать последнее тело.
//! Ограничиваем ожидание записи прямо в сокет, без срока на расчёт и CSV.
use std::{
    io::{self, IoSlice},
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    time::{Instant, Sleep, sleep_until},
};

// Срок действует, только пока Hyper держит байты поисковой выдачи.
// Для следующего ответа на том же keep-alive он уже недействителен.
#[derive(Clone)]
pub(crate) struct Delivery {
    pub body: Weak<()>,
    pub until: Instant,
}
#[derive(Clone, Default)]
pub(super) struct Watch(Arc<Mutex<Vec<Delivery>>>);

impl Watch {
    pub fn start(&self, delivery: Option<Delivery>) {
        // Следующий ответ при конвейерной обработке HTTP/1 не отменяет
        // срок предыдущего, если его байты ещё находятся в очереди Hyper.
        let mut pending = self.0.lock().unwrap();
        pending.retain(|d| d.body.strong_count() > 0);
        pending.extend(delivery);
    }

    fn deadline(&self) -> Option<Instant> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|d| d.body.strong_count() > 0)
            .map(|d| d.until)
    }
}

pub(super) struct Socket {
    watch: Watch,
    stream: TcpStream,
    blocked: Option<Pin<Box<Sleep>>>,
}

impl Socket {
    pub fn new(stream: TcpStream, watch: Watch) -> Self {
        Self {
            stream,
            watch,
            blocked: None,
        }
    }

    fn write(
        &mut self,
        cx: &mut Context<'_>,
        send: impl FnOnce(Pin<&mut TcpStream>, &mut Context<'_>) -> Poll<io::Result<usize>>,
    ) -> Poll<io::Result<usize>> {
        let deadline = self.watch.deadline();
        let Some(until) = deadline else {
            self.blocked = None;
            return send(Pin::new(&mut self.stream), cx);
        };
        let timer = self.blocked.get_or_insert_with(|| {
            Box::pin(sleep_until(
                until.min(Instant::now() + Duration::from_secs(10)),
            ))
        });
        if Instant::now() >= until || timer.as_mut().poll(cx).is_ready() {
            // Обычное закрытие оставляет непрочитанные мегабайты в очереди
            // TCP (FIN_WAIT1). По истечении срока отбрасываем и их.
            let _ = self.stream.set_zero_linger();
            return Poll::Ready(Err(io::ErrorKind::TimedOut.into()));
        }
        let result = send(Pin::new(&mut self.stream), cx);
        if result.is_ready() {
            self.blocked = None;
        }
        result
    }
}
impl AsyncRead for Socket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}
impl AsyncWrite for Socket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.write(cx, |stream, cx| stream.poll_write(cx, buf))
    }
    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }
    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.write(cx, |stream, cx| stream.poll_write_vectored(cx, bufs))
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[test]
fn pipeline_respects_the_lifetime_of_each_response() {
    let watch = Watch::default();
    let a = Arc::new(());
    let b = Arc::new(());
    let first = Instant::now();
    let second = first + Duration::from_secs(5);
    watch.start(Some(Delivery {
        body: Arc::downgrade(&a),
        until: first,
    }));
    watch.start(None);
    watch.start(Some(Delivery {
        body: Arc::downgrade(&b),
        until: second,
    }));
    assert_eq!(watch.deadline(), Some(first));
    drop(a);
    assert_eq!(watch.deadline(), Some(second));
    drop(b);
    assert_eq!(watch.deadline(), None);
}
