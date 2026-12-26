//! Воронки и этапы: создание, правка, архив, удаление,
//! порядок рабочих этапов. Сделки удалённого этапа переносятся с событием в ленте;
//! история этапа и вебхуки пишутся триггерами базы, как у Node.
use super::*;
use crate::{records::values, response::object};
use rusqlite::OptionalExtension;

const NEW_STAGES: [(&str, &str, &str); 4] = [
    ("Новый лид", "#f5e768", "active"),
    ("В работе", "#bcd3f6", "active"),
    ("Успешно реализовано", "#a9ddb1", "won"),
    ("Закрыто и не реализовано", "#e8b7b7", "lost"),
];

// Обязательное название, до 120 знаков.
fn required(v: &Value) -> Option<&str> {
    let s = v.as_str()?.trim_matches(space);
    (!s.is_empty() && s.encode_utf16().count() <= 120).then_some(s)
}

fn exists(db: &Connection, table: &str, id: Option<i64>) -> Result<Option<i64>> {
    let Some(id) = id else { return Ok(None) };
    Ok(db
        .prepare_cached(&format!("SELECT 1 FROM {table} WHERE id=?"))?
        .exists([id])?
        .then_some(id))
}

fn color(b: &Value) -> String {
    let c = values::value(&b["color"], 20);
    if c.is_empty() { "#cbd9ee".into() } else { c }
}

pub(super) fn create(db: &Connection, b: &Value) -> Result<JsonResponse> {
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let Some(title) = required(&b["name"]) else {
        return Ok(error(400, "Укажите название"));
    };
    db.execute(
        "INSERT INTO pipelines (name,sort_order) VALUES (?,?)",
        params![title, 1_000_000_000],
    )?;
    let id = db.last_insert_rowid();
    for (order, (name, color, kind)) in NEW_STAGES.iter().enumerate() {
        db.prepare_cached(
            "INSERT INTO stages (pipeline_id,name,color,sort_order,kind) VALUES (?,?,?,?,?)",
        )?
        .execute(params![id, name, color, order as i64, kind])?;
    }
    super::dictionaries::renumber(db)?;
    Ok(created(json!({"id":id,"name":title})))
}

pub(super) fn update(db: &Connection, id: i64, b: &Value) -> Result<JsonResponse> {
    let Some(id) = exists(db, "pipelines", Some(id))? else {
        return Ok(error(404, "Воронка не найдена"));
    };
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let name = b.get("name");
    let title = match name {
        Some(v) => match required(v) {
            Some(t) => Some(t),
            None => return Ok(error(400, "Укажите название")),
        },
        None => None,
    };
    let archived = match b.get("archived") {
        None => None,
        Some(Value::Bool(v)) => Some(*v),
        Some(_) => return Ok(error(400, "Укажите, в архиве ли воронка")),
    };
    if let Some(title) = title {
        db.execute("UPDATE pipelines SET name=? WHERE id=?", params![title, id])?;
    }
    if let Some(archived) = archived {
        // Из архива воронка встаёт в конец своей группы: 1e9 renumber ставит последним.
        db.execute(
            "UPDATE pipelines SET archived_at=CASE WHEN ? THEN CURRENT_TIMESTAMP ELSE NULL END, sort_order=CASE WHEN ? THEN sort_order ELSE 1e9 END WHERE id=?",
            params![archived as i64, archived as i64, id],
        )?;
        super::dictionaries::renumber(db)?;
    }
    Ok(ok(db.query_row(
        "SELECT * FROM pipelines WHERE id=?",
        [id],
        object,
    )?))
}

pub(super) fn delete(db: &Connection, id: i64) -> Result<JsonResponse> {
    let Some(id) = exists(db, "pipelines", Some(id))? else {
        return Ok(error(404, "Воронка не найдена"));
    };
    let count = |sql: &str| -> Result<i64> { db.query_row(sql, [id], |r| r.get(0)) };
    let deals = count(
        "SELECT COUNT(*) n FROM deals d JOIN stages s ON s.id=d.stage_id WHERE s.pipeline_id=?",
    )?;
    if deals > 0 {
        return Ok(error(
            409,
            &format!(
                "В воронке есть сделки ({deals}, вместе с корзиной). Перенесите их или отправьте воронку в архив"
            ),
        ));
    }
    if count("SELECT COUNT(*) n FROM inbox_leads WHERE pipeline_id=?")? > 0 {
        return Ok(error(
            409,
            "В воронке есть неразобранные заявки. Разберите их или отправьте воронку в архив",
        ));
    }
    if count("SELECT COUNT(*) n FROM lead_forms WHERE pipeline_id=?")? > 0 {
        return Ok(error(
            409,
            "К воронке привязаны формы заявок. Удалите формы или отправьте воронку в архив",
        ));
    }
    let all: i64 = db.query_row("SELECT COUNT(*) n FROM pipelines", [], |r| r.get(0))?;
    if all <= 1 {
        return Ok(error(409, "Последнюю воронку удалить нельзя"));
    }
    db.execute("DELETE FROM pipelines WHERE id=?", [id])?;
    Ok(ok(json!({"ok":true})))
}

pub(super) fn create_stage(db: &Connection, b: &Value) -> Result<JsonResponse> {
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let pid = exists(db, "pipelines", values::int(&b["pipeline_id"]))?;
    let (Some(pid), Some(name)) = (pid, required(&b["name"])) else {
        return Ok(error(400, "Проверьте этап"));
    };
    let active: i64 = db.query_row(
        "SELECT COUNT(*) n FROM stages WHERE pipeline_id=? AND kind='active'",
        [pid],
        |r| r.get(0),
    )?;
    // Место среди рабочих этапов, Number(position) в Node; без него этап встаёт последним.
    let position = match &b["position"] {
        Value::Null => active as f64,
        v => values::number(v),
    };
    if !(position.fract() == 0.0
        && position.abs() <= 9_007_199_254_740_991.0
        && position >= 0.0
        && position <= active as f64)
    {
        return Ok(error(400, "Проверьте место этапа"));
    }
    let anchor: Option<Option<f64>> = db
        .query_row(
            "SELECT sort_order FROM stages WHERE pipeline_id=? AND kind='active' ORDER BY sort_order,id LIMIT 1 OFFSET ?",
            params![pid, position as i64],
            |r| r.get(0),
        )
        .optional()?;
    let order = match anchor {
        Some(order) => order.unwrap_or(0.0),
        None => {
            let top: Option<f64> = db.query_row(
                "SELECT MAX(sort_order) m FROM stages WHERE pipeline_id=? AND kind='active'",
                [pid],
                |r| r.get(0),
            )?;
            top.unwrap_or(-1.0) + 1.0
        }
    };
    db.execute(
        "UPDATE stages SET sort_order=sort_order+1 WHERE pipeline_id=? AND sort_order>=?",
        params![pid, order],
    )?;
    db.execute(
        "INSERT INTO stages (pipeline_id,name,color,sort_order) VALUES (?,?,?,?)",
        params![pid, name, color(b), order],
    )?;
    Ok(created(json!({"id":db.last_insert_rowid()})))
}

pub(super) fn update_stage(db: &Connection, id: i64, b: &Value) -> Result<JsonResponse> {
    if exists(db, "stages", Some(id))?.is_none() {
        return Ok(error(400, "Проверьте этап"));
    }
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let Some(name) = required(&b["name"]) else {
        return Ok(error(400, "Проверьте этап"));
    };
    db.execute(
        "UPDATE stages SET name=?,color=? WHERE id=?",
        params![name, color(b), id],
    )?;
    Ok(ok(json!({"ok":true})))
}

pub(super) fn delete_stage(
    db: &Connection,
    p: &Policy<'_>,
    id: i64,
    in_query: Option<i64>,
    b: &Value,
) -> Result<JsonResponse> {
    let Some(stage) = db
        .query_row("SELECT * FROM stages WHERE id=?", [id], object)
        .optional()?
    else {
        return Ok(error(404, "Этап не найден"));
    };
    if stage["kind"] != "active" {
        return Ok(error(
            400,
            "Этапы «Успешно» и «Не реализовано» удалить нельзя",
        ));
    }
    let pipeline = stage["pipeline_id"].as_i64();
    let active: i64 = db.query_row(
        "SELECT COUNT(*) n FROM stages WHERE pipeline_id=? AND kind='active'",
        [pipeline],
        |r| r.get(0),
    )?;
    if active <= 1 {
        return Ok(error(
            400,
            "В воронке должен остаться хотя бы один рабочий этап",
        ));
    }
    let count: i64 = db.query_row("SELECT COUNT(*) n FROM deals WHERE stage_id=?", [id], |r| {
        r.get(0)
    })?;
    // req.body?.move_to ?? req.query.move_to
    let target = match &b["move_to"] {
        Value::Null => in_query,
        v => values::int(v),
    };
    if count > 0 {
        let same = match target {
            Some(t) if t != id => {
                db.query_row("SELECT pipeline_id FROM stages WHERE id=?", [t], |r| {
                    r.get::<_, Option<i64>>(0)
                })
                .optional()?
                .flatten()
                    == pipeline
            }
            _ => false,
        };
        if !same {
            return Ok(error(
                409,
                &format!("На этапе {count} сделок: выберите, куда их перенести"),
            ));
        }
        let target = target.unwrap_or_default();
        let moved = db
            .prepare("SELECT id FROM deals WHERE stage_id=?")?
            .query_map([id], |r| r.get::<_, i64>(0))?
            .collect::<Result<Vec<_>>>()?;
        db.execute(
            "UPDATE deals SET stage_id=?,updated_at=CURRENT_TIMESTAMP WHERE stage_id=?",
            params![target, id],
        )?;
        let name: String =
            db.query_row("SELECT name FROM stages WHERE id=?", [target], |r| r.get(0))?;
        let old = stage["name"].as_str().unwrap_or_default();
        let message = format!("Этап изменён: {name} · этап «{old}» удалён");
        for deal in moved {
            db.prepare_cached("INSERT INTO activity (deal_id,user_id,event,via) VALUES (?,?,?,?)")?
                .execute(params![deal, p.me(), message, p.via()])?;
        }
    }
    db.execute("DELETE FROM stage_automations WHERE stage_id=?", [id])?;
    db.execute("DELETE FROM stages WHERE id=?", [id])?;
    Ok(ok(json!({"ok":true,"moved":count})))
}

pub(super) fn stage_order(db: &Connection, pid: i64, b: &Value) -> Result<JsonResponse> {
    let Some(pid) = exists(db, "pipelines", Some(pid))? else {
        return Ok(error(404, "Воронка не найдена"));
    };
    let actual = db
        .prepare(
            "SELECT id FROM stages WHERE pipeline_id=? AND kind='active' ORDER BY sort_order,id",
        )?
        .query_map([pid], |r| r.get::<_, i64>(0))?
        .collect::<Result<Vec<_>>>()?;
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let ids = &b["ids"];
    // includes и Set сравнивают числа JSON по значению: 5.0 и 5 — один номер.
    let list: Option<Vec<i64>> = ids.as_array().and_then(|a| {
        a.iter()
            .map(|v| {
                v.as_f64()
                    .filter(|x| v.is_number() && x.fract() == 0.0)
                    .map(|x| x as i64)
                    .filter(|id| actual.contains(id))
            })
            .collect()
    });
    let valid = list.as_ref().is_some_and(|list| {
        let mut distinct = list.clone();
        distinct.sort_unstable();
        distinct.dedup();
        list.len() == actual.len() && distinct.len() == actual.len()
    });
    let Some(list) = list.filter(|_| valid) else {
        return Ok(error(400, "Укажите все рабочие этапы без повторов"));
    };
    for (index, id) in list.iter().enumerate() {
        db.prepare_cached("UPDATE stages SET sort_order=? WHERE id=?")?
            .execute(params![index as i64, id])?;
    }
    Ok(ok(json!({"ok":true,"ids":ids})))
}
