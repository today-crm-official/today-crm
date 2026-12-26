//! Исполнитель переезда. Маршруты переводят задание в новое
//! состояние короткой записью, а долгую работу ведёт задача tokio: выгрузка → план, затем
//! перенос по воронкам.
//!
//! Выгрузка только читает источник, ворота записи открыты. Разбор файла, план и перенос считает
//! дочерний процесс `--migrate`. На каждую воронку ворота закрываются, между воронками есть пауза,
//! ждущие записи успевают пройти. «Готово» пишет сама транзакция переноса: после перезапуска
//! сделанное пропускается, прерванное откатывает SQLite, и воронка переносится заново.
//!
//! Токен не попадает в журнал, ход и отчёт: тексты ошибок дополнительно чистятся от него.
use super::{
    amo_export::{FILES_VERSION, Files, Options, Progress},
    error::{Cancel, Error, Stop},
    source::{Source, source_name},
};
use crate::{
    child::{self, Stop as Lost},
    gate::Gate,
};
use crm_core::{
    db::{self, Readers, Writer},
    import::desk::setting,
    migration::{
        self, LoadJob, PlanJob, PlanPipeline, Target,
        csv::{self, CsvJob},
        jobs::{self, Job},
        view,
    },
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    runtime::Handle,
    sync::OwnedRwLockReadGuard,
    time::{Instant, MissedTickBehavior, interval, sleep},
};

const CRASH_EXPORT: &str =
    "Выгрузка остановилась из-за ошибки сервера. Повторите её: она продолжится с того же места";
const CRASH: &str = "Переезд остановился из-за ошибки сервера. Готовые воронки остались в CRM";
const NO_DIR: &str = "Выгрузки этой воронки нет на диске";
const LOOSE_NAME: &str = "Контакты и компании без сделок";

fn ms(name: &str, fallback: u64) -> Duration {
    Duration::from_millis(setting(name, fallback))
}
/// Предел одной воронки, он же у плана и разбора файла.
fn pipeline_limit() -> Duration {
    ms("MIGRATION_PIPELINE_LIMIT_MS", 600_000)
}
fn minutes(limit: Duration) -> u64 {
    ((limit.as_millis() as u64 + 30_000) / 60_000).max(1)
}

// ── дочерний процесс ──

#[derive(Serialize, Deserialize)]
pub enum Task {
    Plan(PlanJob),
    Load(LoadJob),
    Csv(CsvJob),
}
#[derive(Serialize, Deserialize)]
enum Answer {
    Done(Value),
    // Текст, который можно показать человеку как есть.
    Human(String),
    Failed(String),
}

fn work(task: Task, alive: impl FnOnce() -> bool) -> Answer {
    let open = |owner: Option<i64>, write| {
        crm_core::import::open(&db::file_path(), owner.unwrap_or(0), true, write)
            .map_err(migration::Fail::from)
    };
    let done = match task {
        Task::Csv(job) => {
            return match csv::run(&job) {
                Ok(v) => Answer::Done(v),
                Err(csv::Fail::Human(text)) => Answer::Human(text),
                Err(csv::Fail::Io(e)) => Answer::Failed(e.to_string()),
            };
        }
        Task::Plan(job) => open(None, false).and_then(|db| migration::compute_plan(&db, &job)),
        Task::Load(job) => open(job.owner, true)
            .and_then(|db| migration::load(&db, &job, alive))
            .map(|loaded| json!(loaded)),
    };
    done.map_or_else(|e| Answer::Failed(e.to_string()), Answer::Done)
}

/// Дочерний процесс: задание на входе, итог на выходе.
pub fn worker() -> crate::Result<()> {
    child::worker(crate::budget::Work::Migrate, work)
}

/// Почему работа процесса не дала итога. reason — подробность для журнала сервера.
pub struct Flop {
    pub text: String,
    pub human: bool,
    pub reason: String,
}
async fn compute(task: &Task, lost: fn(bool, Duration) -> String) -> Result<Value, Flop> {
    let limit = pipeline_limit();
    let flop = |text, human, reason| {
        Err(Flop {
            text,
            human,
            reason,
        })
    };
    match child::run("--migrate", task, limit).await {
        Ok(Answer::Done(v)) => Ok(v),
        Ok(Answer::Human(text)) => flop(text, true, String::new()),
        Ok(Answer::Failed(text)) => flop(text, false, String::new()),
        Err(Lost::Timeout) => flop(lost(true, limit), true, String::new()),
        Err(Lost::Failed(why)) => flop(lost(false, limit), true, why),
    }
}
fn lost_csv(timeout: bool, limit: Duration) -> String {
    if timeout {
        format!("разбор файла не уложился в {} мин", minutes(limit))
    } else {
        "на сервере не хватило памяти на разбор файла. Выгрузите сделки из ОМА частями, например по воронкам".into()
    }
}
fn lost_plan(timeout: bool, limit: Duration) -> String {
    if timeout {
        format!("расчёт не уложился в {} мин", minutes(limit))
    } else {
        "на сервере не хватило памяти или расчёт прервался. Повторите выгрузку с меньшим числом воронок".into()
    }
}
fn lost_load(timeout: bool, limit: Duration) -> String {
    if timeout {
        format!(
            "Перенос воронки не уложился в {} мин и остановлен. Ничего из этой воронки не записано",
            minutes(limit)
        )
    } else {
        "Перенос воронки остановился: на сервере не хватило памяти или перенос прервался. Из этой воронки ничего не записано".into()
    }
}

/// Обзор файла выгрузки ОМА для маршрута загрузки.
pub async fn read_csv(file: PathBuf, name: String) -> Result<Value, Flop> {
    let task = Task::Csv(CsvJob {
        file,
        name,
        pipelines: vec![],
    });
    let mut read = compute(&task, |timeout, limit| {
        format!("Файл не разобрался: {}", lost_csv(timeout, limit))
    })
    .await?;
    Ok(read["overview"].take())
}

// ── работа над заданием ──

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stage {
    Export,
    Load,
}

struct Run {
    cancel: Cancel,
    // Строки журнала, пришедшие во время работы: сама отмена в базу не пишет, её могут держать
    // ворота. None — итог уже пишется, отмене пора идти обычным путём.
    lines: Mutex<Option<Vec<(Job, String)>>>,
}

/// Чем кончилась работа. Состояние задания меняет close одной транзакцией с журналом.
enum End {
    Planned(Value),
    Loaded,
    Cancelled,
    // Источник не принял токен: выгрузка ждёт новый.
    Paused { text: String, key: String },
    // Выгрузка встала, папка и токен остаются для повтора.
    Halted { text: String, key: Option<String> },
    // Продолжать нечего.
    Failed(String),
    // Ошибка самого сервера.
    Crash(String),
    // Задание уже в другом состоянии.
    Nothing,
}
impl From<db::Error> for End {
    fn from(e: db::Error) -> Self {
        Self::Crash(e.to_string())
    }
}
impl From<Stop> for End {
    fn from(_: Stop) -> Self {
        Self::Cancelled
    }
}
fn halted<T>(text: String, key: Option<&str>) -> Result<T, End> {
    Err(End::Halted {
        text,
        key: key.map(str::to_owned),
    })
}

pub struct Runner {
    gate: Gate,
    writer: Writer,
    readers: Readers,
    // Папка базы: в ней migrations/<номер задания>.
    pub data: PathBuf,
    uploads: Option<PathBuf>,
    runs: Mutex<HashMap<i64, Arc<Run>>>,
    pub(super) counting: tokio::sync::Mutex<Option<super::routes::Counting>>,
    // Работу начинает поток писателя сразу после COMMIT, а он вне tokio.
    tokio: Handle,
}

// Файлы воронки скачаны по нынешним правилам и повтора не ждут.
fn files_done(summary: &Value) -> bool {
    let waits = |k: &str| summary[k].as_f64().is_some_and(|n| n > 0.0);
    summary["files_version"] == FILES_VERSION && !waits("files_retry") && !waits("files_soft")
}
fn set_entry(progress: &mut Value, key: &str, entry: Value) {
    if key == "loose" {
        progress["loose"] = entry;
    } else {
        progress["pipelines"][key] = entry;
    }
}

struct Exporting<'a> {
    run: &'a Run,
    job: &'a Job,
    token: &'a str,
    files: Files,
}
enum What<'a> {
    Pipeline(i64),
    Loose(&'a HashSet<String>, &'a HashSet<String>),
}
impl Exporting<'_> {
    fn end(&self, error: Error, key: &str, name: &str, limit: Duration) -> End {
        let text = match error {
            Error::Stopped(Stop::Cancelled) => return End::Cancelled,
            Error::Auth { .. } => {
                return End::Paused {
                    text: if self.job.bitrix() {
                        "Битрикс24 не принимает вебхук. Укажите новый вебхук того же портала"
                    } else {
                        "ОМА не принимает токен. Введите новый токен, выгрузка продолжится с того же места"
                    }
                    .into(),
                    key: key.into(),
                };
            }
            Error::Stopped(Stop::Deadline) => format!(
                "Выгрузка воронки «{name}» не уложилась в срок ({} мин) и остановлена",
                minutes(limit)
            ),
            Error::Disk { text, .. } => text,
            other => format!(
                "Выгрузка из {} остановилась: {}. Повторите выгрузку: она продолжится с того же места",
                source_name(&self.job.url),
                jobs::scrub(&other.to_string(), Some(self.token), 500)
            ),
        };
        End::Halted {
            text,
            key: Some(key.into()),
        }
    }
}

impl Runner {
    fn new(gate: Gate, writer: Writer, readers: Readers) -> Arc<Self> {
        let file = std::path::absolute(db::file_path()).unwrap_or_else(|_| db::file_path());
        Arc::new(Self {
            gate,
            writer,
            readers,
            data: file.parent().unwrap_or(Path::new(".")).to_owned(),
            uploads: crm_core::maintenance::upload_dir(),
            runs: Mutex::default(),
            counting: tokio::sync::Mutex::default(),
            tokio: Handle::current(),
        })
    }

    // ── база ──

    // Срока нет: задание в памяти, и потерять его итог хуже, чем подождать чужую загрузку.
    async fn permit(&self) -> OwnedRwLockReadGuard<bool> {
        loop {
            let deadline = Instant::now() + Duration::from_secs(60);
            if let Some(permit) = self.gate.permit(deadline).await {
                return permit;
            }
            sleep(Duration::from_secs(1)).await;
        }
    }
    async fn write<T: Send + 'static>(
        &self,
        change: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> db::Result<T> {
        let permit = self.permit().await;
        // Разрешение уходит вместе с итогом: ворота не закроются до COMMIT.
        let (value, _permit) = self
            .writer
            .write(move |db, _| Ok((change(db)?, permit)))
            .await?;
        Ok(value)
    }
    async fn patch(
        &self,
        id: i64,
        edit: impl FnOnce(&mut Value) + Send + 'static,
    ) -> db::Result<()> {
        self.write(move |db| jobs::patch(db, id, edit)).await
    }
    async fn patch_entry(&self, id: i64, key: &str, fields: Value) -> db::Result<()> {
        let key = key.to_owned();
        self.write(move |db| jobs::patch_entry(db, id, &key, fields))
            .await
    }
    // Ход выгрузки. Занятые ворота его не ждут: следующий шаг запишет более свежий.
    async fn advance(&self, id: i64, key: &str, entry: Value) {
        let permit = self.gate.open.clone().try_read_owned();
        let Some(permit) = permit.ok().filter(|open| **open) else {
            return;
        };
        let key = key.to_owned();
        let saved = self
            .writer
            .write(move |db, _| Ok((jobs::patch_entry(db, id, &key, entry)?, permit)))
            .await;
        if let Err(e) = saved {
            eprintln!("переезд {id}: ход выгрузки не записан: {e}");
        }
    }
    /// Токен стёрт из строки, но остаётся в старых страницах журнала WAL.
    pub async fn drop_wal(&self) {
        let done = self.writer.steps(|s| s.outside(jobs::drop_wal)).await;
        if let Err(e) = done {
            eprintln!("переезд: журнал WAL не сброшен: {e}");
        }
    }
    pub async fn remove_dir(&self, dir: PathBuf) {
        let gone = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(dir)).await;
        if let Ok(Err(e)) = gone
            && e.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("переезд: папка выгрузки не удалена: {e}");
        }
    }
    /// Задание закончено: его токен, папка и счёт сделок больше не нужны.
    pub async fn clean(self: &Arc<Self>, id: i64) {
        self.forget(id);
        self.drop_wal().await;
        self.remove_dir(jobs::dir(&self.data, id)).await;
    }

    // ── запуск и отмена ──

    /// Начать работу. Вызывают из committed-части записи, которая перевела задание в новое
    /// состояние: следующая запись уже видит исполнителя.
    pub fn launch(self: &Arc<Self>, id: i64, stage: Stage) {
        let run = Arc::new(Run {
            cancel: Cancel::default(),
            lines: Mutex::new(Some(vec![])),
        });
        {
            let mut runs = self.runs.lock().unwrap();
            if runs.contains_key(&id) {
                return;
            }
            runs.insert(id, run.clone());
        }
        let me = self.clone();
        self.tokio.spawn(async move {
            let (inner, r) = (me.clone(), run.clone());
            let work = tokio::spawn(async move {
                match stage {
                    Stage::Export => inner.export(&r, id).await,
                    Stage::Load => inner.load(&r, id).await,
                }
            });
            let end = match work.await {
                Ok(Ok(end) | Err(end)) => end,
                Err(e) => End::Crash(e.to_string()),
            };
            me.close(run, id, stage, end).await;
        });
    }

    /// Остановить идущую работу. Базу не трогает: строку журнала допишет сам исполнитель.
    /// false — над заданием никто не работает.
    pub fn stop(&self, job: &Job, line: &str) -> bool {
        let Some(run) = self.runs.lock().unwrap().get(&job.id).cloned() else {
            return false;
        };
        let mut lines = run.lines.lock().unwrap();
        let Some(lines) = lines.as_mut() else {
            return false;
        };
        lines.push((job.clone(), line.to_owned()));
        run.cancel.cancel();
        true
    }

    // Итог работы: состояние задания и строки журнала одной транзакцией.
    async fn close(self: &Arc<Self>, run: Arc<Run>, id: i64, stage: Stage, end: End) {
        if let End::Crash(why) = &end {
            eprintln!("переезд {id}: сбой исполнителя: {why}");
        }
        let permit = self.permit().await;
        let me = self.clone();
        let saved = self
            .writer
            .write_then(
                move |db, _| {
                    let mut lines = run.lines.lock().unwrap().take().unwrap_or_default();
                    for (job, line) in lines.drain(..) {
                        jobs::journal(db, &job, &line)?;
                    }
                    let Some(job) = jobs::get(db, id)? else {
                        return Ok((None, permit));
                    };
                    if matches!(end, End::Nothing) && run.cancel.stopped().is_none() {
                        return Ok((Some(job), permit));
                    }
                    settle(db, &job, stage, run.cancel.stopped().is_some(), end)?;
                    let job = jobs::get(db, id)?.unwrap_or(job);
                    jobs::journal(db, &job, &jobs::result_text(&job))?;
                    Ok((Some(job), permit))
                },
                move |_| {
                    me.runs.lock().unwrap().remove(&id);
                },
            )
            .await;
        let job = match saved {
            Ok((job, _permit)) => job,
            Err(e) => {
                eprintln!("переезд {id}: статус не записан: {e}");
                self.runs.lock().unwrap().remove(&id);
                return;
            }
        };
        let Some(job) = job else { return };
        if !job.error.is_empty() {
            eprintln!("переезд {id}: {}", job.error);
        }
        if job.is(jobs::FINISHED) {
            self.clean(id).await;
        } else if !job.is(jobs::EDITABLE) {
            self.forget(id);
        }
    }

    // ── выгрузка ──

    async fn export(&self, run: &Run, id: i64) -> Result<End, End> {
        let found = self
            .readers
            .read(move |db| Ok((jobs::get(db, id)?, jobs::token(db, id)?)))
            .await?;
        let (Some(job), token) = found else {
            return Ok(End::Nothing);
        };
        if job.status != "exporting" {
            return Ok(End::Nothing);
        }
        let csv = job.csv();
        let token = match token.filter(|t| !t.is_empty()) {
            Some(token) => token,
            None if csv => String::new(),
            None => {
                return Err(End::Failed(
                    if job.bitrix() {
                        "Вебхука Битрикс24 нет. Подключитесь заново"
                    } else {
                        "Токена ОМА нет. Подключитесь заново"
                    }
                    .into(),
                ));
            }
        };
        let files = view::files(&job.settings);
        let pipes = jobs::pipelines(&job.settings);
        let keys: Vec<String> = pipes.iter().map(|p| p.key.clone()).collect();
        // У файла выгрузки каждая строка — сделка, контактов без сделок в нём нет.
        let loose = job.settings["loose"] == true && !csv;
        // Другой выбор воронок или файлов — другие пропуски: «без сделок» выгружается заново.
        let basis = {
            let mut sorted = keys.clone();
            sorted.sort();
            json!({"keys": sorted, "files": files}).to_string()
        };
        let progress = {
            let (keys, basis) = (keys.clone(), basis.clone());
            self.write(move |db| {
                jobs::patch(db, id, |p| {
                    let mut pipelines = json!({});
                    for key in &keys {
                        let old = p["pipelines"][key].take();
                        pipelines[key] = if old.is_null() {
                            json!({"state": "wait"})
                        } else {
                            old
                        };
                    }
                    p["pipelines"] = pipelines;
                    p["phase"] = "export".into();
                    if loose && p["loose"]["basis"] != basis.as_str() {
                        p["loose"] = json!({"state": "wait", "basis": basis});
                    }
                    if let Some(p) = p.as_object_mut() {
                        p.shift_remove("plan");
                        if !loose {
                            p.shift_remove("loose");
                        }
                    }
                })?;
                jobs::set_error(db, id, "")?;
                Ok(jobs::get(db, id)?.map(|j| j.progress).unwrap_or_default())
            })
            .await?
        };
        let dir = |key: &str| jobs::export_dir(&self.data, id, key);

        if csv {
            self.split(run, &job, &pipes, files).await?;
        }
        let x = Exporting {
            run,
            job: &job,
            token: &token,
            files: match files {
                "all" => Files::All,
                "none" => Files::None,
                _ => Files::Open,
            },
        };
        for p in pipes.iter().filter(|_| !csv) {
            let entry = &progress["pipelines"][&p.key];
            if entry["state"] == "exported"
                && entry["files"] == files
                && files_done(&entry["summary"])
            {
                continue;
            }
            let name = if p.name.is_empty() {
                format!("#{}", p.id)
            } else {
                p.name.clone()
            };
            let summary = self
                .step(&x, &p.key, &name, &dir(&p.key), What::Pipeline(p.id))
                .await?;
            let (key, files) = (p.key.clone(), files.to_owned());
            self.patch(id, move |p| {
                set_entry(
                    p,
                    &key,
                    json!({"state": "exported", "files": files, "summary": summary}),
                );
            })
            .await?;
        }
        let entry = &progress["loose"];
        if loose && !(entry["state"] == "exported" && files_done(&entry["summary"])) {
            let place = dir("loose");
            if entry["state"] == "wait" {
                self.remove_dir(place.clone()).await;
            }
            let dirs: Vec<PathBuf> = keys.iter().map(|k| dir(k)).collect();
            let ids = tokio::task::spawn_blocking(move || {
                migration::ids(&dirs).map_err(|e| e.to_string())
            });
            let ids = run.cancel.guard(ids).await.map_err(|_| End::Cancelled)?;
            let (contacts, companies) = match ids.unwrap_or_else(|e| Err(e.to_string())) {
                Ok(ids) => ids,
                Err(e) => {
                    return halted(
                        format!(
                            "Выгрузка остановилась: сервер не смог прочитать список выгруженных воронок ({})",
                            jobs::scrub(&e, Some(&token), 500)
                        ),
                        Some("loose"),
                    );
                }
            };
            let what = What::Loose(&contacts, &companies);
            let summary = self.step(&x, "loose", LOOSE_NAME, &place, what).await?;
            self.patch(id, move |p| {
                p["loose"] = json!({"state": "exported", "basis": basis, "summary": summary});
            })
            .await?;
        }
        run.cancel.check().map_err(|_| End::Cancelled)?;
        self.patch(id, |p| p["phase"] = "plan".into()).await?;
        // Порядок воронок тот же, что у переноса: план склеивает дубли в той же очерёдности.
        let task = Task::Plan(PlanJob {
            pipelines: self.places(id, &pipes),
            loose: loose.then(|| dir("loose")),
            settings: job.settings.clone(),
            disk: self.uploads.clone().unwrap_or_else(|| self.data.clone()),
        });
        match self.quiet(run, &task, lost_plan).await? {
            Ok(plan) => Ok(End::Planned(plan)),
            Err(e) => halted(
                format!(
                    "План переезда не построился: {}",
                    jobs::scrub(&e.text, Some(&token), 500)
                ),
                None,
            ),
        }
    }

    fn places(&self, id: i64, pipes: &[jobs::Pipe]) -> Vec<PlanPipeline> {
        pipes
            .iter()
            .map(|p| PlanPipeline {
                id: p.id,
                dir: jobs::export_dir(&self.data, id, &p.key),
            })
            .collect()
    }

    // Работа без записи в базу: отмена убивает процесс сразу.
    async fn quiet(
        &self,
        run: &Run,
        task: &Task,
        lost: fn(bool, Duration) -> String,
    ) -> Result<Result<Value, Flop>, End> {
        let done = run.cancel.guard(compute(task, lost)).await;
        let done = done.map_err(|_| End::Cancelled)?;
        if let Err(e) = &done
            && !e.reason.is_empty()
        {
            eprintln!("переезд: процесс расчёта: {}", e.reason);
        }
        Ok(done)
    }

    // Файл выгрузки раскладывается по папкам воронок заново на каждый план: это секунды.
    async fn split(
        &self,
        run: &Run,
        job: &Job,
        pipes: &[jobs::Pipe],
        files: &'static str,
    ) -> Result<(), End> {
        let keys: Vec<String> = pipes.iter().map(|p| p.key.clone()).collect();
        let waiting = keys.clone();
        self.patch(job.id, move |p| {
            for key in waiting {
                p["pipelines"][&key] = json!({"state": "exporting", "step": "csv"});
            }
        })
        .await?;
        let task = Task::Csv(CsvJob {
            file: jobs::csv_file(&self.data, job.id),
            name: job.name.clone(),
            pipelines: self.places(job.id, pipes),
        });
        let mut split = match self.quiet(run, &task, lost_csv).await? {
            Ok(split) => split,
            Err(e) => {
                return halted(format!("Файл выгрузки ОМА не разобрался: {}", e.text), None);
            }
        };
        self.patch(job.id, move |p| {
            for key in keys {
                let summary = split["summaries"][&key].take();
                p["pipelines"][&key] =
                    json!({"state": "exported", "files": files, "summary": summary});
            }
        })
        .await?;
        Ok(())
    }

    // Одна воронка или «без сделок» со своим сроком. Ход пишется раз в секунду.
    async fn step(
        &self,
        x: &Exporting<'_>,
        key: &str,
        name: &str,
        dir: &Path,
        what: What<'_>,
    ) -> Result<Value, End> {
        let limit = ms("MIGRATION_EXPORT_LIMIT_MS", 4 * 3_600_000);
        let cancel = x.run.cancel.until(limit);
        let end = |e| x.end(e, key, name, limit);
        let source = Source::new(&x.job.url, x.token, None, cancel.clone()).map_err(end)?;
        let seen = Mutex::new(None);
        let progress = |p: Progress<'_>| {
            *seen.lock().unwrap() = Some(json!({
                "state": "exporting", "step": p.step, "done": p.done, "total": p.total,
            }));
        };
        let overview = &x.job.progress["overview"];
        let mut options = Options {
            files: x.files,
            progress: &progress,
            overview: (!overview.is_null()).then_some(overview),
            ..Options::default()
        };
        if let What::Loose(contacts, companies) = what {
            options.skip_contacts = Some(contacts);
            options.skip_companies = Some(companies);
        }
        let work = async {
            match what {
                What::Pipeline(id) => source.export_pipeline(id, dir, &options).await,
                What::Loose(..) => source.export_loose(dir, &options).await,
            }
        };
        tokio::pin!(work);
        let mut tick = interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let summary = loop {
            tokio::select! {
                biased;
                done = &mut work => break done,
                _ = tick.tick() => {
                    let now = seen.lock().unwrap().take();
                    if let Some(now) = now {
                        self.advance(x.job.id, key, now).await;
                    }
                }
            }
        };
        // Шаг, на котором выгрузка встала, виден на экране и после остановки.
        let last = seen.lock().unwrap().take();
        if let Some(last) = last
            && x.run.cancel.stopped().is_none()
        {
            self.advance(x.job.id, key, last).await;
        }
        // Сбои отдельных файлов выгрузка складывает в список: отмену после них видно только здесь.
        summary
            .and_then(|s| cancel.check().map(|()| s))
            .map_err(end)
    }

    // ── перенос ──

    async fn load(&self, run: &Run, id: i64) -> Result<End, End> {
        let job = self.readers.read(move |db| jobs::get(db, id)).await?;
        let Some(job) = job.filter(|j| j.status == "loading") else {
            return Ok(End::Nothing);
        };
        self.write(move |db| {
            jobs::wipe_token(db, id)?;
            jobs::patch(db, id, |p| p["phase"] = "load".into())
        })
        .await?;
        self.drop_wal().await;
        let plan = &job.progress["plan"];
        let mut targets: Vec<(String, Option<Target>)> = jobs::pipelines(&job.settings)
            .into_iter()
            .map(|p| {
                let name = p.target.or_else(|| jobs::suggested(plan, &p.key));
                let target = Target {
                    id: p.id,
                    archive: p.archive,
                    name,
                };
                (p.key, Some(target))
            })
            .collect();
        if job.settings["loose"] == true {
            targets.push(("loose".into(), None));
        }
        let mut ran = false;
        for (key, target) in targets {
            run.cancel.check().map_err(|_| End::Cancelled)?;
            let before = job.entry(&key)["state"].clone();
            if before == "done" || before == "error" {
                continue;
            }
            // Между воронками ворота открыты: ждущие записи проходят.
            if ran {
                let pause = sleep(ms("MIGRATION_PAUSE_MS", 3000));
                run.cancel.guard(pause).await.map_err(|_| End::Cancelled)?;
            }
            let dir = jobs::export_dir(&self.data, id, &key);
            if !dir.is_dir() {
                self.patch_entry(id, &key, json!({"state": "error", "error": NO_DIR}))
                    .await?;
                continue;
            }
            self.patch_entry(id, &key, json!({"state": "loading", "error": null}))
                .await?;
            ran = true;
            let task = Task::Load(LoadJob {
                job: id,
                owner: job.owner,
                key: key.clone(),
                export: dir.clone(),
                uploads: self.uploads.clone(),
                settings: job.settings.clone(),
                target,
            });
            let mut done = self.transfer(run, &task).await;
            // Писали мимо замка: транзакция откатилась целиком, один повтор.
            if let Some(Err(e)) = &done
                && e.text.contains("database is locked")
            {
                eprintln!("переезд {id}, воронка {key}: база занята, повтор");
                done = self.transfer(run, &task).await;
            }
            match done {
                // Отмена пришла, пока ждали замок: воронка не начиналась.
                None => {
                    let state = if before.is_null() {
                        "wait".into()
                    } else {
                        before
                    };
                    self.patch_entry(id, &key, json!({"state": state})).await?;
                    return Err(End::Cancelled);
                }
                Some(Ok(_)) => self.remove_dir(dir).await,
                Some(Err(e)) => {
                    eprintln!("переезд {id}, воронка {key}: {} {}", e.text, e.reason);
                    let text = jobs::scrub(&e.text, None, 500);
                    self.patch_entry(id, &key, json!({"state": "error", "error": text}))
                        .await?;
                }
            }
        }
        Ok(End::Loaded)
    }

    // Одна воронка при закрытых воротах. Начатую отмена не обрывает: транзакция дописывается.
    async fn transfer(&self, run: &Run, task: &Task) -> Option<Result<Value, Flop>> {
        self.gate.lock("gate:migration").await;
        let done = if run.cancel.stopped().is_some() {
            None
        } else {
            Some(compute(task, lost_load).await)
        };
        self.gate.unlock().await;
        // Тысячи новых сделок помечены «пересчитать» для поиска.
        self.gate.drain.notify_one();
        done
    }

    // ── запуск сервера и уборка ──

    async fn resume(self: &Arc<Self>) {
        match self.readers.read(jobs::unfinished).await {
            Ok(found) => {
                for (id, status) in found {
                    self.launch(
                        id,
                        if status == "loading" {
                            Stage::Load
                        } else {
                            Stage::Export
                        },
                    );
                }
            }
            Err(e) => eprintln!("переезд: прерванные задания не прочитаны: {e}"),
        }
    }
    async fn purge(self: &Arc<Self>) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        match self.write(move |db| jobs::purge(db, now)).await {
            Ok(gone) => {
                for id in gone {
                    self.clean(id).await;
                }
            }
            Err(e) => eprintln!("уборка заданий переезда: {e}"),
        }
    }
}

fn settle(
    db: &Connection,
    job: &Job,
    stage: Stage,
    cancelled: bool,
    end: End,
) -> rusqlite::Result<()> {
    let id = job.id;
    let fail = |text: &str| {
        jobs::set_error(db, id, text)?;
        jobs::set_status(db, id, jobs::LIVE, "failed").map(drop)
    };
    let halt = |text: &str, key: Option<&str>, status| {
        if let Some(key) = key {
            jobs::patch_entry(db, id, key, json!({"state": "paused"}))?;
        }
        jobs::set_error(db, id, text)?;
        jobs::set_status(db, id, &["exporting"], status).map(drop)
    };
    if cancelled {
        // Готовые воронки остались в CRM: отчёт о них нужен и при отмене.
        if stage == Stage::Load {
            jobs::set_report(db, id, &jobs::build_report(db, job, true)?)?;
        }
        return jobs::set_status(db, id, jobs::LIVE, "cancelled").map(drop);
    }
    match end {
        End::Planned(plan) => {
            jobs::patch(db, id, |p| {
                p["phase"] = "planned".into();
                p["plan"] = plan;
            })?;
            jobs::set_exported(db, id)?;
            jobs::set_status(db, id, &["exporting"], "planned").map(drop)
        }
        End::Loaded => {
            jobs::set_report(db, id, &jobs::build_report(db, job, false)?)?;
            jobs::set_status(db, id, &["loading"], "done").map(drop)
        }
        End::Paused { text, key } => halt(&text, Some(&key), "paused_auth"),
        End::Halted { text, key } => halt(&text, key.as_deref(), "failed_export"),
        End::Failed(text) => fail(&text),
        // Выгрузку не стираем: её можно повторить.
        End::Crash(_) if job.status == "exporting" => halt(CRASH_EXPORT, None, "failed_export"),
        End::Crash(_) => fail(CRASH),
        End::Cancelled | End::Nothing => Ok(()),
    }
}

/// Прерванные перезапуском задания продолжаются, брошенные на сутки — убираются.
pub fn spawn(gate: Gate, writer: Writer, readers: Readers) {
    let runner = Runner::new(gate.clone(), writer, readers);
    if gate.migration.set(runner.clone()).is_err() {
        return;
    }
    tokio::spawn(async move {
        runner.resume().await;
        let mut ticks = interval(Duration::from_secs(3600));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            runner.purge().await;
        }
    });
}
