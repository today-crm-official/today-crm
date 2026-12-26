//! Один расчёт загрузки в своём подключении.
//! План — снимок WAL только на чтение, блокировки записи нет.
//! Применение — BEGIN IMMEDIATE: данные, отметка «применён» и удаление строк плана
//! фиксируются вместе. Проблемы плана откатывают транзакцию в любом режиме.
use super::{Fail, Grant, Input, Outcome, Scope, new_deals, plans, update_deals};
use rusqlite::{Connection, OpenFlags, functions::FunctionFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Job {
    pub path: PathBuf,
    pub kind: String,
    pub plan_id: i64,
    pub settings: Value,
    pub grant: Grant,
    pub scope: Scope,
    pub columns: Vec<String>,
    pub rows_count: i64,
    pub apply: bool,
    // Сводка плана: применение обязано получить те же числа.
    pub expect: Option<Value>,
    // Только сверка: подержать расчёт, чтобы застать ответ «считается».
    pub hold: Duration,
}

pub struct Verdict {
    pub outcome: Outcome,
    pub committed: bool,
    pub mismatch: bool,
}

const MISMATCH: &str = "База изменилась после плана, постройте план заново";

impl Verdict {
    // Статус и сводка плана. None — применение
    // состоялось, отметку «применён» поставила сама транзакция.
    pub fn status(&self) -> Option<(&'static str, String)> {
        if self.committed {
            return None;
        }
        let o = &self.outcome;
        let (problems, total) = if self.mismatch {
            (json!([{"row": null, "text": MISMATCH}]), 1)
        } else {
            (json!(o.problems), o.problem_total)
        };
        let status = if total > 0 { "blocked" } else { "ready" };
        Some((
            status,
            crate::response::stringify(json!({
                "summary": o.summary,
                "problems": problems,
                "problemTotal": total,
                "warnings": o.warnings,
                "samples": o.samples,
            })),
        ))
    }
}

// Подключение потока: автор правок и тихий режим для триггеров истории, строчные
// буквы как в загрузке (ru_lower со сведением «ё» к «е»).
pub fn open(path: &Path, actor: i64, quiet: bool, write: bool) -> rusqlite::Result<Connection> {
    let flags = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::from_secs(30))?;
    db.set_prepared_statement_cache_capacity(128);
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA secure_delete=FAST;")?;
    db.pragma_update(None, "mmap_size", crate::db::mmap())?;
    register(&db, actor, quiet)?;
    Ok(db)
}

pub(super) fn register(db: &Connection, actor: i64, quiet: bool) -> rusqlite::Result<()> {
    crate::sql::register(db, crate::sql::Mode::Import)?;
    let flags = FunctionFlags::SQLITE_UTF8;
    db.create_scalar_function("crm_actor", 0, flags, move |_| {
        Ok((actor > 0).then_some(actor))
    })?;
    db.create_scalar_function("crm_quiet", 0, flags, move |_| Ok(i64::from(quiet)))
}

fn message(e: Fail) -> String {
    match e {
        Fail::Db(e) => e.to_string(),
        Fail::Crash(text) => text,
        Fail::Sheet(e) => e.text,
        Fail::Skip => "Строка отклонена вне расчёта".into(),
    }
}

// Ошибка здесь — сбой расчёта, а не проблема плана: план станет failed. alive
// спрашивают перед COMMIT: осиротевший процесс не должен записать то, чего уже не ждут.
pub fn compute(job: &Job, alive: impl FnOnce() -> bool) -> Result<Verdict, String> {
    let sql = |e: rusqlite::Error| e.to_string();
    let db = open(
        &job.path,
        job.grant.user_id,
        job.kind == "new_deals",
        job.apply,
    )
    .map_err(sql)?;
    let rows = plans::read_rows(&db, job.plan_id, job.rows_count).map_err(sql)?;
    // При любой ошибке и при панике транзакцию откатит закрытие подключения.
    db.execute_batch(if job.apply {
        "BEGIN IMMEDIATE"
    } else {
        "BEGIN"
    })
    .map_err(sql)?;
    let outcome = engine(&Input {
        db: &db,
        kind: &job.kind,
        plan_id: Some(job.plan_id),
        settings: &job.settings,
        grant: &job.grant,
        scope: &job.scope,
        rows: &rows,
        columns: &job.columns,
        apply: job.apply,
    })
    .map_err(message)?;
    if !job.hold.is_zero() {
        std::thread::sleep(job.hold)
    }
    let mut mismatch = false;
    let mut committed = false;
    if job.apply && outcome.problem_total == 0 {
        // Сравнение как в Node — по тексту JSON, вместе с порядком ключей.
        mismatch = job.expect.as_ref().is_some_and(|e| {
            crate::response::stringify(e) != crate::response::stringify(&outcome.summary)
        });
        if !mismatch {
            let result = json!({
                "summary": outcome.summary,
                "warnings": outcome.warnings,
                "samples": outcome.samples,
            });
            plans::mark_applied(&db, job.plan_id, &result, crate::maintenance::now_ms())
                .map_err(sql)?;
            if !alive() {
                return Err("Сервер остановлен".into());
            }
            db.execute_batch("COMMIT").map_err(sql)?;
            committed = true;
        }
    }
    if !committed {
        db.execute_batch("ROLLBACK").map_err(sql)?;
    }
    Ok(Verdict {
        outcome,
        committed,
        mismatch,
    })
}

pub(super) fn engine(input: &Input<'_>) -> Result<Outcome, Fail> {
    match input.kind {
        "new_deals" => new_deals::run(input),
        "update_deals" => update_deals::run(input),
        kind => Err(Fail::Crash(format!("Неизвестный вид загрузки: {kind}"))),
    }
}
