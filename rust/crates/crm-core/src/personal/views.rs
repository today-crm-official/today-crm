use super::*;
use crate::{
    query::{number, positive},
    response::stringify,
    space,
};
use rusqlite::OptionalExtension;

fn name(body: &Value) -> &str {
    body["name"].as_str().unwrap_or("").trim_matches(space)
}

fn short(v: &Value) -> bool {
    v.as_str().is_some_and(|s| s.encode_utf16().count() <= 255)
}
fn list(v: &Value, max: usize, valid: fn(&Value) -> bool) -> bool {
    v.as_array()
        .is_some_and(|a| a.len() <= max && a.iter().all(valid))
}

// Число читается как Number(v) в JavaScript, в том числе для строк и массивов.
fn identifier(v: &Value) -> bool {
    match v {
        Value::String(s) => positive(s).is_some(),
        Value::Number(n) => n
            .as_f64()
            .is_some_and(|v| v > 0. && v.fract() == 0. && v < 9007199254740992.),
        Value::Bool(true) => true,
        Value::Array(a) if a.len() == 1 && !a[0].is_boolean() => identifier(&a[0]),
        _ => false,
    }
}

fn valid(filter: &Value) -> bool {
    let Some(fields) = filter.as_object() else {
        return false;
    };
    const TEXT: &[&str] = &[
        "preset",
        "name",
        "owner",
        "source",
        "tag",
        "priceFrom",
        "priceTo",
        "createdFrom",
        "createdTo",
    ];
    if !TEXT.iter().all(|key| short(&filter[key])) || !list(&filter["stageIds"], 100, identifier) {
        return false;
    }
    fields.iter().all(|(key, v)| {
        let text = v.as_str().unwrap_or("");
        match key.as_str() {
            "preset" => matches!(
                text,
                "" | "open" | "mine" | "won" | "lost" | "noTasks" | "overdue"
            ),
            "owner" => text.is_empty() || identifier(v),
            "stageIds" | "name" | "source" | "tag" => true,
            "priceFrom" | "priceTo" => {
                text.trim_matches(space).is_empty()
                    || number(text).is_some_and(|n| n.fract() == 0. && (0.0..=1e12).contains(&n))
            }
            "createdFrom" | "createdTo" => {
                text.is_empty()
                    || (text.len() == 10
                        && text.bytes().enumerate().all(|(i, b)| {
                            if i == 4 || i == 7 {
                                b == b'-'
                            } else {
                                b.is_ascii_digit()
                            }
                        }))
            }
            "dateField" => matches!(text, "created" | "updated"),
            "tasks" => v.is_string() && matches!(text, "" | "none" | "open" | "overdue"),
            "owners" | "tags" | "sources" | "createdBy" | "updatedBy" => list(v, 200, short),
            "pipelineIds" => list(v, 200, identifier),
            "fields" => v.as_object().is_some_and(|obj| {
                obj.len() <= 100
                    && obj
                        .iter()
                        .all(|(id, v)| positive(id).is_some() && (short(v) || list(v, 100, short)))
            }),
            _ => false,
        }
    })
}

pub(super) fn filter(
    db: &Connection,
    user: i64,
    body: &Value,
    id: Option<i64>,
    delete: bool,
) -> Result<JsonResponse> {
    let missing = || error(404, "Фильтр не найден");
    if delete {
        let n = db.execute(
            "DELETE FROM deal_saved_filters WHERE id=? AND user_id=?",
            params![id, user],
        )?;
        return Ok(if n == 0 {
            missing()
        } else {
            ok(json!({"ok":true}))
        });
    }
    if body.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let name = name(body);
    if name.is_empty()
        || name.encode_utf16().count() > 80
        || (id.is_none() && !valid(&body["filter"]))
    {
        return Ok(error(
            400,
            if id.is_some() {
                "Введите название фильтра"
            } else {
                "Проверьте название и условия фильтра"
            },
        ));
    }
    let names = db
        .prepare_cached("SELECT id,name FROM deal_saved_filters WHERE user_id=?")?
        .query_map([user], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>>>()?;
    let key = name.to_lowercase();
    let same = names
        .iter()
        .find(|(row, s)| Some(*row) != id && s.to_lowercase() == key);
    let id = if let Some(id) = id {
        if !names.iter().any(|(row, _)| *row == id) {
            return Ok(missing());
        }
        if same.is_some() {
            return Ok(error(409, "Фильтр с таким названием уже есть"));
        }
        db.execute(
            "UPDATE deal_saved_filters SET name=? WHERE id=?",
            params![name, id],
        )?;
        id
    } else {
        let raw = stringify(&body["filter"]);
        if let Some((id, _)) = same {
            db.execute(
                "UPDATE deal_saved_filters SET name=?,filter_json=? WHERE id=?",
                params![name, raw, id],
            )?;
            *id
        } else {
            if names.len() >= 30 {
                return Ok(error(400, "Можно сохранить не больше 30 фильтров"));
            }
            db.execute(
                "INSERT INTO deal_saved_filters(user_id,name,filter_json) VALUES(?,?,?)",
                params![user, name, raw],
            )?;
            db.last_insert_rowid()
        }
    };
    db.query_row(
        "SELECT filter_json,created_at FROM deal_saved_filters WHERE id=?",
        [id],
        |row| {
            let filter: Value = crate::json::stored(&row.get::<_, String>(0)?)?;
            Ok(ok(
                json!({"id":id,"name":name,"filter":filter,"created_at":row.get::<_,String>(1)?}),
            ))
        },
    )
}

fn object(v: &Value) -> Option<String> {
    let raw = stringify(v.as_object()?);
    (raw.encode_utf16().count() <= 20000).then_some(raw)
}
pub(super) fn prefs(db: &Connection, user: i64, body: &Value) -> Result<JsonResponse> {
    let Some(raw) = object(&body["state"]) else {
        return Ok(error(400, "Проверьте фильтры отчётов"));
    };
    db.execute("INSERT INTO report_prefs(user_id,state_json) VALUES(?,?) ON CONFLICT(user_id) DO UPDATE SET state_json=excluded.state_json",params![user,raw])?;
    Ok(ok(json!({"ok":true})))
}
pub(super) fn report(
    db: &Connection,
    user: i64,
    body: &Value,
    id: Option<i64>,
    delete: bool,
) -> Result<JsonResponse> {
    let missing = || error(404, "Отчёт не найден");
    if delete {
        let n = db.execute(
            "DELETE FROM saved_reports WHERE id=? AND user_id=?",
            params![id, user],
        )?;
        return Ok(if n == 0 {
            missing()
        } else {
            ok(json!({"ok":true}))
        });
    }
    let old = if let Some(id) = id {
        let Some(row) = db
            .query_row(
                "SELECT tab,filters_json FROM saved_reports WHERE id=? AND user_id=?",
                [id, user],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        else {
            return Ok(missing());
        };
        Some(row)
    } else {
        None
    };
    let label = name(body)
        .split(space)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let label = String::from_utf16_lossy(&label.encode_utf16().take(120).collect::<Vec<_>>());
    if label.is_empty() {
        return Ok(error(400, "Назовите отчёт"));
    }
    let (tab, raw) = if let Some(old) = old {
        old
    } else {
        let tab = body["tab"].as_str().unwrap_or("");
        let Some(raw) = object(&body["filters"]).filter(|_| {
            matches!(
                tab,
                "day" | "ceo" | "rop" | "compare" | "control" | "journal"
            )
        }) else {
            return Ok(error(400, "Проверьте отчёт"));
        };
        if db.query_row(
            "SELECT COUNT(*)>=200 FROM saved_reports WHERE user_id=?",
            [user],
            |r| r.get(0),
        )? {
            return Ok(error(400, "Сохранено 200 отчётов: удалите лишние"));
        }
        (tab.to_owned(), raw)
    };
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM saved_reports WHERE user_id=? AND name=? AND id IS NOT ?)",
        params![user, label, id],
        |r| r.get(0),
    )? {
        return Ok(error(409, "Отчёт с таким именем уже есть"));
    }
    let (id, status) = if let Some(id) = id {
        db.execute(
            "UPDATE saved_reports SET name=? WHERE id=?",
            params![label, id],
        )?;
        (id, 200)
    } else {
        db.execute(
            "INSERT INTO saved_reports(user_id,name,tab,filters_json) VALUES(?,?,?,?)",
            params![user, label, tab, raw],
        )?;
        (db.last_insert_rowid(), 201)
    };
    let filters = crate::json::stored(&raw)?;
    let mut r = ok(json!({"id":id,"name":label,"tab":tab,"filters":filters}));
    r.status = status;
    Ok(r)
}
