//! Перенос одной воронки: BEGIN IMMEDIATE, данные, сверка и отметка «готово» в задании
//! фиксируются вместе. При ошибке и при смерти процесса не остаётся ничего.
use super::{
    Ctx, Fail, R,
    deals::{Deals, Skipped},
    export::Export,
    js,
    notes::{Copied, Targets},
    people, stop,
};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashSet, path::PathBuf};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Target {
    pub id: i64,
    pub archive: bool,
    // Имя из настроек или подсказка плана; нет — имя из источника.
    pub name: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct LoadJob {
    pub job: i64,
    pub owner: Option<i64>,
    // Ключ в ходе задания: номер воронки или loose.
    pub key: String,
    pub export: PathBuf,
    pub uploads: Option<PathBuf>,
    pub settings: Value,
    // Нет воронки — контакты и компании без сделок.
    pub target: Option<Target>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Loaded {
    pub pipeline: Option<i64>,
    pub counts: Value,
}

/// alive спрашивают перед COMMIT: брошенный процесс не должен записать то, чего не ждут.
pub fn load(db: &Connection, job: &LoadJob, alive: impl FnOnce() -> bool) -> R<Loaded> {
    db.execute_batch("BEGIN IMMEDIATE")?;
    let mut copied = Copied::default();
    let done = transfer(db, job, &mut copied).and_then(|loaded| {
        if !alive() {
            return stop("Сервер остановлен");
        }
        db.execute_batch("COMMIT")?;
        Ok(loaded)
    });
    match done {
        Ok(loaded) => {
            copied.keep();
            Ok(loaded)
        }
        Err(e) => {
            if !db.is_autocommit() {
                db.execute_batch("ROLLBACK")?;
            }
            Err(e)
        }
    }
}

fn transfer(db: &Connection, job: &LoadJob, copied: &mut Copied) -> R<Loaded> {
    let ctx = Ctx {
        db,
        job: job.job,
        owner: job.owner,
        export: Export(&job.export),
        settings: &job.settings,
        uploads: job.uploads.as_deref(),
    };
    let mut people = people::load(&ctx)?;
    let mut skipped = Skipped::default();
    let mut deals = Deals::default();
    let mut pipeline = None;
    let mut source = Value::Null;
    let mut history = 0;
    if let Some(target) = &job.target {
        source = ctx.export.read("pipeline")?;
        if source.is_null() {
            return stop("В выгрузке нет воронки (pipeline.json)");
        }
        let to = ctx.pipeline(&source, target)?;
        deals = ctx.deals(&to, &people, &mut skipped)?;
        history = ctx.history(&to, &people, &mut deals)?;
        pipeline = Some(to);
    }
    let targets = Targets {
        deals: &deals,
        people: &people,
    };
    let notes = ctx.notes(&targets, &mut skipped, copied)?;
    let tasks = ctx.tasks(&targets, &mut skipped)?;
    let opened = match &pipeline {
        Some(p) => {
            let system = super::or(super::first(&[&source["source"]]), || "ОМА".into());
            ctx.open_pipeline(p.id, &system)?
        }
        None => vec![],
    };
    let verify = ctx.verify(pipeline.as_ref(), &skipped.count)?;

    // В отчёт идут и окончательные сбои файлов, и временные, так и не скачанные.
    let mut files = vec![];
    for (name, retry) in [("files_failed", false), ("files_retry", true)] {
        ctx.export.each(name, |mut f| {
            if retry && f.is_object() {
                f["retry"] = true.into();
            }
            files.push(f);
            Ok(())
        })?;
    }
    let id = pipeline.as_ref().map(|p| p.id);
    // Имя, под которым воронка лежит в CRM: своё, из настроек или прежнего переноса.
    let name: Option<String> = id
        .map(|id| {
            db.query_row("SELECT name FROM pipelines WHERE id=?", [id], |r| r.get(0))
                .optional()
        })
        .transpose()?
        .flatten();
    let counts = json!({
        "deals": deals.ids.len(),
        "contacts": people.contacts.len(),
        "companies": people.companies.len(),
        "notes": notes.notes,
        "calls": notes.calls,
        "files": notes.files,
        "tasks": tasks,
        "history": history,
    });
    let failed = files.len();
    let entry = json!({
        "state": "done",
        "pipelineId": id,
        "counts": counts,
        "merges": std::mem::take(&mut people.merges),
        "opened": opened,
        "skipped": skipped.list,
        "skippedCount": skipped.count,
        "dealsReused": deals.reused.len(),
        "pipelineReused": pipeline.as_ref().is_some_and(|p| p.reused),
        "crmName": name,
        "verify": verify,
        "filesFailed": files,
        "filesFailedCount": failed,
    });
    mark_done(db, job, entry)?;
    Ok(Loaded {
        pipeline: id,
        counts,
    })
}

// Отметка «готово» — той же транзакцией, что и данные: откат уносит и её.
fn mark_done(db: &Connection, job: &LoadJob, entry: Value) -> R<()> {
    let raw: Option<String> = db
        .query_row(
            "SELECT progress_json FROM migration_jobs WHERE id=?",
            [job.job],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return stop("Задание переезда не найдено");
    };
    let mut progress: Value = serde_json::from_str(&raw).map_err(|e| Fail::Text(e.to_string()))?;
    let slot = if job.key == "loose" {
        &mut progress["loose"]
    } else {
        &mut progress["pipelines"][&job.key]
    };
    if !slot.is_object() {
        *slot = json!({});
    }
    let old = slot.as_object_mut().expect("объект создан выше");
    old.remove("error");
    if let Value::Object(entry) = entry {
        old.extend(entry);
    }
    db.execute(
        "UPDATE migration_jobs SET progress_json=?, updated_at=datetime('now') WHERE id=?",
        (crate::response::stringify(progress), job.job),
    )?;
    Ok(())
}

/// Номера уже выгруженных контактов и компаний: выгрузка «без сделок» их пропускает.
pub fn ids(dirs: &[PathBuf]) -> R<(HashSet<String>, HashSet<String>)> {
    let mut out = (HashSet::new(), HashSet::new());
    for dir in dirs {
        let export = Export(dir);
        export.each("contacts", |c| {
            out.0.insert(js(&c["id"]));
            Ok(())
        })?;
        export.each("companies", |c| {
            out.1.insert(js(&c["id"]));
            Ok(())
        })?;
    }
    Ok(out)
}
