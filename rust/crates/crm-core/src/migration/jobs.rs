//! Задания переезда и отчёт о них.
//!
//! Токен источника живёт только в migration_jobs.token. Его читает одна функция token(),
//! в Job его нет, поэтому в ответ, журнал и отчёт он попасть не может. Стирается при
//! конце, отмене, входе в перенос и через 24 часа без дела.
use super::view::bitrix;
use super::{SQL_TIME, js, list, now, number, trim, truthy};
use rusqlite::{Connection, OptionalExtension, Result, params_from_iter};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

pub const LIVE: &[&str] = &[
    "connected",
    "exporting",
    "planned",
    "loading",
    "paused_auth",
];
pub const FINISHED: &[&str] = &["done", "failed", "cancelled"];
/// Пока задание здесь, можно менять настройки и спрашивать число сделок.
pub const EDITABLE: &[&str] = &["connected", "planned", "failed_export"];
const STALE_MS: i64 = 24 * 3600 * 1000;
const COLUMNS: &str = "id,owner_id,account_url,account_name,status,settings_json,progress_json,report_json,error,created_at,exported_at,finished_at,seen_at,updated_at";

#[derive(Clone)]
pub struct Job {
    pub id: i64,
    pub owner: Option<i64>,
    pub url: String,
    pub name: String,
    pub status: String,
    pub settings: Value,
    pub progress: Value,
    pub report: Value,
    pub error: String,
    pub(crate) times: Map<String, Value>,
}

// Пустая или испорченная колонка — пустой объект.
fn parse(text: Option<String>) -> Value {
    text.and_then(|s| serde_json::from_str(&s).ok())
        .filter(|v: &Value| !v.is_null())
        .unwrap_or_else(|| json!({}))
}

impl Job {
    fn from_row(r: &rusqlite::Row<'_>) -> Result<Self> {
        let mut times = Map::new();
        for key in ["created", "exported", "finished", "seen", "updated"] {
            let at: Option<String> = r.get(format!("{key}_at").as_str())?;
            times.insert(format!("{key}At"), at.into());
        }
        Ok(Self {
            id: r.get("id")?,
            owner: r.get("owner_id")?,
            url: r.get("account_url")?,
            name: r.get("account_name")?,
            status: r.get("status")?,
            settings: parse(r.get("settings_json")?),
            progress: parse(r.get("progress_json")?),
            report: parse(r.get("report_json")?),
            error: r.get("error")?,
            times,
        })
    }
    pub fn is(&self, statuses: &[&str]) -> bool {
        statuses.contains(&self.status.as_str())
    }
    pub fn csv(&self) -> bool {
        self.url.starts_with(super::csv::ACCOUNT_PREFIX)
    }
    pub fn bitrix(&self) -> bool {
        bitrix(&self.url)
    }
    pub fn source(&self) -> &'static str {
        if self.bitrix() {
            "Битрикс24"
        } else {
            "ОМА"
        }
    }
    /// Ход воронки или выгрузки «без сделок».
    pub fn entry(&self, key: &str) -> &Value {
        entry(&self.progress, key)
    }
}

fn entry<'v>(progress: &'v Value, key: &str) -> &'v Value {
    if key == "loose" {
        &progress["loose"]
    } else {
        &progress["pipelines"][key]
    }
}

// ── чтение ──

fn select(db: &Connection, tail: &str) -> Result<Option<Job>> {
    db.query_row(
        &format!("SELECT {COLUMNS} FROM migration_jobs WHERE {tail} LIMIT 1"),
        [],
        Job::from_row,
    )
    .optional()
}
fn any(statuses: &[&str]) -> String {
    format!("status IN ('{}')", statuses.join("','"))
}
pub fn get(db: &Connection, id: i64) -> Result<Option<Job>> {
    select(db, &format!("id={id}"))
}
pub fn active(db: &Connection) -> Result<Option<Job>> {
    select(db, &format!("{} ORDER BY id DESC", any(LIVE)))
}
/// Остановленная выгрузка, которую ещё можно повторить: сутки после остановки.
pub fn stopped(db: &Connection) -> Result<Option<Job>> {
    select(
        db,
        "status='failed_export' AND updated_at>datetime('now','-24 hours') ORDER BY id DESC",
    )
}
/// Что мешает новому подключению: живое задание или остановленная выгрузка.
pub fn blocking(db: &Connection) -> Result<Option<Job>> {
    match active(db)? {
        Some(job) => Ok(Some(job)),
        None => stopped(db),
    }
}
pub fn finished(db: &Connection) -> Result<Option<Job>> {
    select(db, &format!("{} ORDER BY id DESC", any(FINISHED)))
}
/// Что видно на экране: живое, остановленная выгрузка, последнее законченное.
pub fn shown(db: &Connection) -> Result<Option<Job>> {
    match blocking(db)? {
        Some(job) => Ok(Some(job)),
        None => finished(db),
    }
}
/// Прерванные перезапуском.
pub fn unfinished(db: &Connection) -> Result<Vec<(i64, String)>> {
    db.prepare(
        "SELECT id,status FROM migration_jobs WHERE status IN ('exporting','loading') ORDER BY id",
    )?
    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
    .collect()
}
pub fn token(db: &Connection, id: i64) -> Result<Option<String>> {
    Ok(db
        .query_row("SELECT token FROM migration_jobs WHERE id=?", [id], |r| {
            r.get(0)
        })
        .optional()?
        .flatten())
}

// ── запись. Все функции работают внутри транзакции писателя ──

/// None — другое задание ещё живо.
pub fn create(
    db: &Connection,
    owner: i64,
    url: &str,
    name: &str,
    token: Option<&str>,
    overview: &Value,
) -> Result<Option<i64>> {
    if active(db)?.is_some() {
        return Ok(None);
    }
    db.execute(
        "INSERT INTO migration_jobs (owner_id,account_url,account_name,token,progress_json) VALUES (?,?,?,?,?)",
        (owner, url, name, token, text(&json!({"overview": overview}))),
    )?;
    Ok(Some(db.last_insert_rowid()))
}

fn text(v: &Value) -> String {
    crate::response::stringify(v)
}

fn save(db: &Connection, id: i64, column: &str, value: &str) -> Result<()> {
    db.execute(
        &format!("UPDATE migration_jobs SET {column}=?,updated_at=datetime('now') WHERE id=?"),
        (value, id),
    )?;
    Ok(())
}
pub fn set_settings(db: &Connection, id: i64, settings: &Value) -> Result<()> {
    save(db, id, "settings_json", &text(settings))
}
pub fn set_report(db: &Connection, id: i64, report: &Value) -> Result<()> {
    save(db, id, "report_json", &text(report))
}
pub fn set_error(db: &Connection, id: i64, error: &str) -> Result<()> {
    save(db, id, "error", error)
}
pub fn set_exported(db: &Connection, id: i64) -> Result<()> {
    save(db, id, "exported_at", &now(SQL_TIME))
}

/// Ход перечитывается в той же транзакции: во время переноса его пишет и дочерний процесс.
pub fn patch(db: &Connection, id: i64, edit: impl FnOnce(&mut Value)) -> Result<()> {
    let raw: Option<String> = db
        .query_row(
            "SELECT progress_json FROM migration_jobs WHERE id=?",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    let mut progress = parse(raw);
    edit(&mut progress);
    save(db, id, "progress_json", &text(&progress))
}
/// Поля воронки: null убирает поле, остальные ложатся поверх прежних.
pub fn patch_entry(db: &Connection, id: i64, key: &str, fields: Value) -> Result<()> {
    patch(db, id, |p| {
        let slot = if key == "loose" {
            &mut p["loose"]
        } else {
            &mut p["pipelines"][key]
        };
        if !slot.is_object() {
            *slot = json!({});
        }
        let (Some(slot), Value::Object(fields)) = (slot.as_object_mut(), fields) else {
            return;
        };
        for (k, v) in fields {
            if v.is_null() && k == "error" {
                slot.shift_remove(&k);
            } else {
                slot.insert(k, v);
            }
        }
    })
}

/// Переход состояния. false — задание уже не в одном из from.
pub fn set_status(db: &Connection, id: i64, from: &[&str], to: &str) -> Result<bool> {
    let end = if FINISHED.contains(&to) {
        ",token=NULL,finished_at=COALESCE(finished_at,datetime('now'))"
    } else {
        ""
    };
    let sql = format!(
        "UPDATE migration_jobs SET status=?,updated_at=datetime('now'){end} WHERE id=? AND {}",
        any(from)
    );
    Ok(db.execute(&sql, (to, id))? > 0)
}
/// Повтор остановленной выгрузки: только если нет другого живого задания.
pub fn retry(db: &Connection, id: i64) -> Result<bool> {
    Ok(active(db)?.is_none() && set_status(db, id, &["failed_export"], "exporting")?)
}
pub fn wipe_token(db: &Connection, id: i64) -> Result<()> {
    db.execute(
        "UPDATE migration_jobs SET token=NULL WHERE id=? AND token IS NOT NULL",
        [id],
    )?;
    Ok(())
}
pub fn save_token(db: &Connection, id: i64, token: &str) -> Result<bool> {
    Ok(db.execute(
        "UPDATE migration_jobs SET token=?,updated_at=datetime('now') WHERE id=? AND status='paused_auth'",
        (token, id),
    )? > 0)
}

/// Стёртый токен остаётся в старых копиях страницы в журнале WAL. Сброс переписывает их в
/// базу и обрезает файл. Занято — не ждём: копии перезапишут следующие записи.
/// Вызывать вне транзакции.
pub fn drop_wal(db: &Connection) -> Result<()> {
    let before: i64 = db.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?;
    db.busy_timeout(std::time::Duration::ZERO)?;
    let done = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    db.busy_timeout(std::time::Duration::from_millis(before as u64))?;
    match done {
        Err(e) if e.sqlite_error_code() != Some(rusqlite::ErrorCode::DatabaseBusy) => Err(e),
        _ => Ok(()),
    }
}

/// Брошенные задания: сутки без «Перенести» после плана или без нового токена. Возвращает
/// номера отменённых, их папки убирает вызывающий.
pub fn purge(db: &Connection, now_ms: i64) -> Result<Vec<i64>> {
    let rows: Vec<(i64, String, Option<i64>)> = db
        .prepare(
            "SELECT id,status,CAST(strftime('%s',CASE WHEN status IN ('paused_auth','failed_export')
               THEN COALESCE(NULLIF(updated_at,''),created_at) ELSE COALESCE(NULLIF(exported_at,''),created_at) END) AS INTEGER)*1000
             FROM migration_jobs WHERE status IN ('connected','planned','paused_auth','failed_export')",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_>>()?;
    let mut out = vec![];
    for (id, status, since) in rows {
        if since.is_some_and(|at| now_ms - at > STALE_MS)
            && set_status(db, id, &[&status], "cancelled")?
        {
            out.push(id);
        }
    }
    Ok(out)
}

/// Папка задания: <папка базы>/migrations/<номер>.
pub fn dir(data: &Path, id: i64) -> PathBuf {
    data.join("migrations").join(id.to_string())
}
/// Папка воронки в ней: p<номер> или loose.
pub fn export_dir(data: &Path, id: i64, key: &str) -> PathBuf {
    let base = dir(data, id);
    if key == "loose" {
        base.join(key)
    } else {
        base.join(format!("p{key}"))
    }
}
/// Файл выгрузки ОМА в папке задания.
pub fn csv_file(data: &Path, id: i64) -> PathBuf {
    dir(data, id).join("source.csv")
}

// ── журнал действий ──

/// Строка о владельце от его имени. Токен задания из текста вычищается на случай, если
/// источник повторил его в тексте ошибки.
pub fn journal(db: &Connection, job: &Job, text: &str) -> Result<()> {
    let owner: Option<(i64, String)> = match job.owner {
        Some(id) => db
            .query_row("SELECT id,name FROM users WHERE id=?", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?,
        None => None,
    };
    let (id, name) = owner.map_or((None, None), |(id, name)| (Some(id), Some(name)));
    let line = format!(
        "{}: переезд из {} ({}): {text}",
        name.as_deref().unwrap_or("Владелец"),
        job.source(),
        job.url
    );
    let line = scrub(&line, token(db, job.id)?.as_deref(), 2000);
    db.execute(
        "INSERT INTO access_activity (target_type,target_id,target_name,user_id,event,via) VALUES ('user',?,?,?,?,NULL)",
        (id.unwrap_or(0), name.unwrap_or_default(), id, line),
    )?;
    Ok(())
}
pub fn scrub(text: &str, token: Option<&str>, limit: usize) -> String {
    let text = match token.filter(|t| !t.is_empty()) {
        Some(token) => text.replace(token, "***"),
        None => text.to_owned(),
    };
    super::cut(&text, limit)
}

pub(super) fn count(v: &Value) -> i64 {
    number(v) as i64
}
pub fn pipelines_text(job: &Job) -> String {
    let names: Vec<_> = list(&job.settings["pipelines"])
        .iter()
        .map(|p| {
            let name = js(&p["name"]);
            if truthy(&p["targetName"]) {
                format!("{name} → «{}»", js(&p["targetName"]))
            } else if name.is_empty() {
                format!("#{}", js(&p["id"]))
            } else {
                name
            }
        })
        .collect();
    if names.is_empty() {
        "Воронок нет".into()
    } else {
        format!("Воронки: {}", names.join(", "))
    }
}
pub fn plan_text(plan: &Value) -> String {
    if !truthy(plan) {
        return "плана нет".into();
    }
    let n = |k: &str| count(&plan["counts"][k]);
    format!(
        "сделок {}, контактов {}, компаний {}, файлов {}, склеится дублей {}",
        n("deals"),
        n("contacts"),
        n("companies"),
        n("files"),
        list(&plan["merges"]).len()
    )
}
fn totals_text(totals: &Value) -> String {
    if !truthy(totals) {
        return "итога нет".into();
    }
    let n = |k: &str| count(&totals[k]);
    format!(
        "перенесено сделок {}, контактов {}, компаний {}, склеено дублей {}, воронок с ошибкой {}, не скачалось файлов {}",
        n("deals"),
        n("contacts"),
        n("companies"),
        n("merged"),
        n("failed"),
        n("filesFailed")
    )
}
/// Итог работы исполнителя: строка журнала по состоянию, в котором он оставил задание.
pub fn result_text(job: &Job) -> String {
    let pipes = pipelines_text(job);
    let totals = &job.report["totals"];
    match job.status.as_str() {
        "planned" => format!("план готов: {}. {pipes}", plan_text(&job.progress["plan"])),
        "done" => format!("перенос закончен: {}. {pipes}", totals_text(totals)),
        "cancelled" if truthy(totals) => {
            format!("переезд отменён: {}. {pipes}", totals_text(totals))
        }
        "cancelled" => format!("переезд отменён. {pipes}"),
        "paused_auth" => format!(
            "выгрузка на паузе: {}. {pipes}",
            if job.bitrix() {
                "Битрикс24 не принял вебхук"
            } else {
                "ОМА не приняла токен"
            }
        ),
        status => format!(
            "переезд остановлен ({status}): {}. {pipes}",
            super::cut(&job.error, 300)
        ),
    }
}

// ── настройки и отчёт ──

#[derive(Clone)]
pub struct Pipe {
    pub id: i64,
    pub key: String,
    pub name: String,
    pub archive: bool,
    pub target: Option<String>,
}
/// Воронки настроек по порядку: целые номера без повторов.
pub fn pipelines(settings: &Value) -> Vec<Pipe> {
    let mut out: Vec<Pipe> = vec![];
    for p in list(&settings["pipelines"]) {
        let id = number(&p["id"]);
        if !is_id(id) || out.iter().any(|x| x.id == id as i64) {
            continue;
        }
        let target = p["targetName"].as_str().map(trim).filter(|s| !s.is_empty());
        out.push(Pipe {
            id: id as i64,
            key: (id as i64).to_string(),
            name: js(&p["name"]),
            archive: p["archive"] == true,
            target: target.map(str::to_owned),
        });
    }
    out
}
pub(super) fn is_id(n: f64) -> bool {
    n.fract() == 0.0 && n > 0.0 && n <= 9_007_199_254_740_991.0
}
/// Свободное имя, которое план предложил воронке с занятым названием.
pub fn suggested(plan: &Value, key: &str) -> Option<String> {
    list(&plan["nameConflicts"])
        .iter()
        .find(|c| js(&c["id"]) == key)
        .and_then(|c| c["suggest"].as_str())
        .map(str::to_owned)
}

fn plural(n: i64, forms: [&'static str; 3]) -> &'static str {
    let (last, two) = (n % 10, n % 100);
    if last == 1 && two != 11 {
        forms[0]
    } else if (2..=4).contains(&last) && !(10..20).contains(&two) {
        forms[1]
    } else {
        forms[2]
    }
}

pub fn build_report(db: &Connection, job: &Job, cancelled: bool) -> Result<Value> {
    let progress = &job.progress;
    let waiting = || json!({"state": "wait"});
    let mut entries = vec![];
    for p in pipelines(&job.settings) {
        let mut out = json!({"id": p.id, "name": p.name, "archive": p.archive});
        let mine = job.entry(&p.key);
        let mine = if mine.is_null() {
            waiting()
        } else {
            mine.clone()
        };
        if let (Some(out), Value::Object(mine)) = (out.as_object_mut(), &mine) {
            out.extend(mine.clone());
        }
        out["targetName"] = mine["crmName"]
            .as_str()
            .map(str::to_owned)
            .or(p.target)
            .or_else(|| suggested(&progress["plan"], &p.key))
            .into();
        entries.push(out);
    }
    let loose = truthy(&job.settings["loose"]).then(|| {
        if progress["loose"].is_null() {
            waiting()
        } else {
            progress["loose"].clone()
        }
    });
    let all: Vec<&Value> = entries.iter().chain(&loose).collect();
    let done: Vec<&&Value> = all.iter().filter(|e| e["state"] == "done").collect();
    let mapped = |kind: &str| -> Result<i64> {
        db.query_row(
            "SELECT COUNT(*) FROM migration_map WHERE kind=? AND job_id=?",
            (kind, job.id),
            |r| r.get(0),
        )
    };
    let merged: i64 = db.query_row(
        "SELECT COUNT(*) FROM migration_merges WHERE job_id=?",
        [job.id],
        |r| r.get(0),
    )?;
    let reused: i64 = done.iter().map(|e| count(&e["dealsReused"])).sum();
    // Перенесено — только новые сделки, взятые по карте прежнего переноса считаются отдельно.
    let deals = done
        .iter()
        .map(|e| count(&e["counts"]["deals"]))
        .sum::<i64>()
        - reused;
    let contacts = mapped("contact")?;
    let failed = all.iter().filter(|e| e["state"] == "error").count();
    let lost: i64 = all.iter().map(|e| count(&e["filesFailedCount"])).sum();
    let ok = !cancelled
        && failed == 0
        && done.len() == all.len()
        && done
            .iter()
            .all(|e| list(&e["verify"]["rows"]).iter().all(|r| truthy(&r["ok"])));
    let mut notice = format!(
        "Перенесено {deals} {} и {contacts} {}, склеено {merged} {}",
        plural(deals, ["сделка", "сделки", "сделок"]),
        plural(contacts, ["контакт", "контакта", "контактов"]),
        plural(merged, ["дубль", "дубля", "дублей"]),
    );
    if failed > 0 {
        notice += &format!(". Не перенесено воронок: {failed}, причина в отчёте");
    }
    if lost > 0 {
        notice += &format!(". Не скачались файлы: {lost}, список с причинами в отчёте");
    }
    let unmapped = &progress["plan"]["unmappedUsers"];
    Ok(json!({
        "finishedAt": now("%Y-%m-%dT%H:%M:%S%.3fZ"),
        "cancelled": cancelled,
        "plan": progress["plan"],
        "pipelines": entries,
        "loose": loose,
        "unmappedUsers": if unmapped.is_null() { json!([]) } else { unmapped.clone() },
        "totals": {
            "deals": deals,
            "dealsReused": reused,
            "contacts": contacts,
            "companies": mapped("company")?,
            "merged": merged,
            "failed": failed,
            "filesFailed": lost,
        },
        "ok": ok,
        "notice": notice,
    }))
}

/// Все законченные отмечены просмотренными: уведомление гаснет.
pub fn seen(db: &Connection) -> Result<()> {
    db.execute(
        &format!(
            "UPDATE migration_jobs SET seen_at=datetime('now') WHERE seen_at IS NULL AND {}",
            any(FINISHED)
        ),
        params_from_iter::<[i64; 0]>([]),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "SECRET-amo-token-123";
    const HOUR: i64 = 3_600_000;

    fn base() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        crate::schema::prepare(&db).unwrap();
        db
    }
    fn job(db: &Connection, token: &str) -> i64 {
        create(db, 1, "https://a.amocrm.ru", "A", Some(token), &json!({}))
            .unwrap()
            .unwrap()
    }
    fn status(db: &Connection, id: i64) -> String {
        get(db, id).unwrap().unwrap().status
    }
    fn millis(db: &Connection, id: i64, column: &str) -> i64 {
        let sql = format!("SELECT strftime('%s',{column})*1000 FROM migration_jobs WHERE id=?");
        db.query_row(&sql, [id], |r| r.get(0)).unwrap()
    }

    #[test]
    fn one_live_job() {
        let db = base();
        let id = job(&db, TOKEN);
        let next = || create(&db, 1, "u", "B", None, &json!({})).unwrap();
        assert_eq!(next(), None);
        assert_eq!(active(&db).unwrap().unwrap().id, id);
        assert!(set_status(&db, id, &["connected"], "cancelled").unwrap());
        assert!(active(&db).unwrap().is_none());
        assert!(next().is_some());
    }

    #[test]
    fn status_moves_only_from_the_expected_one() {
        let db = base();
        let id = job(&db, TOKEN);
        set_status(&db, id, &["connected"], "loading").unwrap();
        assert!(!set_status(&db, id, &["exporting"], "planned").unwrap());
        assert_eq!(status(&db, id), "loading");
        assert_eq!(unfinished(&db).unwrap(), [(id, "loading".to_owned())]);
    }

    #[test]
    fn only_a_paused_job_takes_a_new_token() {
        let db = base();
        let id = job(&db, TOKEN);
        assert!(!save_token(&db, id, "new-token").unwrap());
        assert_eq!(token(&db, id).unwrap().as_deref(), Some(TOKEN));
        set_status(&db, id, &["connected"], "paused_auth").unwrap();
        assert!(save_token(&db, id, "new-token").unwrap());
        assert_eq!(token(&db, id).unwrap().as_deref(), Some("new-token"));
        wipe_token(&db, id).unwrap();
        assert_eq!(token(&db, id).unwrap(), None);
    }

    // Срок остановленной выгрузки идёт от последней правки, остальных — от подключения.
    #[test]
    fn a_day_without_work_ends_the_job() {
        for (path, column) in [
            (&["connected"][..], "created_at"),
            (&["connected", "paused_auth"], "updated_at"),
            (&["connected", "exporting", "failed_export"], "updated_at"),
        ] {
            let db = base();
            let id = job(&db, TOKEN);
            for pair in path.windows(2) {
                assert!(set_status(&db, id, &[pair[0]], pair[1]).unwrap());
            }
            // Правка на час позже подключения: видно, от чего идёт счёт.
            db.execute(
                "UPDATE migration_jobs SET created_at=datetime('now','-1 hour') WHERE id=?",
                [id],
            )
            .unwrap();
            let since = millis(&db, id, column);
            assert!(purge(&db, since + 23 * HOUR).unwrap().is_empty());
            assert_eq!(status(&db, id), *path.last().unwrap());
            assert_eq!(token(&db, id).unwrap().as_deref(), Some(TOKEN));
            assert_eq!(purge(&db, since + 24 * HOUR + 1000).unwrap(), [id]);
            assert_eq!(status(&db, id), "cancelled");
            assert_eq!(token(&db, id).unwrap(), None);
        }
        // Идущую работу уборка не трогает.
        for busy in ["exporting", "loading"] {
            let db = base();
            let id = job(&db, TOKEN);
            set_status(&db, id, &["connected"], busy).unwrap();
            assert!(purge(&db, i64::MAX / 2).unwrap().is_empty());
        }
    }

    // Остановленная выгрузка не живая, но токен для повтора при ней.
    #[test]
    fn stopped_export_can_be_repeated() {
        let db = base();
        let id = job(&db, TOKEN);
        set_status(&db, id, &["connected"], "exporting").unwrap();
        set_status(&db, id, &["exporting"], "failed_export").unwrap();
        assert_eq!(token(&db, id).unwrap().as_deref(), Some(TOKEN));
        assert!(active(&db).unwrap().is_none());
        assert_eq!(blocking(&db).unwrap().unwrap().id, id);
        assert_eq!(finished(&db).unwrap().map(|j| j.id), None);
        assert!(retry(&db, id).unwrap());
        assert_eq!(status(&db, id), "exporting");
        set_status(&db, id, &["exporting"], "failed_export").unwrap();
        // Другое живое задание повтору мешает.
        job(&db, "other");
        assert!(!retry(&db, id).unwrap());
    }

    #[test]
    fn folder_of_a_job() {
        let data = Path::new("/data");
        assert_eq!(dir(data, 7), Path::new("/data/migrations/7"));
        assert_eq!(export_dir(data, 7, "3"), Path::new("/data/migrations/7/p3"));
        let loose = export_dir(data, 7, "loose");
        assert_eq!(loose, Path::new("/data/migrations/7/loose"));
    }

    // Стёртый токен не должен остаться ни в свободном месте страницы, ни в старых кадрах WAL.
    #[test]
    fn wiped_token_leaves_the_disk() {
        type Wipe = fn(&Connection, i64);
        let ways: [Wipe; 3] = [
            |db, id| wipe_token(db, id).unwrap(),
            |db, id| {
                set_status(db, id, &["exporting"], "cancelled").unwrap();
            },
            |db, id| {
                set_status(db, id, &["exporting"], "failed_export").unwrap();
                assert_eq!(purge(db, i64::MAX / 2).unwrap(), [id]);
            },
        ];
        for wipe in ways {
            let place = Scratch::new();
            let db = place.open();
            // Прежние задания на той же странице: без secure_delete копия строки осталась бы в свободном месте.
            for _ in 0..2 {
                let id = job(&db, "other");
                set_status(&db, id, &["connected"], "cancelled").unwrap();
            }
            let id = job(&db, TOKEN);
            set_status(&db, id, &["connected"], "exporting").unwrap();
            // Ход выгрузки переписывает строку, пока токен в ней, потом строка сжимается.
            for i in 0..5 {
                patch(&db, id, |p| p["pad"] = "x".repeat(300 + i).into()).unwrap();
            }
            patch(&db, id, |p| p["pad"] = Value::Null).unwrap();
            assert!(place.holds(TOKEN), "до стирания токен на диске есть");
            wipe(&db, id);
            drop_wal(&db).unwrap();
            assert!(!place.holds(TOKEN));
        }
    }

    // Чужое чтение держит журнал: писатель его не ждёт, а срок ожидания соединения остаётся прежним.
    #[test]
    fn busy_journal_is_left_for_later() {
        let place = Scratch::new();
        let db = place.open();
        db.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
        let reader = Connection::open(place.file()).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let _: i64 = reader
            .query_row("SELECT COUNT(*) FROM migration_jobs", [], |r| r.get(0))
            .unwrap();
        job(&db, TOKEN);
        let start = std::time::Instant::now();
        drop_wal(&db).unwrap();
        assert!(start.elapsed().as_millis() < 1000);
        let wait: i64 = db
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert_eq!(wait, 5000);
        assert!(place.wal() > 0);
        reader.execute_batch("COMMIT").unwrap();
        drop_wal(&db).unwrap();
        assert_eq!(place.wal(), 0);
    }

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("today-crm-jobs-{}-{n}", std::process::id()));
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
        fn file(&self) -> PathBuf {
            self.0.join("crm.db")
        }
        // Схему и настройки файла ставит то же место, что при запуске сервера; соединение — как у писателя.
        fn open(&self) -> Connection {
            crate::schema::run(&self.file()).unwrap();
            let db = Connection::open(self.file()).unwrap();
            db.execute_batch("PRAGMA secure_delete=FAST").unwrap();
            crate::sql::register(&db, crate::sql::Mode::Main).unwrap();
            db
        }
        fn wal(&self) -> u64 {
            std::fs::metadata(self.0.join("crm.db-wal")).map_or(0, |m| m.len())
        }
        fn holds(&self, text: &str) -> bool {
            ["crm.db", "crm.db-wal"].iter().any(|name| {
                let bytes = std::fs::read(self.0.join(name)).unwrap_or_default();
                bytes.windows(text.len()).any(|w| w == text.as_bytes())
            })
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
