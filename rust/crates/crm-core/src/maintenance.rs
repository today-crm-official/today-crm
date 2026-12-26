//! Обслуживание CRM: корзина, файлы без записи
//! в базе, превью переписки, остатки скинов и сброс журнала записи.
//! Ответ, изменения базы и файлы совпадают с Node. Время прогона, свободное
//! место на диске и длительность зависят от момента запуска.
use crate::{
    auth::JsonResponse,
    db::{self, Actor, Steps},
    records::values::js,
    response::{ok, stringify},
};
use chrono::{DateTime, SecondsFormat};
use indexmap::IndexMap;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, Result, types::Value as Param};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    env, fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{LazyLock, atomic::Ordering},
};

pub mod compress;

pub(crate) const WARN_DAYS: i64 = 10;
const TRASH_DAYS: i64 = 100;
const QUARANTINE_DAYS: f64 = 30.;
const DAY: f64 = 86_400_000.;
// Предел Date в JavaScript: за ним toISOString бросает RangeError.
const DATE_LIMIT: f64 = 8.64e15;

// Виды корзины в порядке Node. Объединённые дубли корзиной не считаются.
struct Kind {
    key: &'static str,
    table: &'static str,
    label: &'static str,
    title: &'static str,
    merged: bool,
}
const KINDS: [Kind; 4] = [
    Kind {
        key: "deal",
        table: "deals",
        label: "Сделка",
        title: "name",
        merged: false,
    },
    Kind {
        key: "contact",
        table: "contacts",
        label: "Контакт",
        title: "name",
        merged: true,
    },
    Kind {
        key: "company",
        table: "companies",
        label: "Компания",
        title: "name",
        merged: true,
    },
    Kind {
        key: "task",
        table: "tasks",
        label: "Задача",
        title: "title",
        merged: false,
    },
];
impl Kind {
    fn trash(&self) -> &'static str {
        if self.merged {
            "deleted_at IS NOT NULL AND merged_into IS NULL"
        } else {
            "deleted_at IS NOT NULL"
        }
    }
}

const SAFE: f64 = 9_007_199_254_740_991.;

pub(crate) fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn iso(ms: i64) -> Result<String> {
    Ok(DateTime::from_timestamp_millis(ms)
        .ok_or(rusqlite::Error::InvalidQuery)?
        .to_rfc3339_opts(SecondsFormat::Millis, true))
}

// Папка загрузок: UPLOAD_DIR или data/uploads от каталога запуска, как путь к базе в db.rs.
fn upload_path() -> std::io::Result<PathBuf> {
    let dir = env::var_os("UPLOAD_DIR")
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "data/uploads".into());
    std::path::absolute(PathBuf::from(dir))
}

pub fn upload_dir() -> Option<PathBuf> {
    upload_path().ok().filter(|p| p.is_dir())
}

/// При запуске: на новой установке папки ещё нет.
pub fn create_upload_dir() -> std::io::Result<()> {
    std::fs::create_dir_all(upload_path()?)
}

// Когда начало действовать правило 100 дней. Дату ставит подготовка базы при запуске (schema.rs).
pub(crate) fn since(db: &Connection) -> Result<Param> {
    db.query_row(
        "SELECT value FROM app_settings WHERE key='trash_policy_since'",
        [],
        |r| r.get(0),
    )
}

/// Запись, которая к включению правила лежала в корзине дольше 100 дней, удаляется через 10 дней после этой даты:
/// уведомление успевает показаться.
pub(crate) fn start_policy(db: &Connection) -> Result<()> {
    db.execute(
        "INSERT OR IGNORE INTO app_settings(key,value) VALUES('trash_policy_since',?)",
        [iso(now_ms())?],
    )?;
    Ok(())
}

// Записи корзины, которые удалятся в ближайшие days дней (0 — срок вышел).
// Все четыре таблицы ссылаются на users, поэтому перебираем владельцев
// по индексу (owner_id, deleted_at), как в уведомлениях.
pub(crate) fn expiring(db: &Connection, since: &Param, days: i64) -> Result<Vec<Value>> {
    let now = now_ms();
    let mut out = vec![];
    for kind in &KINDS {
        let (table, title) = (kind.table, kind.title);
        let merged = if kind.merged {
            "AND t.merged_into IS NULL"
        } else {
            ""
        };
        let mut stmt = db.prepare_cached(&format!(
            "SELECT * FROM (SELECT t.id,t.{title} name,t.deleted_at,
               max(julianday(t.deleted_at)+{TRASH_DAYS},julianday(?1)+{WARN_DAYS}) purge_jd
               FROM (SELECT id FROM users UNION ALL SELECT NULL) owners
               CROSS JOIN {table} t INDEXED BY idx_{table}_owner_live
               ON t.owner_id IS owners.id AND t.deleted_at IS NOT NULL {merged})
             WHERE purge_jd<=julianday('now')+?2 ORDER BY deleted_at,id"
        ))?;
        let rows = stmt
            .query_map((since, days), crate::response::object)?
            .collect::<Result<Vec<_>>>()?;
        for row in rows {
            let ms = (row["purge_jd"].as_f64().unwrap_or(f64::NAN) - 2440587.5) * DAY;
            if ms.is_nan() || ms.abs() > DATE_LIMIT {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let ms = ms.trunc() as i64;
            out.push(json!({
                "kind": kind.key,
                "kind_label": kind.label,
                "id": row["id"],
                "name": row["name"],
                "deleted_at": row["deleted_at"],
                "purge_at": iso(ms)?,
                "days_left": ((ms - now) as f64 / DAY).ceil().max(0.) as i64,
            }));
        }
    }
    // Строки одного вида уже по дате удаления; сортировка в Node устойчивая.
    out.sort_by(|a, b| a["purge_at"].as_str().cmp(&b["purge_at"].as_str()));
    Ok(out)
}

pub(crate) fn expiring_response(db: &Connection) -> Result<JsonResponse> {
    Ok(ok(expiring(db, &since(db)?, WARN_DAYS)?))
}

// Пункт списка на удаление: вид и номер в том виде, как их привяжет
// better-sqlite3. Всё, что не похоже на запись корзины, пропускается: Node
// приводил такие значения по правилам JavaScript (массив, true, «0x10»).
fn item(v: &Value) -> Option<(&'static Kind, i64, Param)> {
    let kind = KINDS.iter().find(|k| v["kind"] == k.key)?;
    match &v["id"] {
        Value::Number(n) => {
            let f = n.as_f64()?;
            (f.fract() == 0. && f.abs() <= SAFE).then(|| {
                let id = f as i64;
                (kind, id, n.as_i64().map_or(Param::Real(f), Param::Integer))
            })
        }
        Value::String(s) if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) => {
            let id = s.parse::<i64>().ok()?;
            (id as f64 <= SAFE).then(|| (kind, id, Param::Text(s.clone())))
        }
        _ => None,
    }
}

fn items(body: &Value) -> &[Value] {
    let list = body["items"].as_array().map_or(&[][..], Vec::as_slice);
    &list[..list.len().min(5000)]
}

// Удалить записи корзины навсегда. Запись не из корзины не трогается.
// Возвращает число удалённых по видам и файлы для удаления после COMMIT.
fn purge(db: &Connection, list: &[Value]) -> Result<(Value, Vec<String>)> {
    let mut counts = [0i64; 4];
    let mut files = vec![];
    for v in list {
        let Some((kind, root, bound)) = item(v) else {
            continue;
        };
        let found = db
            .prepare_cached(&format!(
                "SELECT 1 FROM {} WHERE id=? AND {}",
                kind.table,
                kind.trash()
            ))?
            .exists([bound])?;
        if !found {
            continue;
        }
        // Контакт или компания уходит вместе с дублями, объединёнными в неё.
        let ids = if kind.merged {
            db.prepare_cached(&format!(
                "WITH RECURSIVE m(id) AS (SELECT ? UNION SELECT x.id FROM {} x JOIN m ON x.merged_into=m.id
                 WHERE x.deleted_at IS NOT NULL) SELECT id FROM m",
                kind.table
            ))?
            .query_map([root], |r| r.get::<_, i64>(0))?
            .collect::<Result<Vec<_>>>()?
        } else {
            vec![root]
        };
        for id in ids.into_iter().rev() {
            purge_one(db, kind, id, &mut files)?;
        }
        counts[KINDS.iter().position(|k| k.key == kind.key).unwrap_or(0)] += 1;
    }
    let counts = json!({"deal":counts[0],"contact":counts[1],"company":counts[2],"task":counts[3]});
    Ok((counts, files))
}

// Задачи, примечания, переписка, лента и история сделки уходят по внешним ключам.
fn purge_one(db: &Connection, kind: &Kind, id: i64, files: &mut Vec<String>) -> Result<()> {
    if kind.key != "task" {
        db.prepare_cached("DELETE FROM custom_field_values WHERE entity_id=? AND field_id IN (SELECT id FROM custom_fields WHERE entity_type=?)")?
            .execute((id, kind.key))?;
        let names = db
            .prepare_cached(
                "SELECT stored_name FROM attachments WHERE entity_type=? AND entity_id=?",
            )?
            .query_map((kind.key, id), |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>>>()?;
        for name in names {
            files.push(preview(&name));
            files.push(name);
        }
        db.prepare_cached("DELETE FROM attachments WHERE entity_type=? AND entity_id=?")?
            .execute((kind.key, id))?;
    }
    if kind.merged {
        for table in ["entity_notes", "entity_activity"] {
            db.prepare_cached(&format!(
                "DELETE FROM {table} WHERE entity_type=? AND entity_id=?"
            ))?
            .execute((kind.key, id))?;
        }
    }
    db.prepare_cached(&format!("DELETE FROM {} WHERE id=?", kind.table))?
        .execute([id])?;
    Ok(())
}

fn preview(stored: &str) -> String {
    format!("{stored}.preview.jpg")
}

// Если удаление сорвалось, файл станет сиротой и его уберёт ночная задача.
fn unlink(dir: &Path, files: &[String]) {
    for name in files {
        let _ = fs::remove_file(dir.join(name));
    }
}

/// Удаление из корзины и обслуживание. Право проверяет admit в первой транзакции.
pub(crate) enum Upkeep {
    Purge,
    Run,
    // Расписание сжатия PNG и запуск сразу.
    Compress,
    CompressRun,
}

pub(crate) type Admit<'a> =
    dyn FnOnce(&Connection, &Actor) -> Result<std::result::Result<i64, JsonResponse>> + 'a;

impl Upkeep {
    pub(crate) fn run(
        &self,
        steps: &mut Steps<'_>,
        body: &Value,
        admit: Box<Admit<'_>>,
    ) -> db::Result<JsonResponse> {
        let dir = upload_dir().ok_or(db::Error::Missing)?;
        match self {
            Self::Purge => {
                let first = steps.transaction(|db, actor| {
                    let user = match admit(db, actor)? {
                        Ok(user) => user,
                        Err(r) => return Ok(Err(r)),
                    };
                    actor.set(user);
                    if body["confirm"] != true {
                        return Ok(Err(crate::response::error(
                            400,
                            "Подтвердите удаление навсегда",
                        )));
                    }
                    Ok(Ok(purge(db, items(body))?))
                })?;
                let (counts, files) = match first {
                    Ok(done) => done,
                    Err(r) => return Ok(r),
                };
                unlink(&dir, &files);
                Ok(ok(json!({ "purged": counts })))
            }
            Self::Run => run(steps, &dir, Some(admit)),
            Self::Compress => {
                let saved = steps.transaction(|db, actor| {
                    if let Err(r) = admit(db, actor)? {
                        return Ok(r);
                    }
                    Ok(match compress::save(db, body)? {
                        Ok(r) => {
                            compress::REPLAN.notify_one();
                            r
                        }
                        Err(message) => crate::response::error(400, message),
                    })
                })?;
                Ok(saved)
            }
            // Прогон идёт в фоне у today-crm-server, итог — в GET /api/maintenance.
            Self::CompressRun => {
                if let Err(r) = steps.transaction(|db, actor| admit(db, actor))? {
                    return Ok(r);
                }
                if compress::RUNNING
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    return Ok(crate::response::error(409, "Сжатие уже идёт"));
                }
                compress::RUN.notify_one();
                Ok(JsonResponse::new(202, r#"{"started":true}"#.into()))
            }
        }
    }
}

/// Ночной прогон и кнопка «Обслужить сейчас». Без admit автора нет.
pub fn nightly(steps: &mut Steps<'_>) -> db::Result<String> {
    let dir = upload_dir().ok_or(db::Error::Missing)?;
    let summary = run(steps, &dir, None)?;
    Ok(summary.body)
}

fn run(
    steps: &mut Steps<'_>,
    dir: &Path,
    admit: Option<Box<Admit<'_>>>,
) -> db::Result<JsonResponse> {
    let started = now_ms();
    let first = steps.transaction(|db, actor| {
        let user = match admit {
            Some(admit) => match admit(db, actor)? {
                Ok(user) => user,
                Err(r) => return Ok(Err(r)),
            },
            None => 0,
        };
        actor.set(user);
        let list = expiring(db, &since(db)?, 0)?;
        Ok(Ok((user, purge(db, &list)?)))
    })?;
    let (user, (purged, files)) = match first {
        Ok(done) => done,
        Err(r) => return Ok(r),
    };
    unlink(dir, &files);
    let now = now_ms() as f64;
    let (quarantined, removed) = steps.outside(|db| sweep_orphans(db, dir, now))??;
    let skins = steps.outside(|db| sweep_skins(db, dir, now))??;
    // Время в CRM храним 400 дней: хватает на годовые сравнения.
    let cutoff = iso(now_ms() - 400 * 86_400_000)?;
    let cutoff = cutoff[..16].replacen('T', " ", 1);
    let presence = steps.transaction(|db, actor| {
        actor.set(user);
        db.execute("DELETE FROM user_presence WHERE minute<?", [&cutoff])
    })?;
    steps.outside(|db| {
        db.execute_batch("PRAGMA optimize")?;
        db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
    })?;
    let mut summary = Map::new();
    summary.insert("at".into(), iso(started)?.into());
    summary.insert("ms".into(), (now_ms() - started).into());
    summary.insert("purged".into(), purged);
    summary.insert(
        "files".into(),
        json!({"quarantined":quarantined,"removed":removed,"skins":skins}),
    );
    summary.insert("presence".into(), presence.into());
    summary.extend(steps.outside(|db| sizes(db, dir))??);
    let text = stringify(&summary);
    steps.transaction(|db, actor| {
        actor.set(user);
        db.execute(
            "INSERT OR REPLACE INTO app_settings(key,value) VALUES('maintenance_last',?)",
            [&text],
        )
    })?;
    Ok(JsonResponse::new(200, text))
}

fn mtime(meta: &fs::Metadata) -> f64 {
    // Как mtimeMs в Node: секунды и наносекунды одной формулой.
    meta.mtime() as f64 * 1000. + meta.mtime_nsec() as f64 / 1e6
}

fn names(dir: &Path) -> io::Result<Vec<(String, PathBuf)>> {
    let mut out = fs::read_dir(dir)?
        .map(|e| {
            let e = e?;
            Ok((e.file_name().to_string_lossy().into_owned(), e.path()))
        })
        .collect::<io::Result<Vec<_>>>()?;
    // libuv отдаёт readdirSync в порядке strcmp.
    out.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    Ok(out)
}

fn touch(path: &Path, ms: f64) -> io::Result<()> {
    use rustix::fs::{AtFlags, CWD, Timespec, Timestamps, utimensat};
    let ms = ms as i64;
    let at = Timespec {
        tv_sec: ms.div_euclid(1000),
        tv_nsec: (ms.rem_euclid(1000) * 1_000_000) as _,
    };
    let times = Timestamps {
        last_access: at,
        last_modification: at,
    };
    utimensat(CWD, path, &times, AtFlags::empty())?;
    Ok(())
}

// Файлы без записи в базе: старше суток — в карантин; в карантине дольше 30 дней — удалить.
fn sweep_orphans(db: &Connection, dir: &Path, now: f64) -> Result<io::Result<(i64, i64)>> {
    let quarantine = dir.join(".quarantine");
    let mut known = HashSet::new();
    for name in db
        .prepare("SELECT stored_name FROM attachments")?
        .query_map([], |r| r.get::<_, String>(0))?
    {
        let name = name?;
        known.insert(preview(&name));
        known.insert(name);
    }
    if !dir.exists() {
        return Ok(Ok((0, 0)));
    }
    let swept = (|| {
        let (mut quarantined, mut removed) = (0, 0);
        for (name, path) in names(dir)? {
            if name.starts_with('.') || known.contains(&name) {
                continue;
            }
            let meta = fs::metadata(&path)?;
            if !meta.is_file() || now - mtime(&meta) < DAY {
                continue;
            }
            fs::create_dir_all(&quarantine)?;
            let target = quarantine.join(&name);
            fs::rename(&path, &target)?;
            touch(&target, now)?;
            quarantined += 1;
        }
        if quarantine.exists() {
            for (name, path) in names(&quarantine)? {
                if known.contains(&name) {
                    // Запись нашлась (восстановили из копии) — вернуть.
                    fs::rename(&path, dir.join(&name))?;
                    continue;
                }
                if now - mtime(&fs::metadata(&path)?) > QUARANTINE_DAYS * DAY {
                    fs::remove_file(&path)?;
                    removed += 1;
                }
            }
        }
        Ok((quarantined, removed))
    })();
    let (quarantined, removed) = match swept {
        Ok(counts) => counts,
        Err(e) => return Ok(Err(e)),
    };
    Ok(previews(db, dir, now)?.map(|n| (quarantined, removed + n)))
}

// Имя файла, номер файла записи и отпечаток адреса.
type Preview = (String, f64, String);

// Превью фото переписки: записи нет или адрес
// файла сменился — превью стирается. Чужие имена старше суток — тоже.
fn previews(db: &Connection, dir: &Path, now: f64) -> Result<io::Result<i64>> {
    static FILE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([0-9]+)-([0-9]+)-([0-9a-f]{12})\.jpg$").unwrap());
    let dir = dir.join("comms-previews");
    if !dir.exists() {
        return Ok(Ok(0));
    }
    let mut removed = 0;
    let mut drop = |name: &str| {
        if fs::remove_file(dir.join(name)).is_ok() {
            removed += 1;
        }
    };
    let entries = match names(&dir) {
        Ok(entries) => entries,
        Err(e) => return Ok(Err(e)),
    };
    // Номер записи — Number() от цифр имени: ключ по значению числа.
    let mut by_id: IndexMap<u64, (f64, Vec<Preview>)> = IndexMap::new();
    for (name, path) in entries {
        let Some(m) = FILE.captures(&name) else {
            match fs::metadata(&path) {
                Ok(meta) if now - mtime(&meta) > DAY => drop(&name),
                Ok(_) => {}
                Err(e) => return Ok(Err(e)),
            }
            continue;
        };
        let id = m[1].parse::<f64>().unwrap_or(f64::NAN);
        let n = m[2].parse::<f64>().unwrap_or(f64::NAN);
        let print = m[3].to_owned();
        by_id
            .entry(id.to_bits())
            .or_insert_with(|| (id, vec![]))
            .1
            .push((name.clone(), n, print));
    }
    let ids = by_id.values().map(|(id, _)| *id).collect::<Vec<_>>();
    for batch in ids.chunks(500) {
        let list = stringify(batch);
        let mut stmt = db.prepare_cached(
            "SELECT c.id,c.external_files_json FROM json_each(?) j JOIN deal_communications c ON c.id=j.value",
        )?;
        let rows = stmt
            .query_map([list], |r| {
                let files = match r.get_ref(1)? {
                    rusqlite::types::ValueRef::Text(t) => serde_json::from_slice::<Value>(t)
                        .ok()
                        .filter(Value::is_array)
                        .unwrap_or_else(|| json!([])),
                    _ => json!([]),
                };
                Ok((r.get::<_, i64>(0)? as f64, files))
            })?
            .collect::<Result<Vec<_>>>()?;
        for id in batch {
            let files = rows.iter().rev().find(|(row, _)| row == id).map(|r| &r.1);
            for (name, n, print) in &by_id[&id.to_bits()].1 {
                let url = files
                    .filter(|_| n.fract() == 0. && *n >= 0.)
                    .and_then(|f| f.get(*n as usize))
                    .filter(|v| v.is_object())
                    .map_or(&Value::Null, |v| &v["url"]);
                let truthy = match url {
                    Value::Null => false,
                    Value::Bool(b) => *b,
                    Value::Number(x) => x.as_f64().is_some_and(|x| x != 0.),
                    Value::String(s) => !s.is_empty(),
                    _ => true,
                };
                let same = truthy && {
                    let hash = hex(&Sha256::digest(js(url).as_bytes()));
                    hash[..12] == **print
                };
                if !same {
                    drop(name);
                }
            }
        }
    }
    Ok(Ok(removed))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// Картинки своих скинов: файл, которого нет в скине сотрудника, и папка без
// скина старше суток — остаток сбоя посреди загрузки.
fn sweep_skins(db: &Connection, dir: &Path, now: f64) -> Result<io::Result<i64>> {
    let root = dir.join("skins");
    let mut removed = 0;
    if !root.exists() {
        return Ok(Ok(0));
    }
    let folders = match names(&root) {
        Ok(list) => list,
        Err(e) => return Ok(Err(e)),
    };
    for (folder, path) in folders {
        if folder.is_empty() || !folder.bytes().all(|c| c.is_ascii_digit()) {
            continue;
        }
        match fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => continue,
            Err(e) => return Ok(Err(e)),
        }
        // better-sqlite3 привязывает число Number(folder) как REAL.
        let row: Option<String> = db
            .prepare_cached("SELECT files_json FROM user_skins WHERE user_id=?")?
            .query_row([folder.parse::<f64>().unwrap_or(f64::NAN)], |r| r.get(0))
            .optional()?;
        let row = row.filter(|s| !s.is_empty());
        let known = row.as_deref().map(values).unwrap_or_default();
        let result = (|| {
            for (name, file) in names(&path)? {
                if known.contains(&name) || now - mtime(&fs::metadata(&file)?) < DAY {
                    continue;
                }
                fs::remove_file(&file)?;
                removed += 1;
            }
            if row.is_none() && fs::read_dir(&path)?.next().is_none() {
                fs::remove_dir(&path)?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            return Ok(Err(e));
        }
    }
    Ok(Ok(removed))
}

// Object.values(parseJson(raw, {})): строки среди значений объекта или
// массива, у строки — её отдельные знаки UTF-16.
fn values(raw: &str) -> HashSet<String> {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => map
            .values()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        Ok(Value::Array(list)) => list
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        Ok(Value::String(s)) => s
            .chars()
            .filter(|c| c.len_utf16() == 1)
            .map(String::from)
            .collect(),
        _ => HashSet::new(),
    }
}

fn folder_bytes(dir: &Path) -> io::Result<u64> {
    if !dir.exists() {
        return Ok(0);
    }
    let mut total = 0;
    for (_, path) in names(dir)? {
        let meta = fs::metadata(&path)?;
        total += if meta.is_dir() {
            folder_bytes(&path)?
        } else {
            meta.len()
        };
    }
    Ok(total)
}

fn sizes(db: &Connection, dir: &Path) -> Result<io::Result<Map<String, Value>>> {
    let page: i64 = db.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let pages: i64 = db.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    let uploads = match folder_bytes(dir) {
        Ok(n) => n,
        Err(e) => return Ok(Err(e)),
    };
    let mut out = Map::new();
    out.insert("db_bytes".into(), (page * pages).into());
    out.insert("uploads_bytes".into(), uploads.into());
    out.extend(disk_space(db));
    Ok(Ok(out))
}

// Диск сервера, где лежит база; у компании в облаке свой лимит 1 ГБ.
fn disk_space(db: &Connection) -> Map<String, Value> {
    let fs = db
        .path()
        .and_then(|p| Path::new(p).parent().map(Path::to_owned))
        .and_then(|p| rustix::fs::statfs(&p).ok());
    let Some(fs) = fs else {
        return Map::from_iter([
            ("disk_total".into(), 0.into()),
            ("disk_free".into(), 0.into()),
        ]);
    };
    // В Node это числа double: произведение точное до 2^53.
    let free = fs.f_bavail as f64 * fs.f_bsize as f64;
    if let Some(free) = crate::room::left(db) {
        let limit = crate::room::LIMIT as f64;
        return Map::from_iter([
            ("company_disk".into(), true.into()),
            ("disk_total".into(), limit.into()),
            ("disk_free".into(), (free as f64).into()),
        ]);
    }
    Map::from_iter([
        (
            "disk_total".into(),
            (fs.f_blocks as f64 * fs.f_bsize as f64).into(),
        ),
        ("disk_free".into(), free.into()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn odd_items_are_skipped() {
        let pick = |v: Value| item(&v).map(|(k, id, _)| (k.key, id));
        assert_eq!(pick(json!({"kind":"deal","id":7})), Some(("deal", 7)));
        assert_eq!(pick(json!({"kind":"task","id":"12"})), Some(("task", 12)));
        for odd in [
            json!({"kind":"deal","id":7.5}),
            json!({"kind":"deal"}),
            json!({"kind":"other","id":true}),
            json!("deal"),
            json!(null),
            json!({"kind":["deal"],"id":1}),
            json!({"kind":"toString","id":1}),
            json!({"kind":"deal","id":"0x10"}),
            json!({"kind":"deal","id":true}),
            json!({"kind":"deal","id":[1]}),
        ] {
            assert!(item(&odd).is_none(), "{odd}");
        }
        assert_eq!(
            values(r#"{"a":"x.png","b":1}"#),
            HashSet::from(["x.png".to_owned()])
        );
        assert_eq!(values("\"ab\"").len(), 2);
    }
}
