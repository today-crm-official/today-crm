//! У задания только два канала. На входе параметры и ссылка на строку входа, на выходе
//! короткий заголовок и тело. Cookie не попадает в аргументы процесса.
mod csv;
mod payload;
mod report;
pub(crate) mod screen;

use crate::queue::{Queue, Refused, Ticket};
use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, Method, Uri},
    response::Response,
};
use crm_core::{
    access::Policy,
    auth::{JsonResponse, Rate},
    rate::setting,
    routes::{Execution, Request},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env,
    io::{self, Write},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::mpsc,
    time::{Instant, sleep, timeout},
};

#[derive(Serialize, Deserialize)]
struct Job {
    path: String,
    query: String,
    access: crm_core::auth::JobAccess,
    head: bool,
    lang: String,
}

fn error(status: u16, text: &str) -> JsonResponse {
    JsonResponse::new(status, serde_json::json!({"error":text}).to_string())
}

fn send_header(out: &mut impl Write, response: &JsonResponse) -> io::Result<()> {
    let buf = serde_json::to_vec(&(response.status, &response.headers))?;
    out.write_all(&(buf.len() as u32).to_le_bytes())?;
    out.write_all(&buf)
}

fn send_json(out: &mut impl Write, response: JsonResponse, head: bool) -> io::Result<()> {
    send_header(out, &response)?;
    if !head {
        out.write_all(response.body.as_bytes())?;
    }
    Ok(())
}

pub fn worker() -> crate::Result<()> {
    crate::budget::install(crate::budget::Work::Heavy)?;
    let job: Job = serde_json::from_reader(io::stdin().lock())?;
    let mut out = io::BufWriter::with_capacity(64 * 1024, io::stdout().lock());
    let method = if job.head { Method::HEAD } else { Method::GET };
    // Разбор параметров v4 идёт вместе с адресом. У прочих адресов их читает сам расчёт.
    let target = if crm_core::auth::versioned(&job.path) {
        format!("{}?{}", job.path, job.query)
    } else {
        job.path.clone()
    };
    let request = Request::candidate(&method, &target.parse()?)
        .ok_or(io::Error::from(io::ErrorKind::InvalidInput))?;
    let indexed = request.api().is_some_and(|api| api.grouped_search());
    let compute = |db: &rusqlite::Connection| {
        let (execution, policy) = match request.authorize_job(db, &job.access, &method)? {
            Ok(grant) => grant,
            Err(response) => return Ok(send_json(&mut out, response, job.head)),
        };
        match execution {
            Execution::Export | Execution::Contacts | Execution::Companies => {
                csv::export(db, &policy, &mut out, job.head, execution)
            }
            Execution::Journal | Execution::JournalSummary => Ok(send_json(
                &mut out,
                report::journal::compute(db, &policy, &job, execution)?,
                job.head,
            )),
            Execution::Report | Execution::Compare | Execution::Team | Execution::Day => {
                let mut snapshot = None;
                let response = report::compute(db, &policy, &job, execution, &mut snapshot)?;
                if let Some(snapshot) = snapshot
                    && let Err(e) = snapshot.send(&mut out)
                {
                    return Ok(Err(e));
                }
                Ok(match response {
                    Ok(payload) => payload.send(&mut out, job.head),
                    Err(json) => send_json(&mut out, json, job.head),
                })
            }
            Execution::Api => {
                let api = request.api().ok_or(rusqlite::Error::InvalidQuery)?;
                let Some(kind) = api.report() else {
                    return Ok(send_json(&mut out, api.run(db, &policy)?, job.head));
                };
                Ok(match report::api::compute(db, &policy, api, kind)? {
                    Ok(payload) => payload.send(&mut out, job.head),
                    Err(json) => send_json(&mut out, json, job.head),
                })
            }
            Execution::Reader
            | Execution::ApiComms
            | Execution::ReportRows
            | Execution::CommsWait
            | Execution::Media => Err(rusqlite::Error::InvalidQuery),
        }
    };
    // Поиску с опечаткой нужен словарь триграмм, его держит только соединение поиска.
    if indexed {
        crm_core::db::SearchReader::open()?.read(compute)
    } else {
        crm_core::db::heavy_read(compute)
    }??;
    out.flush()?;
    Ok(())
}

pub(crate) fn refused(reason: Refused, head: bool) -> Response {
    let (status, text) = match reason {
        Refused::Busy => (503, "Сервер занят. Повторите через 2 с"),
        Refused::Duplicate => (429, "Тяжёлый запрос уже выполняется. Повторите через 2 с"),
    };
    let mut json = JsonResponse::new(
        status,
        serde_json::json!({"error":text,"retry_after":2}).to_string(),
    );
    json.headers.insert("retry-after", "2".into());
    crate::native::reply(json, head)
}

/// Отказ очереди отчётов. По X-Queue браузер отличает его от настоящей ошибки и повторяет, пока не дождётся
/// (src/api.ts): место в очереди за человеком сохраняется.
pub(crate) fn queued(reason: Refused, head: bool) -> Response {
    let mut response = refused(reason, head);
    let mark = axum::http::HeaderValue::from_static("1");
    response.headers_mut().insert("x-queue", mark);
    response
}

pub(crate) async fn admit(queue: &Queue, client: &str) -> Result<Ticket, Refused> {
    admit_client(queue, Some(client)).await
}

pub(crate) async fn admit_client(queue: &Queue, client: Option<&str>) -> Result<Ticket, Refused> {
    let mut ticket = queue.enter(client)?;
    // Отказ места не лишает, повтор ждёт дальше. Вместе с расчётом (до 120 с) ожидание укладывается в 180 с nginx
    // облака, а у инструмента MCP на расчёт остаётся половина его минуты.
    let ms = setting("HEAVY_WAIT_MS", 30000.) as u64;
    let until = Instant::now() + Duration::from_millis(ms);
    tokio::task::yield_now().await;
    while !ticket.start() {
        if Instant::now() >= until {
            ticket.keep();
            return Err(Refused::Busy);
        }
        sleep(Duration::from_millis(5)).await;
    }
    Ok(ticket)
}

// Частота, место в очереди и отметка ключа — в порядке Express.
async fn enter(
    native: &crate::native::Native,
    headers: &HeaderMap,
    head: bool,
    (rate, key): (Rate, Option<i64>),
) -> Result<Option<Ticket>, Response> {
    let wait = native.limit.take(&rate.bucket);
    if wait > 0. {
        return Err(crate::native::reply(JsonResponse::too_many(wait), head));
    }
    let ticket = if native.limit.enabled() {
        let ticket = admit(&native.queue, &rate.client).await;
        Some(ticket.map_err(|reason| queued(reason, head))?)
    } else {
        None
    };
    if let Some(id) = key {
        let touched = native.touch(id, headers).await;
        touched.map_err(|e| crate::native::reply(e, head))?;
    }
    Ok(ticket)
}

/// Переписка v4: место в очереди занимает, но читает её обычный читатель.
/// Страница короткая, процесс запускался бы дольше самого чтения.
pub async fn light(
    native: &crate::native::Native,
    method: &Method,
    headers: &HeaderMap,
    ip: String,
    request: Request,
    limits: (Rate, Option<i64>),
) -> Response {
    let head = method == Method::HEAD;
    let _ticket = match enter(native, headers, head, limits).await {
        Ok(ticket) => ticket,
        Err(response) => return response,
    };
    let (h, method) = (headers.clone(), method.clone());
    let json = native
        .readers
        .read(move |db| request.run(db, &h, &ip, &method))
        .await
        .unwrap_or_else(|e| e.response());
    crate::native::reply(crate::native::conditional(json, headers), head)
}

pub async fn handle(
    native: &crate::native::Native,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    limits: (Rate, Option<i64>),
    indexed: bool,
) -> Response {
    let head = method == Method::HEAD;
    let ticket = match enter(native, headers, head, limits).await {
        Ok(ticket) => ticket,
        Err(response) => return response,
    };
    if indexed && let Err(refusal) = native.fresh_index().await {
        return crate::native::reply(refusal, head);
    }
    let h = headers.clone();
    let access = match native
        .readers
        .read(move |db| crm_core::auth::JobAccess::lookup(db, &h))
        .await
    {
        Ok(a) => a,
        Err(e) => return crate::native::reply(e.response(), head),
    };
    execute(uri, headers, access, head, ticket).await
}

async fn execute(
    uri: &Uri,
    headers: &HeaderMap,
    access: crm_core::auth::JobAccess,
    head: bool,
    ticket: Option<Ticket>,
) -> Response {
    let job = Job {
        path: uri.path().into(),
        query: uri.query().unwrap_or_default().into(),
        head,
        access,
        lang: headers
            .get("x-lang")
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default()
            .into(),
    };
    let (tx, mut rx) = mpsc::channel(2);

    // Таймер работает даже тогда, когда клиент перестал читать сокет.
    tokio::spawn(async move {
        let duration = Duration::from_millis(setting("CRM_JOB_MS", 120000.).min(120000.) as u64);
        tokio::select! {
            _=tx.closed()=>(),
            result=timeout(duration,run(job,&tx))=>{
                if !matches!(result,Ok(Ok(()))) {
                    let _=tx.try_send(Err(io::Error::other("Расчёт прерван")));
                }
            }
        }
    });
    let Some(Ok(Frame::Header(status, fields))) = rx.recv().await else {
        return crate::native::reply(
            error(
                503,
                if uri.path().starts_with("/api/export/") {
                    "Выгрузка не построилась, повторите"
                } else {
                    "Отчёт не построился, повторите"
                },
            ),
            head,
        );
    };
    // Тело уже посчитано, но браузеру не нужно: ребёнок завершится вместе с каналом.
    if status == 200
        && let Some(tag) = fields.get("etag")
        && crate::files::conditions::fresh(headers, tag, None)
    {
        let mut json = JsonResponse::new(304, String::new());
        json.headers.insert("etag", tag.clone());
        json.headers.remove("content-length");
        json.headers.remove("content-type");
        return crate::native::reply(json, head);
    }
    let mut builder = Response::builder().status(status);
    for (name, value) in fields {
        builder = builder.header(name, value);
    }
    // Только штатный выход ребёнка даёт конец потока. При аварии после
    // заголовков HTTP-соединение закроется без завершающего чанка.
    let stream = futures_util::stream::unfold((rx, ticket), |(mut rx, ticket)| async move {
        let result = match rx.recv().await {
            Some(Ok(Frame::Data(data))) => Ok(data),
            Some(Ok(Frame::End)) => return None,
            _ => Err(io::Error::other("Неполный ответ CRM")),
        };
        Some((result, (rx, ticket)))
    });
    // У HEAD выгрузки Express не посылает Content-Length. Пустое тело
    // с известной длиной добавило бы к ответу лишний нулевой заголовок.
    builder.body(Body::from_stream(stream)).unwrap()
}

enum Frame {
    Header(u16, BTreeMap<String, String>),
    Data(Bytes),
    End,
}

async fn run(job: Job, tx: &mpsc::Sender<io::Result<Frame>>) -> io::Result<()> {
    // RATE_LIMIT=off отключает клиентские лимиты. Бюджет процессов
    // остаётся ограниченным и в таком режиме, у Node эту роль играет пул.
    static JOBS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let _slot = JOBS.acquire().await.map_err(io::Error::other)?;
    let mut child = Command::new(env::current_exe()?)
        .arg("--heavy")
        .env("SQLITE_MMAP_MB", crate::budget::map())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let input = serde_json::to_vec(&job)?;
    child.stdin.take().unwrap().write_all(&input).await?;
    let mut out = child.stdout.take().unwrap();
    let len = screen::receive(&mut out).await?;
    if len > 16384 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut buf = vec![0; len as usize];
    out.read_exact(&mut buf).await?;
    let (status, fields) = serde_json::from_slice(&buf)?;
    let send = async |frame| {
        tx.send(Ok(frame))
            .await
            .map_err(|_| io::ErrorKind::BrokenPipe)
    };
    send(Frame::Header(status, fields)).await?;
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = out.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        send(Frame::Data(Bytes::copy_from_slice(&buf[..n]))).await?;
    }
    if !child.wait().await?.success() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    send(Frame::End).await?;
    Ok(())
}

#[cfg(test)]
fn plan(db: &rusqlite::Connection, sql: &str) -> rusqlite::Result<()> {
    let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
    let mut rows = stmt.raw_query();
    while let Some(row) = rows.next()? {
        let text: String = row.get(3)?;
        if !text.contains("json_each") {
            println!("{text}");
        }
    }
    Ok(())
}

#[test]
#[ignore = "DATABASE_PATH — вымышленная база seed-scale с 25 воронками"]
fn heavy_plans() {
    assert!(std::env::var_os("DATABASE_PATH").is_some());
    crm_core::db::heavy_read(|db| {
        let p = Policy::load(db, &crm_core::auth::Principal::Integration { key_id: 1 })?.unwrap();
        let pipes = (2..=26)
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let job = Job {
            path: String::new(),
            query: format!(
                "pipeline_ids={pipes}&owner_id=1&date=2026-11-24&from=2026-11-20&to=2026-11-26"
            ),
            access: crm_core::auth::JobAccess::Missing,
            head: false,
            lang: String::new(),
        };
        for k in [Execution::Compare, Execution::Day, Execution::Team] {
            println!("{k:?}");
            assert!(report::compute(db, &p, &job, k, &mut None)?.is_ok());
        }
        for k in [Execution::Journal, Execution::JournalSummary] {
            println!("{k:?}");
            assert_eq!(report::journal::compute(db, &p, &job, k)?.status, 200);
        }
        for k in [Execution::Contacts, Execution::Companies] {
            println!("{k:?}");
            csv::export(db, &p, &mut io::sink(), true, k)?.unwrap();
        }
        Ok(())
    })
    .unwrap();
}
