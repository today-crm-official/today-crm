//! Задание переезда для экрана. Опрос идёт раз
//! в три секунды, поэтому список склеек отдаётся числом, а обзор источника — только до переноса.
use super::{cut, jobs::Job, list};
use serde_json::{Value, json};

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn head(job: &Job) -> Value {
    let mut out = json!({"id": job.id, "status": job.status});
    if job.bitrix() {
        out["source"] = "bitrix24".into();
    } else if job.csv() {
        out["source"] = "amo_csv".into();
    }
    out["accountUrl"] = job.url.as_str().into();
    out["accountName"] = job.name.as_str().into();
    out["error"] = cut(&job.error, 300).into();
    out
}

pub fn report(job: &Job) -> Value {
    let mut out = head(job);
    out["finishedAt"] = job.times["finishedAt"].clone();
    out["report"] = job.report.clone();
    out
}

pub fn slim(job: &Job) -> Value {
    let (settings, progress, report) = (&job.settings, &job.progress, &job.report);
    let mut out = head(job);
    let mut pipes = vec![];
    let mut brief = vec![];
    for p in list(&settings["pipelines"]) {
        brief.push(pick(p, &["id", "name", "archive", "targetName"]));
        let mut item = json!({"id": p["id"], "name": text(&p["name"]), "archive": p["archive"] == true, "targetName": p["targetName"]});
        if let (Value::Object(item), Value::Object(fields)) =
            (&mut item, entry(job.entry(&super::js(&p["id"]))))
        {
            item.extend(fields);
        }
        pipes.push(item);
    }
    out["phase"] = progress["phase"].clone();
    out["overview"] = if job.is(super::jobs::EDITABLE) {
        progress["overview"].clone()
    } else {
        Value::Null
    };
    let files = files(settings);
    out["settings"] = json!({"pipelines": brief, "loose": settings["loose"] == true, "files": files, "users": defaulted(&settings["users"], json!({}))});
    out["pipelines"] = pipes.into();
    out["loose"] = if settings["loose"] == true {
        entry(&progress["loose"])
    } else {
        Value::Null
    };
    let p = &progress["plan"];
    out["plan"] = if p.is_object() {
        json!({
            "counts": defaulted(&p["counts"], json!({})),
            "mergeCount": list(&p["merges"]).len(),
            "nameConflicts": defaulted(&p["nameConflicts"], json!([])),
            "unmappedUsers": defaulted(&p["unmappedUsers"], json!([])),
            "diskNeeded": defaulted(&p["diskNeeded"], json!(0)),
            "diskFree": defaulted(&p["diskFree"], json!(0)),
        })
    } else {
        Value::Null
    };
    out["totals"] = report["totals"].clone();
    out["hasReport"] = report.as_object().is_some_and(|r| !r.is_empty()).into();
    for (key, at) in &job.times {
        out[key] = at.clone();
    }
    out
}
/// Какие файлы брать: open, all или none.
pub fn files(settings: &Value) -> &'static str {
    match text(&settings["files"]) {
        "all" => "all",
        "none" => "none",
        _ => "open",
    }
}
pub(crate) fn bitrix(url: &str) -> bool {
    url.strip_prefix("https://")
        .and_then(|s| s.split_once('.'))
        .is_some_and(|(host, tail)| !host.is_empty() && tail.starts_with("bitrix24."))
}
fn pick(row: &Value, keys: &[&str]) -> Value {
    let mut out = json!({});
    for &k in keys {
        if let Some(v) = row.get(k) {
            out[k] = v.clone();
        }
    }
    out
}
fn defaulted(v: &Value, fallback: Value) -> Value {
    if v.is_null() { fallback } else { v.clone() }
}
fn entry(row: &Value) -> Value {
    if !row.is_object() {
        return json!({"state":"wait"});
    }
    let mut out = pick(
        row,
        &[
            "state",
            "step",
            "done",
            "total",
            "files",
            "crmName",
            "pipelineId",
            "dealsReused",
            "filesFailedCount",
        ],
    );
    if row["counts"].is_object() {
        out["counts"] = row["counts"].clone();
    }
    if row["summary"].is_object() {
        out["exported"] = pick(
            &row["summary"],
            &[
                "leads",
                "contacts",
                "companies",
                "tasks",
                "events",
                "files",
                "files_failed",
                "files_retry",
            ],
        );
    }
    if !text(&row["error"]).is_empty() {
        out["error"] = cut(text(&row["error"]), 300).into();
    }
    if row["verify"].is_object() {
        out["verifyOk"] = json!(
            row["verify"]["rows"]
                .as_array()
                .into_iter()
                .flatten()
                .all(|r| r["ok"] == true)
        );
    }
    out
}
