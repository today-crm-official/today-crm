use rusqlite::{Connection, OpenFlags};
use std::{
    collections::{BTreeMap, HashSet},
    env, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Базы нет")]
    Missing,
    #[error("Схема базы не соответствует этой сборке")]
    UnknownSchema,
    #[error("Читатель завершил работу")]
    Closed,
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
}

impl Error {
    pub fn wide_search_page(&self) -> bool {
        matches!(self, Self::Sql(rusqlite::Error::FromSqlConversionFailure(_, _, cause))
            if cause.is::<crate::response::WidePage>())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
type Job = Box<dyn FnOnce(&mut Handle) + Send>;
type Schema = BTreeMap<String, String>;

/// Наибольшая карта базы в байтах: SQLITE_MMAP_MB.
pub fn mmap() -> i64 {
    mmap_bytes(&env::var("SQLITE_MMAP_MB").unwrap_or_default())
}

fn mmap_bytes(value: &str) -> i64 {
    // Number.parseInt(..., 10) принимает начало строки, в том числе «+12MB».
    let s = value.trim_start_matches(crate::space);
    let sign = usize::from(s.starts_with(['+', '-']));
    let end = sign + s[sign..].bytes().take_while(u8::is_ascii_digit).count();
    s[..end]
        .parse::<i64>()
        .ok()
        .filter(|n| *n >= 0)
        .unwrap_or(256)
        .saturating_mul(1024 * 1024)
}

struct Handle {
    db: Connection,
    schema_cookie: Option<i64>,
    path: PathBuf,
    file: (u64, u64),
}

fn identity(path: &Path) -> Result<(u64, u64)> {
    match path.metadata() {
        Ok(meta) => Ok((meta.dev(), meta.ino())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(Error::Missing),
        Err(e) => Err(e.into()),
    }
}

impl Handle {
    fn open(path: &Path, write: bool) -> Result<Self> {
        let file = identity(path)?;
        let flags = if write {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        // Соединением владеет один поток, замок внутри SQLite не нужен.
        let db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        db.busy_timeout(Duration::from_secs(5))?;
        // WAL включает подготовка базы при запуске. Другой режим — база чужая или не готова.
        let mode: String = db.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
        if mode != "wal" {
            return Err(Error::UnknownSchema);
        }
        db.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA secure_delete=FAST; PRAGMA synchronous=NORMAL;",
        )?;
        db.pragma_update(None, "query_only", !write)?;
        db.pragma_update(
            None,
            "mmap_size",
            mmap_bytes(&env::var("SQLITE_MMAP_MB").unwrap_or_default()),
        )?;
        // Страницы за пределом mmap идут через этот кэш. С обычными 2 МБ подсчёт доски на базе 424 МБ занимал
        // 10 мс вместо 7,5; 16 МБ, как было у Node, уже ничего не прибавляют.
        if !write {
            db.pragma_update(None, "cache_size", -8000)?;
        }
        crate::sql::register(&db, crate::sql::Mode::Main)?;
        let mut reader = Self {
            db,
            schema_cookie: None,
            path: path.to_owned(),
            file,
        };
        reader.snapshot(|_| Ok(()))?;
        Ok(reader)
    }

    fn snapshot<T>(&mut self, query: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
        // Проверка схемы, вход и данные маршрута видят одну версию WAL. При выходе
        // транзакция чтения откатывается, в том числе при ошибке обработчика.
        // После замены или удаления файла открытый дескриптор ещё может читать
        // прежнюю базу, а решать о входе по ней нельзя.
        if identity(&self.path)? != self.file {
            return Err(Error::UnknownSchema);
        }
        let tx = self.db.transaction()?;
        verify(&tx, &mut self.schema_cookie)?;
        Ok(query(&tx)?)
    }
}

fn verify(tx: &Connection, schema_cookie: &mut Option<i64>) -> Result<()> {
    let cookie = tx.query_row("PRAGMA main.schema_version", [], |r| r.get(0))?;
    if *schema_cookie != Some(cookie) {
        check_tables(tx)?;
        *schema_cookie = Some(cookie);
    }
    // Версии двух индексов меняются и без DDL. Общего номера миграции у Node нет.
    let known: bool = tx
        .prepare_cached(
            "SELECT (SELECT user_version FROM pragma_user_version) = 0
             AND EXISTS (SELECT 1 FROM search_meta WHERE key='version' AND value='9')
             AND (SELECT version FROM dup_guard_version LIMIT 1) IS 3",
        )?
        .query_row([], |r| r.get(0))?;
    if !known {
        return Err(Error::UnknownSchema);
    }
    Ok(())
}

mod writer;
pub use writer::{Actor, Steps, Writer};

// Таблица → «столбец тип» через запятую: такой же вид у снимка fixtures/schema.json.
fn tables(db: &Connection) -> rusqlite::Result<Schema> {
    let mut statement = db.prepare(
        "SELECT t.name, group_concat(c.name || ' ' || c.type, ',' ORDER BY c.name)
         FROM pragma_table_list t JOIN pragma_table_info(t.name, 'main') c
         WHERE t.schema='main' AND t.type IN ('table','virtual') AND t.name NOT GLOB 'sqlite_*'
         GROUP BY t.name",
    )?;
    statement
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

fn check_tables(db: &Connection) -> Result<()> {
    let expected: Schema = serde_json::from_str(include_str!("../fixtures/schema.json")).unwrap();
    let actual = tables(db)?;
    // Своя таблица администратора или столбец от прежней версии CRM не мешают: запросы их не касаются.
    let lost = expected.iter().find_map(|(table, columns)| {
        let present: HashSet<_> = actual.get(table).map(|c| c.split(',').collect())?;
        let column = columns.split(',').find(|c| !present.contains(c))?;
        Some(format!("{table}.{column}"))
    });
    let lost = expected
        .keys()
        .find(|table| !actual.contains_key(*table))
        .cloned()
        .or(lost);
    if let Some(lost) = lost {
        eprintln!("today-crm: в базе нет {lost}");
        return Err(Error::UnknownSchema);
    }
    Ok(())
}

#[derive(Clone)]
pub struct Readers(mpsc::Sender<Job>);

/// Файл базы. Рядом с ним лежат папки заданий переезда.
pub fn file_path() -> PathBuf {
    env::var_os("DATABASE_PATH")
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "./data/today-crm.db".into())
        .into()
}

/// Одноразовому процессу не нужны потоки чтения HTTP-сервера. Проверки
/// схемы и снимок для решения о доступе должны оставаться теми же.
pub fn heavy_read<T>(query: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
    Handle::open(&file_path(), false)?.snapshot(query)
}

/// Вызывается в отдельном процессе с ограниченным адресным пространством.
/// fts5vocab живёт в temp, файл базы остаётся открыт READ_ONLY.
pub struct SearchReader(Handle);

impl SearchReader {
    pub fn open() -> Result<Self> {
        let handle = Handle::open(&file_path(), false)?;
        handle.db.execute_batch(
            "PRAGMA query_only=OFF;
        PRAGMA cache_size=-2048;
        PRAGMA temp_store=MEMORY;
        CREATE VIRTUAL TABLE temp.search_grams USING fts5vocab(main, search_fts, 'row');
        PRAGMA query_only=ON;",
        )?;

        Ok(Self(handle))
    }

    pub fn read<T>(&mut self, query: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T> {
        self.0.snapshot(query)
    }
}

impl Readers {
    pub async fn from_env() -> Result<Self> {
        Self::open(file_path()).await
    }

    pub async fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let (sender, receiver) = mpsc::channel::<Job>(32);
        let receiver = Arc::new(Mutex::new(receiver));
        for n in 0..2 {
            let path = path.clone();
            let queue = receiver.clone();
            let (ready, opened) = oneshot::channel();
            thread::Builder::new()
                .name(format!("crm-reader-{n}"))
                .spawn(move || {
                    let mut reader = match Handle::open(&path, false) {
                        Ok(reader) => reader,
                        Err(error) => {
                            let _ = ready.send(Err(error));
                            return;
                        }
                    };
                    if ready.send(Ok(())).is_err() {
                        return;
                    }
                    loop {
                        // Блокировку отпускаем до выполнения запроса, чтобы длинный отчёт
                        // не останавливал второго читателя.
                        let job = queue.lock().unwrap().blocking_recv();
                        let Some(job) = job else { break };
                        job(&mut reader);
                    }
                })?;
            opened.await.map_err(|_| Error::Closed)??;
        }
        Ok(Self(sender))
    }

    pub async fn read<T: Send + 'static>(
        &self,
        query: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T> {
        self.submit(move |reader| reader.snapshot(query)).await
    }

    // Для промаха нужен один индексный поиск, как в requestKey Node.
    // Это только выбор корзины. Допуск по ключу требует полного снимка.
    pub async fn key_exists(&self, digest: String) -> Result<bool> {
        self.submit(move |reader| {
            if identity(&reader.path)? != reader.file {
                return Err(Error::UnknownSchema);
            }
            Ok(reader
                .db
                .prepare_cached("SELECT 1 FROM api_keys WHERE token_hash=? AND revoked_at IS NULL")?
                .exists([digest])?)
        })
        .await
    }

    async fn submit<T: Send + 'static>(
        &self,
        query: impl FnOnce(&mut Handle) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (reply, result) = oneshot::channel();
        self.0
            .send(Box::new(move |reader| {
                if !reply.is_closed() {
                    let _ = reply.send(query(reader));
                }
            }))
            .await
            .map_err(|_| Error::Closed)?;
        result.await.map_err(|_| Error::Closed)?
    }
}

#[cfg(test)]
mod tests;
