//! Ошибки переезда с теми же различиями, что в Node: AmoError (временная, soft, предел размера),
//! AmoAuthError, BadAccountUrl, ProxyError, ExportDiskError, а также отмена и общий срок.
use std::{
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// Источник не принял токен или вебхук (AmoAuthError).
    Auth { text: String, status: Option<u16> },
    /// Источник ответил отказом или не ответил (AmoError).
    Source(Failure),
    /// Адрес аккаунта или вебхук не подходит (BadAccountUrl).
    BadUrl(String),
    /// Токен пустой или с лишними символами.
    BadToken,
    /// Прокси облака: 403 — адрес запрещён, иначе прокси недоступен.
    Proxy(Option<u16>),
    /// Диск CRM. В тексте нет пути, код — как в Node (ENOSPC, EACCES…).
    Disk { text: String, code: String },
    /// Отмена или общий срок вызова.
    Stopped(Stop),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Failure {
    pub text: String,
    pub status: Option<u16>,
    /// Источник не ответил: повтор позже может пройти.
    pub transient: bool,
    /// Отказ не про сам файл: следующий проход выгрузки спросит его снова.
    pub soft: bool,
    /// Файл больше предела.
    pub too_big: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    Cancelled,
    Deadline,
}

impl Error {
    pub fn source(text: impl Into<String>) -> Self {
        Self::Source(Failure {
            text: text.into(),
            ..Failure::default()
        })
    }
    pub fn answered(text: impl Into<String>, status: u16) -> Self {
        Self::Source(Failure {
            text: text.into(),
            status: Some(status),
            ..Failure::default()
        })
    }
    pub fn transient(text: impl Into<String>, status: Option<u16>) -> Self {
        Self::Source(Failure {
            text: text.into(),
            status,
            transient: true,
            ..Failure::default()
        })
    }
    pub fn soft(text: impl Into<String>, status: Option<u16>) -> Self {
        Self::Source(Failure {
            text: text.into(),
            status,
            soft: true,
            ..Failure::default()
        })
    }
    pub fn too_big(text: impl Into<String>) -> Self {
        Self::Source(Failure {
            text: text.into(),
            too_big: true,
            ..Failure::default()
        })
    }
    pub fn disk(error: &std::io::Error) -> Self {
        let code = code(error);
        Self::Disk {
            text: format!(
                "Выгрузка остановилась: на диске CRM нет места или нет доступа к папке выгрузки ({code}). \
                 Освободите место и повторите выгрузку: она продолжится с того же места"
            ),
            code,
        }
    }
}
impl From<std::io::Error> for Error {
    // Ошибки ввода-вывода сюда приходят только с диска: сетевые разбирает egress.
    fn from(error: std::io::Error) -> Self {
        Self::disk(&error)
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Auth { text, .. } | Self::BadUrl(text) | Self::Disk { text, .. } => text,
            Self::Source(failure) => &failure.text,
            Self::BadToken => "Нужен токен ОМА",
            Self::Proxy(Some(403)) => {
                "Прокси облака запретил адрес переезда (403). Обратитесь к администратору облака"
            }
            Self::Proxy(_) => {
                "Прокси облака не смог подключиться к сервису переезда. Повторите позже или обратитесь к администратору облака"
            }
            Self::Stopped(Stop::Cancelled) => "Переезд отменён",
            Self::Stopped(Stop::Deadline) => "Срок вызова источника вышел",
        })
    }
}
impl std::error::Error for Error {}

/// Код ошибки системы, как error.code в Node.
pub fn code(error: &std::io::Error) -> String {
    let Some(n) = error.raw_os_error() else {
        return match error.kind() {
            std::io::ErrorKind::TimedOut => "ETIMEDOUT",
            std::io::ErrorKind::UnexpectedEof => "ECONNRESET",
            _ => "EIO",
        }
        .into();
    };
    match n {
        libc::ENOSPC => "ENOSPC",
        libc::EDQUOT => "EDQUOT",
        libc::EACCES => "EACCES",
        libc::EPERM => "EPERM",
        libc::EROFS => "EROFS",
        libc::EIO => "EIO",
        libc::EMFILE => "EMFILE",
        libc::ENFILE => "ENFILE",
        libc::ENOENT => "ENOENT",
        libc::ECONNREFUSED => "ECONNREFUSED",
        libc::ECONNRESET => "ECONNRESET",
        libc::EPIPE => "EPIPE",
        libc::ETIMEDOUT => "ETIMEDOUT",
        libc::ENETUNREACH => "ENETUNREACH",
        libc::EHOSTUNREACH => "EHOSTUNREACH",
        n => return format!("errno {n}"),
    }
    .into()
}

/// Сигнал отмены с необязательным сроком. Копии делят одну отмену: until() даёт свой срок
/// одному шагу, не трогая остальные.
#[derive(Clone, Debug)]
pub struct Cancel {
    flag: Arc<watch::Sender<bool>>,
    until: Option<Instant>,
}
impl Default for Cancel {
    fn default() -> Self {
        Self {
            flag: Arc::new(watch::Sender::new(false)),
            until: None,
        }
    }
}
impl Cancel {
    pub fn cancel(&self) {
        self.flag.send_replace(true);
    }
    /// Та же отмена с пределом времени; прежний более ранний срок остаётся.
    pub fn until(&self, limit: Duration) -> Self {
        let at = Instant::now() + limit;
        Self {
            flag: self.flag.clone(),
            until: Some(self.until.map_or(at, |old| old.min(at))),
        }
    }
    pub fn stopped(&self) -> Option<Stop> {
        if *self.flag.borrow() {
            return Some(Stop::Cancelled);
        }
        self.until
            .is_some_and(|at| Instant::now() >= at)
            .then_some(Stop::Deadline)
    }
    pub fn check(&self) -> Result<()> {
        self.stopped()
            .map_or(Ok(()), |stop| Err(Error::Stopped(stop)))
    }
    async fn wait(&self) -> Stop {
        let mut flag = self.flag.subscribe();
        let late = async {
            match self.until {
                Some(at) => tokio::time::sleep_until(at.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            // Отправитель живёт в self, поэтому ожидание кончается только отменой.
            _ = flag.wait_for(|on| *on) => Stop::Cancelled,
            () = late => Stop::Deadline,
        }
    }
    /// Ждёт работу, но бросает её сразу при отмене: запрос и пауза перед повтором обрываются.
    pub async fn guard<T>(&self, work: impl Future<Output = T>) -> Result<T> {
        self.check()?;
        tokio::select! {
            biased;
            stop = self.wait() => Err(Error::Stopped(stop)),
            out = work => Ok(out),
        }
    }
}
