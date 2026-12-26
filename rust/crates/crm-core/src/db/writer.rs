use super::*;
use rusqlite::{TransactionBehavior, functions::FunctionFlags};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

type Change = Box<dyn FnOnce(&mut Handle, &Actor) + Send>;

/// Номер становится известен только после проверки сессии внутри IMMEDIATE.
/// У системной операции нет автора. Ссылка не переживает вызов обработчика.
pub struct Actor(Arc<AtomicI64>, Arc<AtomicBool>);
impl Actor {
    // Разрешение на дубль не должно пережить даже неудачную попытку слияния.
    pub(crate) fn allowing<T>(&self, allow: bool, f: impl FnOnce() -> T) -> T {
        if !allow {
            return f();
        }
        struct Restore<'a>(&'a AtomicBool, bool);
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.0.store(self.1, Ordering::Relaxed);
            }
        }
        let _restore = Restore(&self.1, self.1.swap(true, Ordering::Relaxed));
        f()
    }
    // Для подключения со своим постоянным автором и для проверок без записи.
    pub(crate) fn detached() -> Self {
        Self(Arc::default(), Arc::default())
    }
    pub fn set(&self, user: i64) {
        self.0.store(user, Ordering::Relaxed);
    }
}

struct Reset<'a>(&'a Actor);
impl Drop for Reset<'_> {
    fn drop(&mut self) {
        self.0.set(0);
    }
}

impl Handle {
    fn change<T>(
        &mut self,
        actor: &Actor,
        change: impl FnOnce(&Connection, &Actor) -> rusqlite::Result<T>,
    ) -> Result<T> {
        if identity(&self.path)? != self.file {
            return Err(Error::UnknownSchema);
        }
        let _reset = Reset(actor);
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        verify(&tx, &mut self.schema_cookie)?;
        let result = change(&tx, actor)?;
        tx.commit()?;
        Ok(result)
    }
}

#[derive(Clone)]
pub struct Writer(mpsc::Sender<Change>);

impl Writer {
    pub async fn from_env() -> Result<Self> {
        Self::open(file_path()).await
    }

    pub async fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let (sender, mut queue) = mpsc::channel::<Change>(32);
        let (ready, opened) = oneshot::channel();
        thread::Builder::new()
            .name("crm-writer".into())
            .spawn(move || {
                let actor = Actor(Arc::default(), Arc::default());
                let current = actor.0.clone();
                let open = Handle::open(&path, true).and_then(|handle| {
                    let permit = actor.1.clone();
                    handle.db.create_scalar_function(
                        "dup_allowed",
                        0,
                        FunctionFlags::SQLITE_UTF8,
                        move |_| Ok(permit.load(Ordering::Relaxed)),
                    )?;
                    handle.db.create_scalar_function(
                        "crm_actor",
                        0,
                        FunctionFlags::SQLITE_UTF8,
                        move |_| {
                            let id = current.load(Ordering::Relaxed);
                            Ok((id > 0).then_some(id))
                        },
                    )?;
                    Ok(handle)
                });
                let mut handle = match open {
                    Ok(handle) => handle,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                let _ = ready.send(Ok(()));
                while let Some(job) = queue.blocking_recv() {
                    job(&mut handle, &actor);
                }
            })?;
        opened.await.map_err(|_| Error::Closed)??;
        Ok(Self(sender))
    }

    pub async fn write<T: Send + 'static>(
        &self,
        change: impl FnOnce(&Connection, &Actor) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T> {
        self.write_then(change, |_| {}).await
    }

    // Сигнал остаётся в потоке писателя. После начала транзакции закрытие HTTP
    // не должно отменять публикацию уже зафиксированного изменения.
    pub async fn write_then<T: Send + 'static>(
        &self,
        change: impl FnOnce(&Connection, &Actor) -> rusqlite::Result<T> + Send + 'static,
        committed: impl FnOnce(&T) + Send + 'static,
    ) -> Result<T> {
        let (reply, result) = oneshot::channel();
        self.0
            .send(Box::new(move |handle, actor| {
                if !reply.is_closed() {
                    let done = handle.change(actor, change);
                    if let Ok(value) = &done {
                        committed(value);
                    }
                    let _ = reply.send(done);
                }
            }))
            .await
            .map_err(|_| Error::Closed)?;
        result.await.map_err(|_| Error::Closed)?
    }

    // Обслуживание в Node идёт несколькими транзакциями подряд, а сброс журнала
    // (wal_checkpoint) работает только вне транзакции. Весь шаг занимает поток
    // писателя, как синхронный код Node занимает цикл событий.
    pub async fn steps<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Steps<'_>) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, result) = oneshot::channel();
        self.0
            .send(Box::new(move |handle, actor| {
                let _ = reply.send(job(&mut Steps { handle, actor }));
            }))
            .await
            .map_err(|_| Error::Closed)?;
        result.await.map_err(|_| Error::Closed)?
    }
}

pub struct Steps<'a> {
    handle: &'a mut Handle,
    actor: &'a Actor,
}

impl Steps<'_> {
    pub fn transaction<T>(
        &mut self,
        change: impl FnOnce(&Connection, &Actor) -> rusqlite::Result<T>,
    ) -> Result<T> {
        self.handle.change(self.actor, change)
    }

    // Чтение без снимка и команды PRAGMA. Файл базы должен остаться прежним.
    pub fn outside<T>(
        &mut self,
        work: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> Result<T> {
        if identity(&self.handle.path)? != self.handle.file {
            return Err(Error::UnknownSchema);
        }
        Ok(work(&self.handle.db)?)
    }
}

impl Error {
    pub fn response(&self) -> crate::auth::JsonResponse {
        use crate::response::error;
        use rusqlite::ErrorCode;
        if let Error::Sql(e) = self {
            match e.sqlite_error_code() {
                Some(ErrorCode::DatabaseBusy) => {
                    let mut r = error(503, "База занята, повторите запрос через 5 с");
                    r.headers.insert("retry-after", "5".into());
                    return r;
                }
                Some(ErrorCode::DiskFull) => {
                    return if crate::room::company() {
                        crate::room::refusal(crate::room::NEW)
                    } else {
                        error(507, "Не хватает места на диске сервера.")
                    };
                }
                _ => {}
            }
        }
        error(500, "Ошибка сервера")
    }
}
