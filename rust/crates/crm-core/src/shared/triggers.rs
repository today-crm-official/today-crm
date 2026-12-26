//! Правила этапов: старое правило «задача при переходе» и триггеры.
use super::*;
use crate::records::values;
use rusqlite::OptionalExtension;

const NOT_GUEST: &str =
    "NOT EXISTS(SELECT 1 FROM roles ng_r WHERE ng_r.id=u.role_id AND ng_r.kind='guest')";

// Number(x ?? 0) в JavaScript.
fn number_or_zero(v: &Value) -> f64 {
    if v.is_null() { 0.0 } else { values::number(v) }
}

fn integer(n: f64) -> bool {
    n.is_finite() && n.fract() == 0.0
}

// Число для JSON так, как его записал бы JSON.stringify: целое без дробной части.
fn json_number(n: f64) -> Value {
    if integer(n) && n.abs() < 9_007_199_254_740_992.0 {
        Value::from(n as i64)
    } else {
        Value::from(n)
    }
}

// assignableUser: Number(id) сравнивается с номером сотрудника, NaN не совпадает ни с кем.
fn assignable(db: &Connection, v: &Value) -> Result<bool> {
    let n = values::number(v);
    if n.is_nan() {
        return Ok(false);
    }
    db.prepare_cached(&format!(
        "SELECT 1 FROM users u WHERE u.id=? AND {NOT_GUEST}"
    ))?
    .exists([n])
}

fn cut(s: &str, n: usize) -> String {
    String::from_utf16_lossy(&s.encode_utf16().take(n).collect::<Vec<_>>())
}

struct Trigger {
    event: &'static str,
    idle_days: i64,
    action: String,
    config: Value,
}

fn normalize(
    db: &Connection,
    stage: i64,
    body: &Value,
) -> Result<std::result::Result<Trigger, &'static str>> {
    let event = if body["event"] == "idle" {
        "idle"
    } else {
        "enter"
    };
    let idle = number_or_zero(&body["idle_days"]);
    if event == "idle" && !(integer(idle) && (1.0..=365.0).contains(&idle)) {
        return Ok(Err("Укажите, через сколько дней без движения (1–365)"));
    }
    let Some(action) = body["action"]
        .as_str()
        .filter(|a| matches!(*a, "task" | "tag" | "owner" | "stage"))
    else {
        return Ok(Err("Неизвестное действие триггера"));
    };
    // body.config || {}: у нестроки-необъекта нужных полей нет.
    let empty = json!({});
    let c = if body["config"].is_object() {
        &body["config"]
    } else {
        &empty
    };
    let config = match action {
        "task" => {
            let title = c["title"]
                .as_str()
                .map(|s| cut(s.trim_matches(space), 500))
                .unwrap_or_default();
            let due = number_or_zero(&c["due_days"]);
            let time = c["due_time"].as_str().unwrap_or_default();
            let assignee = c["assignee"]
                .as_str()
                .filter(|a| matches!(*a, "deal_owner" | "actor" | "user"))
                .unwrap_or("deal_owner");
            if title.is_empty() {
                return Ok(Err("Напишите, что нужно сделать"));
            }
            if !(integer(due) && (0.0..=365.0).contains(&due)) {
                return Ok(Err("Срок — от 0 до 365 дней"));
            }
            let valid_time = time.is_ascii()
                && time.len() == 5
                && time.as_bytes()[2] == b':'
                && matches!(&time[..2], h if h.bytes().all(|b| b.is_ascii_digit()) && h < "24")
                && time.as_bytes()[3].is_ascii_digit()
                && time.as_bytes()[3] <= b'5'
                && time.as_bytes()[4].is_ascii_digit();
            if !time.is_empty() && !valid_time {
                return Ok(Err("Время в формате ЧЧ:ММ"));
            }
            if assignee == "user" && !assignable(db, &c["user_id"])? {
                return Ok(Err("Выберите сотрудника"));
            }
            let kind = c["task_type"]
                .as_str()
                .map(|s| s.trim_matches(space))
                .filter(|s| !s.is_empty())
                .map(|s| cut(s, 50))
                .unwrap_or_else(|| "Связаться".into());
            json!({
                "title": title,
                "task_type": kind,
                "due_days": json_number(due),
                "due_mode": if c["due_mode"] == "workdays" { "workdays" } else { "days" },
                "due_time": time,
                "assignee": assignee,
                "user_id": if assignee == "user" { json_number(values::number(&c["user_id"])) } else { Value::Null },
                "important": c["important"] == true,
            })
        }
        "tag" => {
            let tags = c["tags"]
                .as_str()
                .map(|s| cut(s.trim_matches(space), 300))
                .unwrap_or_default();
            if tags.is_empty() {
                return Ok(Err("Укажите тег"));
            }
            json!({"tags": tags})
        }
        "owner" => {
            if !assignable(db, &c["user_id"])? {
                return Ok(Err("Выберите ответственного"));
            }
            json!({"user_id": json_number(values::number(&c["user_id"]))})
        }
        _ => {
            let wanted = values::number(&c["stage_id"]);
            let target: Option<(i64, Option<i64>, String)> = if wanted.is_nan() {
                None
            } else {
                db.query_row(
                    "SELECT id,pipeline_id,kind FROM stages WHERE id=?",
                    [wanted],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
            };
            let own: Option<Option<i64>> = db
                .query_row("SELECT pipeline_id FROM stages WHERE id=?", [stage], |r| {
                    r.get(0)
                })
                .optional()?;
            let Some((id, pipeline, kind)) = target.filter(|(id, pipeline, _)| {
                own.is_some_and(|own| own == *pipeline) && *id != stage
            }) else {
                return Ok(Err("Выберите другой этап этой воронки"));
            };
            let _ = pipeline;
            if kind == "lost" {
                return Ok(Err(
                    "В «Закрыто и не реализовано» сделку переводят вручную: нужна причина отказа",
                ));
            }
            json!({"stage_id": id})
        }
    };
    Ok(Ok(Trigger {
        event,
        idle_days: if event == "idle" { idle as i64 } else { 0 },
        action: action.into(),
        config,
    }))
}

fn stage_exists(db: &Connection, id: i64) -> Result<bool> {
    db.prepare_cached("SELECT 1 FROM stages WHERE id=?")?
        .exists([id])
}

// req.body || {}: без тела правило проверяется как пустое.
fn body_or_empty(b: &Value) -> Value {
    if b.is_null() { json!({}) } else { b.clone() }
}

pub(super) fn create(db: &Connection, stage: i64, b: &Value) -> Result<JsonResponse> {
    if !stage_exists(db, stage)? {
        return Ok(error(404, "Этап не найден"));
    }
    let t = match normalize(db, stage, &body_or_empty(b))? {
        Ok(t) => t,
        Err(e) => return Ok(error(400, e)),
    };
    let position: i64 = db.query_row(
        "SELECT COALESCE(MAX(position),-1)+1 p FROM stage_triggers WHERE stage_id=?",
        [stage],
        |r| r.get(0),
    )?;
    db.execute(
        "INSERT INTO stage_triggers (stage_id,event,idle_days,action,config_json,position) VALUES (?,?,?,?,?,?)",
        params![stage, t.event, t.idle_days, t.action, stringify(&t.config), position],
    )?;
    Ok(created(json!({
        "id": db.last_insert_rowid(),
        "stage_id": stage,
        "event": t.event,
        "idle_days": t.idle_days,
        "action": t.action,
        "config": t.config,
        "position": position,
    })))
}

pub(super) fn update(db: &Connection, id: i64, b: &Value) -> Result<JsonResponse> {
    let Some((stage, position)) = db
        .query_row(
            "SELECT stage_id,position FROM stage_triggers WHERE id=?",
            [id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?
    else {
        return Ok(error(404, "Триггер не найден"));
    };
    let t = match normalize(db, stage, &body_or_empty(b))? {
        Ok(t) => t,
        Err(e) => return Ok(error(400, e)),
    };
    db.execute(
        "UPDATE stage_triggers SET event=?,idle_days=?,action=?,config_json=? WHERE id=?",
        params![t.event, t.idle_days, t.action, stringify(&t.config), id],
    )?;
    Ok(ok(json!({
        "id": id,
        "stage_id": stage,
        "event": t.event,
        "idle_days": t.idle_days,
        "action": t.action,
        "config": t.config,
        "position": position,
    })))
}

pub(super) fn delete(db: &Connection, id: i64) -> Result<JsonResponse> {
    if db.execute("DELETE FROM stage_triggers WHERE id=?", [id])? == 0 {
        return Ok(error(404, "Триггер не найден"));
    }
    Ok(ok(json!({"ok":true})))
}

pub(super) fn automation(db: &Connection, stage: i64, b: &Value) -> Result<JsonResponse> {
    if !stage_exists(db, stage)? {
        return Ok(error(404, "Этап не найден"));
    }
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let title = values::value(&b["task_title"], 255);
    // Number(undefined) — NaN, а Number(null) — 0: отсутствующее поле отличается от null.
    let days = b.get("due_days").map_or(f64::NAN, values::number);
    if title.is_empty() || !(integer(days) && (0.0..=365.0).contains(&days)) {
        return Ok(error(400, "Проверьте правило задачи"));
    }
    let first: Option<(i64, String)> = db
        .query_row(
            "SELECT id,config_json FROM stage_triggers WHERE stage_id=? AND event='enter' AND action='task' ORDER BY position,id",
            [stage],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    // { ...прежние настройки, title, due_days }: прежние ключи сохраняют место.
    let mut config = match &first {
        Some((_, raw)) => match serde_json::from_str::<Value>(raw) {
            Ok(v) => v,
            // JSON.parse бросает исключение: Node отвечает 500.
            Err(_) => return Ok(error(500, "Ошибка сервера")),
        },
        None => {
            json!({"task_type":"Связаться","due_mode":"days","due_time":"","assignee":"deal_owner","important":false})
        }
    };
    if !config.is_object() {
        config = json!({});
    }
    config["title"] = title.clone().into();
    config["due_days"] = json_number(days);
    match first {
        Some((id, _)) => db.execute(
            "UPDATE stage_triggers SET config_json=? WHERE id=?",
            params![stringify(&config), id],
        )?,
        None => db.execute(
            "INSERT INTO stage_triggers (stage_id,event,action,config_json) VALUES (?,'enter','task',?)",
            params![stage, stringify(&config)],
        )?,
    };
    Ok(ok(
        json!({"stage_id":stage,"task_title":title,"due_days":json_number(days)}),
    ))
}

pub(super) fn drop_automation(db: &Connection, stage: i64) -> Result<JsonResponse> {
    if !stage_exists(db, stage)? {
        return Ok(error(404, "Этап не найден"));
    }
    db.execute("DELETE FROM stage_triggers WHERE stage_id=?", [stage])?;
    Ok(ok(json!({"ok":true})))
}
