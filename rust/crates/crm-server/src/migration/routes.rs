//! Маршруты переезда. Решения по базе — crm_core::migration::desk,
//! здесь вызовы источника со своим сроком, приём файла выгрузки и передача работы исполнителю.
//! Ответы и тексты прежние.
use super::{
    amo_client::{account_url, token_text},
    bitrix_client::{WEBHOOK_HINT, webhook_origin},
    disk,
    error::{Cancel, Error, Stop, code},
    runner::{self, Runner, Stage},
    source::{Source, is_bitrix},
};
use crate::{
    front::Access,
    native::{Native, client_ip, early, random_hex, reply, site},
};
use axum::{
    body::Body,
    extract::Request,
    http::{HeaderMap, header},
    response::Response,
};
use crm_core::{
    access::Policy,
    auth::JsonResponse,
    error,
    import::desk::setting,
    migration::{
        csv,
        desk::{self, Count, Go, Step, Verdict},
        jobs::{self, Job},
        view,
    },
    ok,
    personal::Write,
    uploads::{decode_uri_component, header_text},
};
use futures_util::StreamExt;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::Write as _,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

const COUNT_TTL: Duration = Duration::from_secs(600);
const SERVER: &str = "Ошибка сервера";
const DOWN: &str = "ОМА ответила ошибкой. Проверьте адрес аккаунта и повторите";
const NO_DISK: &str =
    "Не хватает места на диске сервера или нет доступа к папке данных: файл не сохранён";

type Reply<T> = Result<T, JsonResponse>;

fn no<T>(status: u16, text: &str) -> Reply<T> {
    Err(error(status, text))
}
fn answer(status: u16, body: Value) -> JsonResponse {
    let mut r = ok(body);
    r.status = status;
    r
}

// ── вызовы источника ──

fn request() -> Option<Duration> {
    Some(Duration::from_millis(setting(
        "MIGRATION_ROUTE_REQUEST_MS",
        15_000,
    )))
}
fn total() -> Cancel {
    Cancel::default().until(Duration::from_millis(setting(
        "MIGRATION_ROUTE_TOTAL_MS",
        45_000,
    )))
}

// Подробности чужой ошибки на экран не идут: в них мог бы оказаться и токен.
fn refused(e: &Error, bitrix: bool) -> JsonResponse {
    let (status, text) = match e {
        Error::Proxy(_) => return error(502, &e.to_string()),
        Error::BadUrl(_) if bitrix => (400, WEBHOOK_HINT),
        Error::BadUrl(text) => return error(400, text),
        Error::Auth { .. } if bitrix => (
            401,
            "Битрикс24 не принимает вебхук. Проверьте адрес и права доступа",
        ),
        Error::Auth { .. } => (401, "ОМА не принимает токен"),
        _ if bitrix => (
            502,
            "Битрикс24 не ответил или отклонил запрос. Проверьте права вебхука и повторите",
        ),
        Error::Stopped(Stop::Deadline) => (502, SILENT),
        Error::Source(f) if f.transient => (502, SILENT),
        Error::Source(f) => match f.status {
            Some(n) => return error(502, &format!("{DOWN} (ответ {n})")),
            None => (502, DOWN),
        },
        _ => (500, SERVER),
    };
    error(status, text)
}
const SILENT: &str = "ОМА не отвечает. Проверьте адрес аккаунта и повторите позже";

fn token_of(raw: Option<&str>) -> Reply<String> {
    let token = raw.unwrap_or_default().trim_matches(crm_core::space);
    if token.is_empty() {
        return no(400, "Вставьте токен ОМА");
    }
    if !token_text(token) {
        return no(
            400,
            "В токене есть лишние символы: пробелы, кириллица или знаки вне латиницы. Скопируйте токен заново целиком",
        );
    }
    Ok(token.to_owned())
}

// ── число сделок воронки ──

/// Один клиент на задание и один счёт за раз: у источника общий предел запросов в секунду.
pub struct Counting {
    job: i64,
    token: String,
    source: Source,
    known: HashMap<i64, (Instant, u64)>,
}

impl Runner {
    pub(crate) async fn count(&self, what: Count) -> JsonResponse {
        let bitrix = is_bitrix(&what.url);
        // Второй запрос той же воронки ждёт здесь и берёт готовое число.
        let mut slot = self.counting.lock().await;
        let mut now = match slot.take() {
            Some(old) if old.job == what.job && old.token == what.token => old,
            _ => match Source::new(&what.url, &what.token, request(), Cancel::default()) {
                Ok(source) => Counting {
                    job: what.job,
                    token: what.token,
                    source,
                    known: HashMap::new(),
                },
                Err(e) => return refused(&e, bitrix),
            },
        };
        let id = what.pipeline;
        let fresh = now
            .known
            .get(&id)
            .filter(|(at, _)| at.elapsed() < COUNT_TTL);
        let count = if let Some((_, n)) = fresh {
            Ok(*n)
        } else {
            now.source.set_cancel(total());
            now.source.count(id).await
        };
        if let Ok(n) = count {
            now.known.entry(id).or_insert_with(|| (Instant::now(), n)).1 = n;
        }
        *slot = Some(now);
        match count {
            Ok(n) => ok(json!({"id": id, "count": n})),
            Err(e) => refused(&e, bitrix),
        }
    }
    /// Вместе со счётом в памяти лежит токен: после выгрузки он не нужен.
    pub(crate) fn forget(self: &Arc<Self>, job: i64) {
        let me = self.clone();
        tokio::spawn(async move {
            let mut slot = me.counting.lock().await;
            if slot.as_ref().is_some_and(|c| c.job == job) {
                *slot = None;
            }
        });
    }
}

// ── маршруты ──

/// Кто спрашивает. Вход, право и владелец проверяются при каждом обращении к базе заново.
#[derive(Clone)]
struct Caller {
    action: Arc<Write>,
    headers: HeaderMap,
    ip: String,
}

impl Native {
    async fn look<T: Send + 'static>(
        &self,
        caller: &Caller,
        work: impl FnOnce(&Connection, &Policy<'_>) -> Verdict<T> + Send + 'static,
    ) -> Reply<T> {
        let c = caller.clone();
        self.readers
            .read(move |db| c.action.migrate(db, &c.headers, &c.ip, |p| work(db, p)))
            .await
            .map_err(|e| e.response())?
    }
    // Решение и смена состояния одной транзакцией. then идёт сразу после COMMIT, до следующей записи.
    async fn decide<T: Send + 'static>(
        &self,
        caller: &Caller,
        work: impl FnOnce(&Connection, &Policy<'_>) -> Verdict<T> + Send + 'static,
        then: impl FnOnce(&T) + Send + 'static,
    ) -> Reply<T> {
        let (permit, mark) = self.gate_permit().await?;
        let c = caller.clone();
        let done = self
            .writer()
            .write_then(
                move |db, _| {
                    let done = c.action.migrate(db, &c.headers, &c.ip, |p| work(db, p))?;
                    Ok((done, permit))
                },
                move |(done, _)| {
                    if let Ok(value) = done {
                        then(value);
                    }
                },
            )
            .await;
        let done = done.map_or_else(|e| Err(e.response()), |(done, _)| done);
        done.map_err(|mut r| {
            if let Some(mark) = mark {
                r.headers.insert("x-writing", mark.into());
            }
            r
        })
    }

    pub(crate) async fn migrate<M>(
        &self,
        action: Write,
        headers: HeaderMap,
        ip: String,
        body: Value,
        key: Option<i64>,
        memory: M,
    ) -> JsonResponse {
        // Отметка ключа, как у чтений. Само право ключу не даётся.
        if let Some(id) = key
            && let Err(refusal) = self.touch(id, &headers).await
        {
            return refusal;
        }
        let (Some(step), Some(runner)) = (action.migrates(), self.gate.migration.get()) else {
            return error(500, SERVER);
        };
        let caller = Caller {
            action: Arc::new(action),
            headers,
            ip,
        };
        let done = self.step(&caller, runner, step, body).await;
        drop(memory);
        done.unwrap_or_else(|refusal| refusal)
    }

    async fn step(
        &self,
        caller: &Caller,
        runner: &Arc<Runner>,
        step: Step,
        body: Value,
    ) -> Reply<JsonResponse> {
        let start = |stage| {
            let runner = runner.clone();
            move |go: &Go| runner.launch(go.job, stage)
        };
        Ok(match step {
            Step::Connect => return self.connect(caller, &body).await,
            Step::Token => return self.renew(caller, runner, &body).await,
            Step::Cancel => return self.cancel(caller, runner).await,
            Step::Csv => return no(500, SERVER),
            Step::Settings => ok(self
                .decide(caller, move |db, p| desk::settings(db, p, &body), |_| ())
                .await?),
            Step::Plan => {
                let go = self
                    .decide(caller, desk::plan, start(Stage::Export))
                    .await?;
                answer(202, go.view)
            }
            Step::Retry => {
                let go = self
                    .decide(caller, desk::retry, start(Stage::Export))
                    .await?;
                answer(202, go.view)
            }
            Step::Start => {
                let free = disk::free_space(&runner.data).ok();
                let work = move |db: &Connection, p: &Policy<'_>| desk::start(db, p, free);
                let go = self.decide(caller, work, start(Stage::Load)).await?;
                runner.forget(go.job);
                answer(202, go.view)
            }
            Step::Seen => {
                self.decide(caller, |db, _| Ok(Ok(jobs::seen(db)?)), |()| ())
                    .await?;
                ok(json!({"ok": true}))
            }
        })
    }

    async fn connect(&self, caller: &Caller, body: &Value) -> Reply<JsonResponse> {
        // Право проверяется раньше полей, а занятость — после них.
        let (owner, vacant) = self
            .look(caller, |db, p| Ok(Ok((p.me(), desk::vacant(db)?))))
            .await?;
        let bitrix = match &body["source"] {
            Value::Null if body.get("source").is_none() => false,
            v if v == "amo" => false,
            v if v == "bitrix24" => true,
            _ => return no(400, "Неизвестный источник переезда"),
        };
        let secret = if bitrix {
            ["webhook", "token", "url"]
                .into_iter()
                .map(|k| &body[k])
                .find(|v| !v.is_null())
                .and_then(Value::as_str)
        } else {
            body["token"].as_str()
        };
        let url = if bitrix {
            webhook_origin(secret.unwrap_or_default().trim_matches(crm_core::space))
        } else {
            account_url(body["url"].as_str().unwrap_or_default())
        }
        .map_err(|e| refused(&e, bitrix))?;
        let token = token_of(secret)?;
        vacant?;
        let overview = async {
            Source::new(&url, &token, request(), total())?
                .overview()
                .await
        }
        .await
        .map_err(|e| refused(&e, bitrix))?;
        let work = move |db: &Connection, _: &Policy<'_>| {
            desk::connect(db, owner, &url, &token, &overview)
        };
        Ok(answer(201, self.decide(caller, work, |_| ()).await?))
    }

    async fn renew(
        &self,
        caller: &Caller,
        runner: &Arc<Runner>,
        body: &Value,
    ) -> Reply<JsonResponse> {
        let job: Job = self.look(caller, |db, _| desk::paused(db)).await?;
        let bitrix = job.bitrix();
        let token = token_of(body["token"].as_str());
        if bitrix {
            let portal = token.as_deref().ok().map(webhook_origin);
            match portal {
                Some(Ok(portal)) if portal == job.url => (),
                Some(Ok(_)) => return no(400, "Нужен вебхук того же портала Битрикс24"),
                _ => return no(400, WEBHOOK_HINT),
            }
        }
        let token = token?;
        async {
            Source::new(&job.url, &token, request(), total())?
                .check()
                .await
        }
        .await
        .map_err(|e| refused(&e, bitrix))?;
        let (id, runner) = (job.id, runner.clone());
        let work = move |db: &Connection, _: &Policy<'_>| desk::renew(db, id, &token);
        let go = self
            .decide(caller, work, move |go| runner.launch(go.job, Stage::Export))
            .await?;
        Ok(ok(go.view))
    }

    // Идущую работу отмена останавливает без записи: ворота в это время может держать сам перенос.
    async fn cancel(&self, caller: &Caller, runner: &Arc<Runner>) -> Reply<JsonResponse> {
        let told = |view: Value| ok(json!({"ok": true, "cancelling": true, "job": view}));
        let (job, line) = self.look(caller, |db, _| desk::cancelled(db)).await?;
        if runner.stop(&job, &line) {
            runner.forget(job.id);
            return Ok(told(view::slim(&job)));
        }
        let at = runner.clone();
        // Работа могла начаться между снимком и записью: Err — её остановил исполнитель.
        let work = move |db: &Connection, _: &Policy<'_>| -> Verdict<Result<Go, Value>> {
            Ok(match desk::cancelled(db)? {
                Err(refusal) => Err(refusal),
                Ok((job, line)) if at.stop(&job, &line) => Ok(Err(view::slim(&job))),
                Ok(_) => desk::cancel(db)?.map(Ok),
            })
        };
        match self.decide(caller, work, |_| ()).await? {
            Err(view) => Ok(told(view)),
            Ok(go) => {
                runner.clean(go.job).await;
                Ok(ok(json!({"ok": true, "cancelling": false, "job": go.view})))
            }
        }
    }

    // ── файл выгрузки ОМА ──

    /// POST /api/migration/csv: тело — сам файл, имя — в X-File-Name.
    pub(crate) async fn migration_csv(
        &self,
        action: Write,
        req: &mut Request,
        access: Access,
    ) -> Option<Response> {
        let Some(runner) = self.gate.migration.get().cloned() else {
            return early(error(500, SERVER));
        };
        let headers = req.headers().clone();
        let ip = client_ip(&headers, access)?;
        if let Some(r) = site(&headers) {
            return early(r);
        }
        let (rate, key) = match self.rate(&headers, req.uri().path(), &ip, false).await {
            Ok(found) => found,
            Err(response) => return Some(response),
        };
        let wait = self.limit.take(&rate.bucket);
        if wait > 0. {
            return early(JsonResponse::too_many(wait));
        }
        if let Some(id) = key
            && let Err(refusal) = self.touch(id, &headers).await
        {
            return early(refusal);
        }
        let caller = Caller {
            action: Arc::new(action),
            headers,
            ip,
        };
        Some(match self.take_csv(&caller, &runner, req).await {
            Ok(done) => reply(done, false),
            // Остаток тела дочитывается вхолостую: браузер получит текст, а не обрыв связи.
            Err(refusal) => return early(refusal),
        })
    }

    async fn take_csv(
        &self,
        caller: &Caller,
        runner: &Arc<Runner>,
        req: &mut Request,
    ) -> Reply<JsonResponse> {
        let (owner, vacant) = self
            .look(caller, |db, p| Ok(Ok((p.me(), desk::vacant(db)?))))
            .await?;
        let name = header_text(&caller.headers, "x-file-name").unwrap_or_default();
        let Some(name) = file_name(&name) else {
            return no(400, "Выберите файл выгрузки сделок ОМА (CSV)");
        };
        let declared = caller.headers.get(header::CONTENT_LENGTH);
        let declared = declared.and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
        if declared.is_some_and(|n| n > csv::MAX_BYTES) {
            return no(413, csv::TOO_BIG);
        }
        vacant?;
        // Пока задания нет, файл лежит рядом с папками заданий. Потом его уносит задание.
        let root = runner.data.join("migrations");
        let file = Temp(root.join(format!("upload-{}.csv", random_hex(12))));
        let size = match receive(req, &root, &file.0).await {
            Ok(size) => size,
            Err(Broken::TooBig) => return no(413, csv::TOO_BIG),
            Err(Broken::Disk(e)) => return Err(disk_error(&e)),
            Err(Broken::Link) => {
                return no(
                    400,
                    "Файл не загрузился: связь оборвалась. Загрузите его ещё раз",
                );
            }
        };
        if size == 0 {
            return no(400, "Файл пустой");
        }
        let overview = match runner::read_csv(file.0.clone(), name.clone()).await {
            Ok(overview) => overview,
            Err(e) if e.human => {
                if !e.reason.is_empty() {
                    eprintln!("переезд: разбор файла ОМА: {}", e.reason);
                }
                return no(400, &jobs::scrub(&e.text, None, 300));
            }
            Err(e) => {
                eprintln!("переезд: разбор файла ОМА: {}", e.text);
                return no(500, SERVER);
            }
        };
        let (data, from) = (runner.data.clone(), file.0.clone());
        let work = move |db: &Connection, _: &Policy<'_>| {
            desk::connect_csv(db, owner, &name, &overview, |id| {
                make_dir(&jobs::dir(&data, id))?;
                std::fs::rename(&from, jobs::csv_file(&data, id))
            })
        };
        match self.decide(caller, work, |_| ()).await? {
            Ok(view) => Ok(answer(201, view)),
            Err(e) => {
                eprintln!("переезд: загрузка файла ОМА: {}", code(&e));
                Err(disk_error(&e))
            }
        }
    }
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn make_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}
fn disk_error(e: &std::io::Error) -> JsonResponse {
    match code(e).as_str() {
        "ENOSPC" | "EDQUOT" | "EROFS" | "EACCES" | "EPERM" | "EIO" => error(507, NO_DISK),
        _ => error(500, SERVER),
    }
}

// Последняя часть пути без служебных символов, до 200 знаков.
fn file_name(raw: &str) -> Option<String> {
    let name = decode_uri_component(raw)?;
    let last = name.rsplit(['\\', '/']).next().unwrap_or_default();
    let clean: String = last.chars().filter(|c| !c.is_ascii_control()).collect();
    let name = clean.trim_matches(crm_core::space);
    (!name.is_empty() && name.encode_utf16().count() <= 200).then(|| name.to_owned())
}

enum Broken {
    TooBig,
    Disk(std::io::Error),
    Link,
}
impl From<std::io::Error> for Broken {
    fn from(e: std::io::Error) -> Self {
        Self::Disk(e)
    }
}

// Тело сразу в файл: в памяти только текущий кусок. Остаток после отказа остаётся в запросе.
async fn receive(req: &mut Request, root: &Path, file: &Path) -> Result<u64, Broken> {
    make_dir(root)?;
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)?;
    let mut stream = std::mem::take(req.body_mut()).into_data_stream();
    let read = async {
        let mut size = 0;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| Broken::Link)?;
            size += chunk.len() as u64;
            if size > csv::MAX_BYTES {
                return Err(Broken::TooBig);
            }
            out.write_all(&chunk)?;
        }
        Ok(size)
    };
    let done = tokio::time::timeout(crate::body::RECEIVE, read)
        .await
        .unwrap_or(Err(Broken::Link));
    if done.is_err() {
        *req.body_mut() = Body::from_stream(stream);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_tokens() {
        assert_eq!(file_name("%D0%B0%2Fb%0A.csv").as_deref(), Some("b.csv"));
        assert_eq!(file_name(r"C:\x\y.csv").as_deref(), Some("y.csv"));
        for bad in ["", "%", "a/", &"x".repeat(201)] {
            assert_eq!(file_name(bad), None, "{bad}");
        }
        assert_eq!(token_of(Some(" ab ")).unwrap(), "ab");
        assert!(token_of(Some("a b")).unwrap_err().body.contains("лишние"));
        assert!(token_of(None).unwrap_err().body.contains("Вставьте"));
    }

    #[test]
    fn source_errors() {
        let silent = Error::transient("секрет", None);
        assert_eq!(refused(&silent, false).status, 502);
        assert!(refused(&silent, false).body.contains("не отвечает"));
        let down = refused(&Error::answered("секрет", 500), false);
        assert!(down.body.contains("(ответ 500)") && !down.body.contains("секрет"));
        let auth = Error::Auth {
            text: String::new(),
            status: Some(401),
        };
        assert_eq!(refused(&auth, true).status, 401);
    }
}
