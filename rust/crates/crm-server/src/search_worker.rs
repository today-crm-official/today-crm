//! Один обмен по двум трубам на снимок. В stdout нет HTTP-потока:
//! заголовок и тело имеют собственную длину, EOF всегда означает сбой.
use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, Method, Uri},
    response::Response,
};
use crm_core::{auth::JobAccess, db::SearchReader, rate::setting, routes::Request};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    env,
    io::{self, Read, Write},
    process::Stdio,
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    sync::{Mutex, OwnedSemaphorePermit, Semaphore, SemaphorePermit},
    time::timeout,
};

const MIB: usize = 1024 * 1024;
const MAX_BODY: usize = crm_core::SEARCH_BODY_LIMIT;
const SMALL_BODY: usize = 128 * 1024;
static SMALL: Semaphore = Semaphore::const_new(4 * MIB);
static LARGE: Semaphore = Semaphore::const_new(4 * MAX_BODY);

// У всех сессий сотрудника одна доля. Храним только активных читателей,
// иначе перебор пользователей оставит неограниченный кэш.
struct Share {
    slots: Arc<Semaphore>,
    small: Arc<Semaphore>,
    large: Arc<Semaphore>,
}
pub struct Lease {
    share: Arc<Share>,
    _owner: OwnedSemaphorePermit,
    _client: Option<crate::search::Client>,
    _request: SemaphorePermit<'static>,
}

#[derive(Serialize, Deserialize)]
struct Job {
    uri: String,
    access: JobAccess,
    head: bool,
}

// Страница поиска, которая не помещается в кадр, не поместится и в память сервера.
fn too_wide() -> crm_core::auth::JsonResponse {
    crm_core::error(
        413,
        "Найдено слишком много данных для одного ответа: уточните поиск или уменьшите limit",
    )
}

pub fn serve() -> crate::Result<()> {
    crate::budget::install(crate::budget::Work::Search)?;
    let mut reader = SearchReader::open()?;
    let mut input = io::stdin().lock();
    let mut out = io::BufWriter::with_capacity(64 * 1024, io::stdout().lock());
    let test = env::var("NODE_ENV").as_deref() == Ok("test");
    loop {
        let mut size = [0; 4];
        if input.read(&mut size[..1])? == 0 {
            return Ok(());
        }
        input.read_exact(&mut size[1..])?;
        let len = u32::from_le_bytes(size) as usize;
        if len > 128 * 1024 {
            return Err(io::Error::from(io::ErrorKind::InvalidData).into());
        }
        let mut raw = vec![0; len];
        input.read_exact(&mut raw)?;
        let job: Job = serde_json::from_slice(&raw)?;
        let method = if job.head { Method::HEAD } else { Method::GET };
        let request = Request::candidate(&method, &job.uri.parse()?)
            .ok_or(io::Error::from(io::ErrorKind::InvalidInput))?;
        if test {
            let q = request.query().text(
                if job.uri.contains("/api/v4/") {
                    "query"
                } else {
                    "q"
                },
                120,
            );
            if q == "__crash__" {
                panic!("Проверка изоляции поиска");
            }
            if let Some(ms) = q
                .strip_prefix("__sleep__")
                .and_then(|s| s.parse::<u64>().ok())
            {
                std::thread::sleep(Duration::from_millis(ms.min(120000)));
            }
        }
        let response = match reader.read(|db| request.run_search_job(db, &job.access, &method)) {
            Ok(r) if r.body.len() <= MAX_BODY => r,
            Ok(_) => too_wide(),
            Err(e) if e.wide_search_page() => too_wide(),
            Err(e) => return Err(e.into()),
        };
        let body = if job.head { "" } else { &response.body };
        let fields = serde_json::to_vec(&(response.status, response.headers))?;
        out.write_all(&(fields.len() as u32).to_le_bytes())?;
        out.write_all(&(body.len() as u32).to_le_bytes())?;
        out.write_all(&fields)?;
        out.write_all(body.as_bytes())?;
        out.flush()?;
    }
}

#[derive(Default)]
pub struct Pool {
    owners: std::sync::Mutex<HashMap<i64, Weak<Share>>>,
    primary: Mutex<Option<Child>>,
    secondary: Mutex<Option<Child>>,
}

impl Pool {
    pub fn admit(
        &self,
        user: i64,
        uri: &Uri,
        headers: &HeaderMap,
        client: Option<crate::search::Client>,
    ) -> Option<Lease> {
        let request = crate::search::admission(uri, headers)?;
        let mut owners = self.owners.lock().unwrap();
        owners.retain(|_, q| q.strong_count() > 0);
        let share = owners
            .get(&user)
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| {
                let q = Arc::new(Share {
                    slots: Arc::new(Semaphore::new(10)),
                    small: Arc::new(Semaphore::new(MIB)),
                    large: Arc::new(Semaphore::new(MAX_BODY)),
                });
                owners.insert(user, Arc::downgrade(&q));
                q
            });
        let owner = share.slots.clone().try_acquire_owned().ok()?;
        Some(Lease {
            share,
            _owner: owner,
            _client: client,
            _request: request,
        })
    }

    pub async fn execute(
        &self,
        uri: &Uri,
        headers: &HeaderMap,
        access: JobAccess,
        head: bool,
        lease: Lease,
    ) -> Response {
        let global = uri.path().trim_end_matches('/') == "/api/search";
        // Общий поиск уже получил очередь вкладки. Списки предпочитают второй
        // процесс, но при свободном первом не ждут даже длинного списка.
        let (first, second) = if global {
            (&self.primary, &self.secondary)
        } else {
            (&self.secondary, &self.primary)
        };
        let wait = Duration::from_millis(setting("CRM_SEARCH_WAIT_MS", 10000.).min(10000.) as u64);
        let mut slot = tokio::select! {
            biased;
            _ = tokio::time::sleep(wait) => return crate::native::reply(crate::search::busy(), head),
            slot = first.lock() => slot,
            slot = second.lock() => slot,
        };
        // Для широких списков не начинаем расчёт при полностью занятой
        // доле. У общего поиска и коротких подсказок есть свой резерв.
        if matches!(
            uri.path().trim_end_matches('/'),
            "/api/deals" | "/api/tasks"
        ) && (LARGE.available_permits() <= SMALL_BODY
            || lease.share.large.available_permits() <= SMALL_BODY)
        {
            return crate::native::reply(crate::search::busy(), head);
        }
        // Отмена в середине сообщения уничтожает процесс. Возвращаем его
        // в пул, когда прочитали весь ответ и готовы принять следующий.
        let mut child = slot.take();
        let duration = Duration::from_millis(setting("CRM_JOB_MS", 120000.).min(120000.) as u64);
        let job = Job {
            uri: uri.to_string(),
            access,
            head,
        };
        match timeout(duration, exchange(&mut child, job, headers, lease)).await {
            Ok(Ok(response)) => {
                *slot = child;
                response
            }
            _ => {
                if let Some(mut child) = child {
                    let _ = child.kill().await;
                }
                crate::native::reply(crate::search::failed(), head)
            }
        }
    }
}

// Разрешение принадлежит последней копии Bytes, в том числе в буфере
// Hyper после выдачи тела. Большие списки не расходуют запас малых ответов.
struct Buffered {
    data: Vec<u8>,
    _permit: SemaphorePermit<'static>,
}
impl AsRef<[u8]> for Buffered {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}
impl Buffered {
    fn new(len: usize) -> io::Result<Self> {
        if len > MAX_BODY {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let budget = if len <= SMALL_BODY { &SMALL } else { &LARGE };
        let permit = budget
            .try_acquire_many(len as u32)
            .map_err(io::Error::other)?;
        Ok(Self {
            data: vec![0; len],
            _permit: permit,
        })
    }
}

struct Delivery {
    bytes: Buffered,
    _share: OwnedSemaphorePermit,
    _lease: Lease,
    live: Arc<()>,
}
impl AsRef<[u8]> for Delivery {
    fn as_ref(&self) -> &[u8] {
        self.bytes.as_ref()
    }
}
impl Lease {
    fn buffer(self, len: usize) -> Option<Delivery> {
        let share = if len <= SMALL_BODY {
            &self.share.small
        } else {
            &self.share.large
        };
        let permit = share.clone().try_acquire_many_owned(len as u32).ok()?;
        Some(Delivery {
            bytes: Buffered::new(len).ok()?,
            _share: permit,
            _lease: self,
            live: Arc::new(()),
        })
    }
}

async fn exchange(
    slot: &mut Option<Child>,
    job: Job,
    headers: &HeaderMap,
    lease: Lease,
) -> io::Result<Response> {
    if let Some(child) = slot
        && child.try_wait()?.is_some()
    {
        *slot = None;
    }
    if slot.is_none() {
        *slot = Some(
            Command::new(env::current_exe()?)
                .arg("--search-worker")
                .env("SQLITE_MMAP_MB", crate::budget::map())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()?,
        );
    }
    let child = slot.as_mut().unwrap();
    let input = child.stdin.as_mut().unwrap();
    let raw = serde_json::to_vec(&job)?;
    input.write_u32_le(raw.len() as u32).await?;
    input.write_all(&raw).await?;
    let out = child.stdout.as_mut().unwrap();
    let fields = out.read_u32_le().await? as usize;
    let len = out.read_u32_le().await? as usize;
    if fields > 16384 || len > MAX_BODY {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut buf = vec![0; fields];
    out.read_exact(&mut buf).await?;
    let (status, fields): (u16, BTreeMap<String, String>) = serde_json::from_slice(&buf)?;
    let Some(mut body) = lease.buffer(len) else {
        // Лимит исчерпан, но следующая команда должна начаться на границе кадра.
        let copied = tokio::io::copy(&mut out.take(len as u64), &mut tokio::io::sink()).await?;
        if copied != len as u64 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        return Ok(crate::native::reply(crate::search::busy(), job.head));
    };
    out.read_exact(&mut body.bytes.data).await?;
    let fresh = status == 200
        && fields
            .get("etag")
            .is_some_and(|tag| crate::files::conditions::fresh(headers, tag, None));
    let mut builder = Response::builder().status(if fresh { 304 } else { status });
    for (name, value) in fields {
        if !fresh || !matches!(name.as_str(), "content-type" | "content-length") {
            builder = builder.header(name, value);
        }
    }
    if !fresh && !job.head && len > 0 {
        // Десять секунд на начало и минимум 128 КиБ/с на всё тело.
        builder = builder.extension(crate::front::Delivery {
            body: Arc::downgrade(&body.live),
            until: tokio::time::Instant::now()
                + Duration::from_secs(10 + len.div_ceil(SMALL_BODY) as u64),
        });
    }
    builder
        .body(if fresh || job.head {
            Body::empty()
        } else {
            Body::from(Bytes::from_owner(body))
        })
        .map_err(io::Error::other)
}

#[test]
fn response_budget_follows_bytes() {
    let a = Bytes::from_owner(Buffered::new(MAX_BODY).unwrap());
    let b = a.clone();
    drop(a);
    let _c = Buffered::new(MAX_BODY).unwrap();
    let _d = Buffered::new(MAX_BODY).unwrap();
    let _e = Buffered::new(MAX_BODY).unwrap();
    assert!(Buffered::new(MAX_BODY).is_err());
    assert!(Buffered::new(1024).is_ok());
    drop(b);
    assert!(Buffered::new(MAX_BODY).is_ok());
    assert!(Buffered::new(MAX_BODY + 1).is_err());
    drop((_c, _d, _e));
    let pool = Pool::default();
    let page = |id| {
        let lease = pool
            .admit(id, &Uri::from_static("/api/deals"), &HeaderMap::new(), None)
            .unwrap();
        lease.buffer(MAX_BODY).map(Bytes::from_owner)
    };
    let a = page(1).unwrap();
    let b = a.clone();
    drop(a);
    assert!(page(1).is_none());
    let _others = [page(2).unwrap(), page(3).unwrap(), page(4).unwrap()];
    assert!(page(5).is_none());
    drop(b);
    assert!(page(5).is_some());
}
