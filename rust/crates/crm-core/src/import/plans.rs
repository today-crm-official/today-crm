//! Планы загрузки таблиц. Строки лежат в базе, а не в
//! памяти сервера. Чужой, просроченный и несуществующий план — одно и то же (None).
//! Строки — персональные данные: после применения уходят сразу, неприменённый план —
//! через сутки (purge_expired).
use super::{
    Row, Rows, js_order,
    sheet::{slice, squash},
};
use crate::response::stringify;
use rusqlite::{Connection, Error, OptionalExtension, Result, params};
use serde_json::{Map, Value};

pub(crate) const PLAN_ROWS: usize = 10_000;
pub(crate) const CHUNK_ROWS: usize = 500;
const ROW_COLUMNS: usize = 40;
const ALL_COLUMNS: usize = 200;
const CELL_CHARS: usize = 2000;
const COLUMN_CHARS: usize = 200;
const PLAN_BYTES: i64 = 30 * 1024 * 1024;
const LIVE_PLANS: i64 = 3;
pub(crate) const TTL_MS: i64 = 24 * 3600 * 1000;
const SUMMARY_TTL_MS: i64 = 7 * 24 * 3600 * 1000;

// Живые планы держат слот из трёх; упавший (failed) строк не держит.
const LIVE: &str = "'collecting','computing','ready','blocked','applying'";

#[derive(Debug)]
pub struct PlanError {
    pub status: u16,
    pub text: String,
}

fn bad(text: String) -> PlanError {
    PlanError { status: 400, text }
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub id: i64,
    pub user_id: i64,
    pub kind: String,
    pub settings_json: String,
    pub columns_json: String,
    pub status: String,
    pub rows_count: i64,
    pub rows_bytes: i64,
    pub summary_json: Option<String>,
    pub result_json: Option<String>,
    pub expires_at: i64,
    pub applied_at: Option<i64>,
}

// Строки агента → объекты «колонка → значение»; columns — если строки присланы списками.
pub(crate) fn normalize_rows(rows: &Value, columns: &Value) -> Result<Vec<Row>, PlanError> {
    let Some(rows) = rows.as_array() else {
        return Err(bad("rows: нужен список строк".into()));
    };
    if rows.len() > CHUNK_ROWS {
        return Err(bad(format!(
            "За один вызов можно прислать не больше {CHUNK_ROWS} строк, прислано {}: пришлите меньше строк (разумно 100–200) следующим куском",
            rows.len()
        )));
    }
    let mut names: Option<Vec<String>> = None;
    if !columns.is_null() {
        let list = columns.as_array().filter(|a| {
            !a.is_empty()
                && a.iter()
                    .all(|c| c.as_str().is_some_and(|s| !squash(s).is_empty()))
        });
        let Some(list) = list else {
            return Err(bad("columns: нужен список названий колонок".into()));
        };
        let list: Vec<String> = list
            .iter()
            .map(|c| slice(&squash(c.as_str().unwrap()), COLUMN_CHARS))
            .collect();
        let unique: std::collections::HashSet<_> = list.iter().collect();
        if unique.len() != list.len() {
            return Err(bad("columns: названия колонок повторяются".into()));
        }
        names = Some(list);
    }
    let mut out = Vec::with_capacity(rows.len());
    for (i, raw) in rows.iter().enumerate() {
        let n = i + 1;
        let mut row = Map::new();
        match raw {
            Value::Array(values) => {
                let Some(names) = &names else {
                    return Err(bad(format!(
                        "Строка {n}: строки списком значений требуют columns"
                    )));
                };
                if values.len() > names.len() {
                    return Err(bad(format!(
                        "Строка {n}: значений больше, чем колонок в columns"
                    )));
                }
                for (j, v) in values.iter().enumerate() {
                    put(&mut row, &names[j], v)?;
                }
            }
            Value::Object(map) => {
                for (k, v) in map {
                    put(&mut row, &slice(&squash(k), COLUMN_CHARS), v)?;
                }
            }
            _ => {
                return Err(bad(format!("Строка {n}: нужен объект «колонка: значение»")));
            }
        }
        // Объект JS: числовые названия колонок идут первыми.
        let Value::Object(row) = js_order(Value::Object(row)) else {
            unreachable!()
        };
        if row.len() > ROW_COLUMNS {
            return Err(bad(format!("Строка {n}: колонок больше {ROW_COLUMNS}")));
        }
        out.push(row);
    }
    Ok(out)
}

fn put(out: &mut Row, key: &str, v: &Value) -> Result<(), PlanError> {
    if key.is_empty() {
        return Ok(());
    }
    if v.is_object() || v.is_array() {
        return Err(bad(format!(
            "Колонка «{key}»: значение должно быть строкой или числом"
        )));
    }
    let text = if v.is_null() {
        String::new()
    } else {
        slice(&crate::records::values::js(v), CELL_CHARS)
    };
    out.insert(key.to_owned(), Value::String(text));
    Ok(())
}

fn plan_row(db: &Connection, id: i64) -> Result<Option<Plan>> {
    db.prepare_cached("SELECT id,user_id,kind,settings_json,columns_json,status,rows_count,rows_bytes,summary_json,result_json,expires_at,applied_at FROM import_plans WHERE id=?")?
        .query_row([id], |r| {
            Ok(Plan {
                id: r.get(0)?,
                user_id: r.get(1)?,
                kind: r.get(2)?,
                settings_json: r.get(3)?,
                columns_json: r.get(4)?,
                status: r.get(5)?,
                rows_count: r.get(6)?,
                rows_bytes: r.get(7)?,
                summary_json: r.get(8)?,
                result_json: r.get(9)?,
                expires_at: r.get(10)?,
                applied_at: r.get(11)?,
            })
        })
        .optional()
}

pub(crate) fn create_plan(
    db: &Connection,
    user: i64,
    kind: &str,
    settings: &Value,
    now: i64,
) -> Result<std::result::Result<i64, PlanError>> {
    purge_expired(db, now)?;
    let live: i64 = db.query_row(
        &format!("SELECT COUNT(*) FROM import_plans WHERE user_id=? AND status IN ({LIVE}) AND expires_at>?"),
        params![user, now],
        |r| r.get(0),
    )?;
    if live >= LIVE_PLANS {
        return Ok(Err(PlanError {
            status: 409,
            text: format!(
                "У вас уже {LIVE_PLANS} незавершённых плана загрузки. Примените или отмените лишний (cancel), или подождите: план живёт 24 часа"
            ),
        }));
    }
    db.execute(
        "INSERT INTO import_plans (user_id,kind,settings_json,created_at,expires_at) VALUES (?,?,?,?,?)",
        params![user, kind, stringify(settings), now, now + TTL_MS],
    )?;
    Ok(Ok(db.last_insert_rowid()))
}

pub(crate) fn get_plan(db: &Connection, id: i64, user: i64, now: i64) -> Result<Option<Plan>> {
    if id <= 0 {
        return Ok(None);
    }
    Ok(plan_row(db, id)?.filter(|p| p.user_id == user && p.expires_at > now))
}

// Кусок строк: сквозные номера с 1, всё или ничего.
pub(crate) fn add_rows(
    db: &Connection,
    id: i64,
    user: i64,
    rows: &Value,
    columns: &Value,
    now: i64,
) -> Result<std::result::Result<usize, PlanError>> {
    let Some(plan) = get_plan(db, id, user, now)? else {
        return Ok(Err(PlanError {
            status: 404,
            text: "План не найден".into(),
        }));
    };
    if plan.status != "collecting" {
        return Ok(Err(PlanError {
            status: 409,
            text: "План уже считается или применён: строки в него больше не добавляются. Постройте новый план".into(),
        }));
    }
    let list = match normalize_rows(rows, columns) {
        Ok(list) => list,
        Err(e) => return Ok(Err(e)),
    };
    let count = plan.rows_count as usize;
    if count + list.len() > PLAN_ROWS {
        return Ok(Err(bad(format!(
            "В плане не больше {PLAN_ROWS} строк: уже {count}, с этим куском стало бы {}. Разбейте таблицу на несколько загрузок",
            count + list.len()
        ))));
    }
    let mut known: Vec<String> =
        serde_json::from_str(&plan.columns_json).map_err(|_| Error::InvalidQuery)?;
    let mut seen: std::collections::HashSet<String> = known.iter().cloned().collect();
    for row in &list {
        for key in row.keys() {
            if seen.insert(key.clone()) {
                known.push(key.clone())
            }
        }
    }
    if known.len() > ALL_COLUMNS {
        return Ok(Err(bad(format!(
            "В таблице больше {ALL_COLUMNS} разных колонок"
        ))));
    }
    // Размер считаем до записи: отказ ничего не оставляет, как откат транзакции Node.
    let jsons: Vec<String> = list.iter().map(stringify).collect();
    let bytes: i64 = jsons.iter().map(|j| j.len() as i64).sum();
    if plan.rows_bytes + bytes > PLAN_BYTES {
        return Ok(Err(bad(
            "Строки плана занимают слишком много места: загрузите таблицу частями меньшего размера"
                .into(),
        )));
    }
    let mut insert =
        db.prepare_cached("INSERT INTO import_plan_rows (plan_id,seq,row_json) VALUES (?,?,?)")?;
    for (i, json) in jsons.iter().enumerate() {
        insert.execute(params![id, plan.rows_count + i as i64 + 1, json])?;
    }
    db.execute(
        "UPDATE import_plans SET rows_count=rows_count+?,rows_bytes=rows_bytes+?,columns_json=? WHERE id=?",
        params![list.len() as i64, bytes, stringify(&known), id],
    )?;
    Ok(Ok(list.len()))
}

// Строки плана по порядку, пачками: строка i плана — rows[i-1].
pub(crate) fn read_rows(db: &Connection, id: i64, count: i64) -> Result<Rows> {
    let mut out: Vec<Box<str>> = Vec::new();
    let mut stmt = db.prepare_cached(
        "SELECT seq,row_json FROM import_plan_rows WHERE plan_id=? AND seq>? ORDER BY seq LIMIT ?",
    )?;
    while (out.len() as i64) < count {
        let chunk: Vec<Box<str>> = stmt
            .query_map(params![id, out.len() as i64, 1000], |r| r.get(1))?
            .collect::<Result<_>>()?;
        if chunk.is_empty() {
            break;
        }
        for json in chunk {
            // Испорченная строка роняет расчёт, а не становится пустой.
            serde_json::from_str::<Row>(&json).map_err(|_| Error::InvalidQuery)?;
            out.push(json);
        }
    }
    Ok(Rows(out))
}

pub(crate) fn set_status(db: &Connection, id: i64, status: &str) -> Result<()> {
    db.execute(
        "UPDATE import_plans SET status=? WHERE id=?",
        params![status, id],
    )?;
    Ok(())
}

// Сменить статус, только если план ещё в одном из статусов from: итог расчёта не
// затирает «применён».
pub(crate) fn set_status_if(
    db: &Connection,
    id: i64,
    status: &str,
    summary: Option<&str>,
) -> Result<usize> {
    if let Some(summary) = summary {
        db.execute(
            "UPDATE import_plans SET status=?,summary_json=? WHERE id=? AND status IN ('computing','applying')",
            params![status, summary, id],
        )
    } else {
        db.execute(
            "UPDATE import_plans SET status=? WHERE id=? AND status IN ('computing','applying')",
            params![status, id],
        )
    }
}

fn drop_rows(db: &Connection, id: i64) -> Result<()> {
    db.execute("DELETE FROM import_plan_rows WHERE plan_id=?", [id])?;
    Ok(())
}

// После применения строки уходят сразу, сводка живёт 7 суток.
pub(crate) fn mark_applied(db: &Connection, id: i64, result: &Value, now: i64) -> Result<()> {
    drop_rows(db, id)?;
    db.execute(
        "UPDATE import_plans SET status='applied',result_json=?,applied_at=?,expires_at=? WHERE id=?",
        params![stringify(result), now, now + SUMMARY_TTL_MS, id],
    )?;
    Ok(())
}

pub(crate) fn delete_plan(db: &Connection, id: i64, user: i64) -> Result<bool> {
    if get_plan(db, id, user, 0)?.is_none() {
        return Ok(false);
    }
    drop_rows(db, id)?;
    db.execute("DELETE FROM import_plans WHERE id=?", [id])?;
    Ok(true)
}

// Уборка по сроку: при старте и раз в час.
pub fn purge_expired(db: &Connection, now: i64) -> Result<usize> {
    let ids: Vec<i64> = db
        .prepare_cached("SELECT id FROM import_plans WHERE expires_at<=?")?
        .query_map([now], |r| r.get(0))?
        .collect::<Result<_>>()?;
    for id in &ids {
        drop_rows(db, *id)?;
        db.execute("DELETE FROM import_plans WHERE id=?", [id])?;
    }
    Ok(ids.len())
}

// Процесс перезапускали посреди расчёта: поток умер, транзакция откатилась.
pub fn fail_interrupted(db: &Connection) -> Result<usize> {
    db.execute(
        "UPDATE import_plans SET status='failed' WHERE status IN ('computing','applying')",
        [],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const A: i64 = 1;
    const B: i64 = 2;
    const NOW: i64 = 1_000_000;

    fn fresh() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        crate::schema::prepare(&db).unwrap();
        for id in [A, B] {
            db.execute(
                "INSERT INTO users (id,name,email,password_hash) VALUES (?1,?1,?1||'@example.test','x')",
                [id],
            )
            .unwrap();
        }
        db
    }
    fn plan(db: &Connection, user: i64) -> i64 {
        create_plan(db, user, "new_deals", &json!({}), NOW)
            .unwrap()
            .unwrap()
    }
    fn add(db: &Connection, id: i64, user: i64, rows: Value) -> Result<usize, PlanError> {
        add_rows(db, id, user, &rows, &Value::Null, NOW).unwrap()
    }
    fn rows(n: usize) -> Value {
        (0..n)
            .map(|i| json!({"Название": format!("Сделка {i}"), "Телефон": "9001112233"}))
            .collect()
    }
    fn row(db: &Connection, id: i64, seq: i64) -> Value {
        let json: String = db
            .query_row(
                "SELECT row_json FROM import_plan_rows WHERE plan_id=? AND seq=?",
                [id, seq],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&json).unwrap()
    }
    fn stored(db: &Connection, id: i64) -> i64 {
        db.query_row(
            "SELECT COUNT(*) FROM import_plan_rows WHERE plan_id=?",
            [id],
            |r| r.get(0),
        )
        .unwrap()
    }
    #[track_caller]
    fn refused<T: std::fmt::Debug>(done: Result<T, PlanError>, status: u16, part: &str) {
        let e = done.unwrap_err();
        assert!(e.status == status && e.text.contains(part), "{e:?}");
    }

    #[test]
    fn chunks_share_one_numbering() {
        let db = fresh();
        let id = plan(&db, A);
        assert_eq!(add(&db, id, A, rows(500)).unwrap(), 500);
        assert_eq!(add(&db, id, A, rows(500)).unwrap(), 500);
        assert_eq!(get_plan(&db, id, A, NOW).unwrap().unwrap().rows_count, 1000);
        // Строка 501 — первая второго куска: на номера ссылаются сообщения плана.
        assert_eq!(row(&db, id, 500)["Название"], "Сделка 499");
        assert_eq!(row(&db, id, 501)["Название"], "Сделка 0");
        let read = read_rows(&db, id, 1000).unwrap().0;
        assert_eq!(read.len(), 1000);
        assert!(read[501].contains("Сделка 1\""));
    }

    #[test]
    fn lists_of_values_take_names_from_columns() {
        let db = fresh();
        let id = plan(&db, A);
        let columns = json!(["Название", "Число", "Пусто"]);
        add_rows(&db, id, A, &json!([["Имя", 5, null]]), &columns, NOW)
            .unwrap()
            .unwrap();
        assert_eq!(
            row(&db, id, 1),
            json!({"Название": "Имя", "Число": "5", "Пусто": ""})
        );
    }

    #[test]
    fn sizes_are_limited() {
        let db = fresh();
        let id = plan(&db, A);
        let many = add(&db, id, A, rows(501));
        refused(
            many,
            400,
            "не больше 500 строк, прислано 501: пришлите меньше",
        );
        let wide: Map<String, Value> = (0..41).map(|i| (format!("к{i}"), json!("x"))).collect();
        refused(add(&db, id, A, json!([wide])), 400, "колонок больше 40");
        for _ in 0..20 {
            add(&db, id, A, rows(500)).unwrap();
        }
        refused(add(&db, id, A, rows(1)), 400, "не больше 10000 строк");
        assert_eq!(stored(&db, id), 10_000);
        let long = plan(&db, A);
        add(&db, long, A, json!([{"x": "я".repeat(3000)}])).unwrap();
        assert_eq!(row(&db, long, 1)["x"], "я".repeat(2000));
    }

    #[test]
    fn a_plan_is_seen_by_its_owner_and_three_are_live() {
        let db = fresh();
        let id = plan(&db, A);
        assert!(get_plan(&db, id, B, NOW).unwrap().is_none());
        assert!(get_plan(&db, 9999, A, NOW).unwrap().is_none());
        refused(add(&db, id, B, rows(1)), 404, "План не найден");
        assert!(!delete_plan(&db, id, B).unwrap());
        plan(&db, A);
        plan(&db, A);
        let fourth = || create_plan(&db, A, "new_deals", &json!({}), NOW).unwrap();
        refused(fourth(), 409, "уже 3 незавершённых");
        // У другого сотрудника счёт свой.
        plan(&db, B);
        assert!(delete_plan(&db, id, A).unwrap());
        fourth().unwrap();
    }

    #[test]
    fn expired_plans_leave_with_their_rows() {
        let db = fresh();
        let old = plan(&db, A);
        add(&db, old, A, rows(3)).unwrap();
        let later = NOW + TTL_MS - 10;
        let live = create_plan(&db, A, "new_deals", &json!({}), later)
            .unwrap()
            .unwrap();
        add_rows(&db, live, A, &rows(2), &Value::Null, later)
            .unwrap()
            .unwrap();
        let now = NOW + TTL_MS + 1;
        // Срок вышел раньше уборки: плана уже не видно.
        assert!(get_plan(&db, old, A, now).unwrap().is_none());
        assert_eq!(purge_expired(&db, now).unwrap(), 1);
        assert_eq!((stored(&db, old), stored(&db, live)), (0, 2));
    }

    #[test]
    fn applied_plan_keeps_only_the_summary() {
        let db = fresh();
        let id = plan(&db, A);
        add(&db, id, A, rows(5)).unwrap();
        mark_applied(&db, id, &json!({"сделок": 5}), 5000).unwrap();
        assert_eq!(stored(&db, id), 0);
        let p = plan_row(&db, id).unwrap().unwrap();
        assert_eq!(p.status, "applied");
        assert_eq!(p.result_json.as_deref(), Some(r#"{"сделок":5}"#));
        assert_eq!(p.expires_at, 5000 + SUMMARY_TTL_MS);
        let more = add_rows(&db, id, A, &rows(1), &Value::Null, 6000).unwrap();
        refused(more, 409, "уже считается или применён");
    }

    // Опоздавший итог расчёта не затирает «применён», а упавший план не держит место из трёх.
    #[test]
    fn late_status_and_failed_plans() {
        let db = fresh();
        let id = plan(&db, A);
        mark_applied(&db, id, &json!({"сделок": 1}), NOW).unwrap();
        assert_eq!(set_status_if(&db, id, "failed", None).unwrap(), 0);
        assert_eq!(set_status_if(&db, id, "ready", Some("{}")).unwrap(), 0);
        assert_eq!(plan_row(&db, id).unwrap().unwrap().status, "applied");
        let ids = [plan(&db, A), plan(&db, A), plan(&db, A)];
        set_status(&db, ids[0], "computing").unwrap();
        // Процесс перезапустили посреди расчёта.
        assert_eq!(fail_interrupted(&db).unwrap(), 1);
        plan(&db, A);
        let next = create_plan(&db, A, "new_deals", &json!({}), NOW).unwrap();
        refused(next, 409, "уже 3 незавершённых");
    }

    #[test]
    fn queries_go_by_index() {
        let db = fresh();
        for sql in [
            "SELECT seq,row_json FROM import_plan_rows WHERE plan_id=? AND seq>? ORDER BY seq LIMIT ?",
            &format!(
                "SELECT COUNT(*) FROM import_plans WHERE user_id=? AND status IN ({LIVE}) AND expires_at>?"
            ),
            "SELECT id FROM import_plans WHERE expires_at<=?",
            "SELECT id FROM contacts WHERE phone=?",
            "SELECT id FROM contacts WHERE work_phone=?",
            "SELECT id FROM contacts WHERE lower(email)=?",
            "SELECT entity_id FROM custom_field_values WHERE field_id=? AND value=?",
        ] {
            let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let blank = vec![rusqlite::types::Null; stmt.parameter_count()];
            let plan = stmt
                .query_map(rusqlite::params_from_iter(blank), |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<Result<Vec<_>>>()
                .unwrap()
                .join(" | ");
            assert!(
                plan.contains("SEARCH") && !plan.contains("SCAN"),
                "{sql}: {plan}"
            );
        }
    }
}
