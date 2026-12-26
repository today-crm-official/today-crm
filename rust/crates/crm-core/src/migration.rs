//! Переезд из другой CRM, сторона базы без сети. Выгрузка
//! лежит папкой JSON-файлов (её пишет клиент источника или разбор CSV), план только
//! читает базу, перенос пишет воронку одной транзакцией вместе с отметкой «готово».
//! Списки выгрузки читаются по одной записи: память не зависит от размера воронки.
use rusqlite::{Connection, OptionalExtension, types::Value as Sql};
use serde_json::Value;
use std::{io, path::Path};

pub mod csv;
mod deals;
pub mod desk;
mod export;
pub mod jobs;
mod keys;
mod notes;
mod people;
mod phones;
mod plan;
mod run;
mod verify;
pub mod view;

pub use plan::{PlanJob, PlanPipeline, compute as compute_plan};
pub use run::{LoadJob, Loaded, Target, ids, load};

#[derive(Debug)]
pub enum Fail {
    Db(rusqlite::Error),
    // Текст для человека: он попадает в отчёт переезда.
    Text(String),
}
impl From<rusqlite::Error> for Fail {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(e)
    }
}
impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Self {
        Self::Text(e.to_string())
    }
}
impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Db(e) => e.fmt(f),
            Self::Text(s) => f.write_str(s),
        }
    }
}
type R<T> = Result<T, Fail>;

fn stop<T>(text: impl Into<String>) -> R<T> {
    Err(Fail::Text(text.into()))
}

// Общее для всех шагов переноса.
struct Ctx<'a> {
    db: &'a Connection,
    job: i64,
    // Владелец, запустивший переезд: ему достаётся то, у чего нет своего сотрудника.
    owner: Option<i64>,
    export: export::Export<'a>,
    settings: &'a Value,
    uploads: Option<&'a Path>,
}

// ── значения выгрузки ──
// Поля приходят из чужой системы: номером, строкой или вовсе без значения.

use crate::import::js_order;

fn js(v: &Value) -> String {
    crate::records::values::js(v)
}
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}
// String(a || b || …): первое непустое значение.
fn first(values: &[&Value]) -> String {
    values
        .iter()
        .find(|v| truthy(v))
        .map(|v| js(v))
        .unwrap_or_default()
}
fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn trim(s: &str) -> &str {
    s.trim_matches(crate::space)
}
fn cut(s: &str, n: usize) -> String {
    crate::import::sheet::cut(s, n)
}
fn or(s: String, fallback: impl FnOnce() -> String) -> String {
    if s.is_empty() { fallback() } else { s }
}
// Номер примечания идёт в имя файла вложения, поэтому только цифры.
fn numeric(v: &Value) -> bool {
    crate::query::digits(&js(v))
}
const SQL_TIME: &str = "%Y-%m-%d %H:%M:%S";

fn number(v: &Value) -> f64 {
    let n = crate::records::values::number(v);
    if n.is_nan() { 0.0 } else { n }
}

// Unix-секунды источника → «ГГГГ-ММ-ДД ЧЧ:ММ:СС» UTC. Нет времени — None.
fn time(v: &Value) -> R<Option<String>> {
    if !truthy(v) {
        return Ok(None);
    }
    Ok(Some(moment(v, 0.0)?.format(SQL_TIME).to_string()))
}
fn moment(v: &Value, shift: f64) -> R<chrono::DateTime<chrono::Utc>> {
    let ms = (crate::records::values::number(v) + shift) * 1000.0;
    ms.is_finite()
        .then(|| chrono::DateTime::from_timestamp_millis(ms as i64))
        .flatten()
        .ok_or_else(|| Fail::Text("Неверное время в выгрузке".into()))
}
fn now(format: &str) -> String {
    chrono::DateTime::from_timestamp_millis(crate::maintenance::now_ms())
        .expect("время сервера")
        .format(format)
        .to_string()
}

fn bind(v: &Value) -> Sql {
    match v {
        Value::Null => Sql::Null,
        Value::Number(n) => n
            .as_i64()
            .map_or_else(|| Sql::Real(n.as_f64().unwrap_or_default()), Sql::Integer),
        v => Sql::Text(js(v)),
    }
}

// Запись по номеру целиком. Корзина здесь — «записи нет».
fn live_row(db: &Connection, table: &str, id: i64) -> R<Option<Value>> {
    Ok(db
        .prepare_cached(&format!(
            "SELECT * FROM {table} WHERE id=? AND deleted_at IS NULL"
        ))?
        .query_row([id], crate::object)
        .optional()?)
}

// ── карта «запись источника → запись CRM» ──
fn map_get(db: &Connection, kind: &str, src: &str) -> R<Option<i64>> {
    Ok(db
        .prepare_cached("SELECT crm_id FROM migration_map WHERE kind=? AND src_id=?")?
        .query_row([kind, src], |r| r.get(0))
        .optional()?)
}

fn alive(db: &Connection, kind: &str, id: i64) -> R<bool> {
    let (table, live) = match kind {
        "user" => ("users", ""),
        "stage" => ("stages", ""),
        "field" => ("custom_fields", ""),
        "note" => ("notes", ""),
        "company" => ("companies", " AND deleted_at IS NULL"),
        "contact" => ("contacts", " AND deleted_at IS NULL"),
        "deal" => ("deals", " AND deleted_at IS NULL"),
        "task" => ("tasks", " AND deleted_at IS NULL"),
        _ => return stop(format!("Неизвестный вид записи: {kind}")),
    };
    Ok(db
        .prepare_cached(&format!("SELECT 1 FROM {table} WHERE id=?{live}"))?
        .exists([id])?)
}

// Прежняя связь живёт, пока жива запись CRM: новая её не затирает, ответ false.
fn map_set(
    db: &Connection,
    job: i64,
    kind: &str,
    src: &str,
    id: i64,
    merged: Option<&str>,
) -> R<bool> {
    if let Some(old) = map_get(db, kind, src)?
        && old != id
        && alive(db, kind, old)?
    {
        return Ok(false);
    }
    db.prepare_cached(
        "INSERT INTO migration_map (kind,src_id,crm_id,job_id,merged,reason) VALUES (?,?,?,?,?,?)
         ON CONFLICT(kind,src_id) DO UPDATE SET crm_id=excluded.crm_id, job_id=excluded.job_id,
           merged=excluded.merged, reason=excluded.reason",
    )?
    .execute((kind, src, id, job, merged.is_some(), merged))?;
    Ok(true)
}

/// Номер примечания из произвольного ключа: только цифры, повторная выгрузка даёт тот же.
pub fn note_id(parts: &Value) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(crate::json_bytes(parts));
    let n = u128::from_be_bytes(hash[..16].try_into().expect("16 байт из 32"));
    format!("0{n}")
}
