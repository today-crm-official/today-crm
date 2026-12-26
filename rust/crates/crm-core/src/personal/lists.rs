use super::*;
use crate::{
    access::{Record, Trash},
    boot::Columns,
};
use rusqlite::OptionalExtension;
use std::collections::HashSet;

pub(super) fn columns(
    db: &Connection,
    user: i64,
    body: &Value,
    deal: bool,
) -> Result<JsonResponse> {
    // Без JSON Express оставляет req.body неопределённым. Обращение к
    // req.body.columns в обоих обработчиках попадает в общий ответ 500.
    if body.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let invalid = || error(400, "Проверьте колонки списка");
    let kind = if deal {
        "deal"
    } else {
        let k = body["kind"]
            .as_str()
            .unwrap_or("")
            .trim_matches(crate::space);
        if !matches!(k, "contact" | "company" | "all") {
            return Ok(invalid());
        }
        k
    };
    let allowed = Columns::load(db, kind)?;
    let Some(columns) = body["columns"].as_array() else {
        return Ok(invalid());
    };
    let mut keys = HashSet::new();
    if !(1..=100).contains(&columns.len())
        || !columns.iter().all(|v| {
            v.as_str()
                .is_some_and(|key| allowed.valid(key) && keys.insert(key))
        })
        || !keys.contains("name")
    {
        return Ok(invalid());
    }
    let raw = body["columns"].to_string();
    if !deal {
        db.execute(
            "INSERT INTO entity_list_columns(user_id,kind,columns_json) VALUES(?,?,?)
        ON CONFLICT(user_id,kind) DO UPDATE SET columns_json=excluded.columns_json",
            params![user, kind, raw],
        )?;
        return Ok(ok(json!({"columns":columns})));
    }
    let widths = if let Some(value) = body.get("widths") {
        allowed.widths(value)
    } else {
        let old = db
            .query_row(
                "SELECT widths_json FROM deal_list_columns WHERE user_id=?",
                [user],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        allowed.widths(
            &old.and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
        )
    };
    db.execute("INSERT INTO deal_list_columns(user_id,columns_json,widths_json) VALUES(?,?,?)
        ON CONFLICT(user_id) DO UPDATE SET columns_json=excluded.columns_json,widths_json=excluded.widths_json",params![user,raw,widths.to_string()])?;
    Ok(ok(json!({"columns":columns,"widths":widths})))
}

pub(super) fn favorites(
    db: &Connection,
    p: &Policy<'_>,
    body: &Value,
    id: Option<i64>,
    delete: bool,
) -> Result<JsonResponse> {
    let user = p.me();
    let list = || {
        db.prepare_cached("SELECT pipeline_id FROM pipeline_favorites WHERE user_id=? ORDER BY sort_order,pipeline_id")?.query_map([user],|r|r.get::<_,i64>(0))?.collect::<Result<Vec<_>>>()
    };
    if let Some(id) = id {
        if delete {
            db.execute(
                "DELETE FROM pipeline_favorites WHERE user_id=? AND pipeline_id=?",
                [user, id],
            )?;
        } else {
            if !p.visible(Record::Pipeline, id, Trash::Live)? {
                return Ok(error(404, "Воронка не найдена"));
            }
            db.execute("INSERT OR IGNORE INTO pipeline_favorites(user_id,pipeline_id,sort_order)
            VALUES(?,?,(SELECT COALESCE(MAX(sort_order),-1)+1 FROM pipeline_favorites WHERE user_id=?))",[user,id,user])?;
        }
    } else {
        if body.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        let invalid = || error(400, "Укажите воронки по порядку");
        let Some(ids) = body["ids"].as_array() else {
            return Ok(invalid());
        };
        if !ids
            .iter()
            .all(|id| id.as_f64().is_some_and(|n| n.fract() == 0.))
        {
            return Ok(invalid());
        }
        let mut remaining = list()?.into_iter().collect::<HashSet<_>>();
        let ids = ids
            .iter()
            .map(|v| v.as_f64().unwrap() as i64)
            .collect::<Vec<_>>();
        if ids.len() != remaining.len() || !ids.iter().all(|id| remaining.remove(id)) {
            return Ok(error(
                409,
                "Избранное изменилось: меню обновлено, перетащите ещё раз",
            ));
        }
        let mut update = db.prepare(
            "UPDATE pipeline_favorites SET sort_order=? WHERE user_id=? AND pipeline_id=?",
        )?;
        for (index, id) in ids.iter().enumerate() {
            update.execute(params![index as i64, user, id])?;
        }
    }
    Ok(ok(list()?))
}
