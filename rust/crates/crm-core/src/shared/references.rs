use super::*;
use crate::response::object;
use rusqlite::OptionalExtension;

fn pipeline(db: &Connection, pid: i64) -> Result<bool> {
    db.prepare_cached("SELECT 1 FROM pipelines WHERE id=?")?
        .exists([pid])
}

pub(super) fn layout(db: &Connection, pid: i64, b: &Value) -> Result<JsonResponse> {
    if !pipeline(db, pid)? {
        return Ok(error(404, "Воронка не найдена"));
    }
    let fields = &b["fields"];
    if !boot::valid_keys(db, fields, true)? {
        return Ok(error(400, "Выберите от одного до семи полей сделки"));
    }
    let avatar = match &b["show_avatar"] {
        Value::Null => true,
        Value::Bool(v) => *v,
        _ => return Ok(error(400, "Проверьте отображение аватара")),
    };
    db.execute("INSERT INTO deal_card_layouts(pipeline_id,fields_json,show_avatar) VALUES(?,?,?)
        ON CONFLICT(pipeline_id) DO UPDATE SET fields_json=excluded.fields_json,show_avatar=excluded.show_avatar",
        params![pid,stringify(fields),avatar])?;
    Ok(ok(
        json!({"pipeline_id":pid,"fields":fields,"show_avatar":avatar}),
    ))
}

pub(super) fn shown(db: &Connection, b: &Value) -> Result<JsonResponse> {
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let keys = &b["keys"];
    if b.get("keys") == Some(&Value::Null) {
        db.execute("DELETE FROM app_settings WHERE key='deal_fields_shown'", [])?;
    } else if boot::valid_keys(db, keys, false)? {
        save(db, "deal_fields_shown", &stringify(keys))?;
    } else {
        return Ok(error(400, "Неверный список полей"));
    }
    Ok(ok(keys))
}

// В отличие от required, value в Node обрезает строку до заданного числа единиц UTF-16.
fn value(v: &Value, max: usize) -> String {
    String::from_utf16_lossy(
        &v.as_str()
            .unwrap_or_default()
            .trim_matches(space)
            .encode_utf16()
            .take(max)
            .collect::<Vec<_>>(),
    )
}

pub(super) fn tag(db: &Connection, p: &Policy<'_>, b: &Value) -> Result<JsonResponse> {
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let tag = value(&b["tag"], 100);
    if tag.is_empty() || tag.contains(',') {
        return Ok(error(400, "Укажите тег"));
    }
    let key = tag.trim_matches(space).to_lowercase();
    let color = &b["color"];
    if color.is_null() || color == false || color == "" || color.as_f64() == Some(0.) {
        db.execute("DELETE FROM tag_colors WHERE tag_key=?", [key])?;
    } else {
        let Some(s) = color.as_str().filter(|s| {
            s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|c| c.is_ascii_hexdigit())
        }) else {
            return Ok(error(400, "Проверьте цвет"));
        };
        db.execute("INSERT INTO tag_colors(tag_key,color) VALUES(?,?) ON CONFLICT(tag_key) DO UPDATE SET color=excluded.color",[key,s.to_ascii_lowercase()])?;
    }
    boot::read(db, p, &Read::TagColors, &Query::default())
}

pub(super) fn form(db: &Connection, pid: i64, b: &Value) -> Result<JsonResponse> {
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    if !pipeline(db, pid)? {
        return Ok(error(404, "Воронка не найдена"));
    }
    let title = value(&b["title"], 120);
    if title.is_empty() {
        return Ok(error(400, "Укажите название формы"));
    }
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let token = bytes.iter().map(|x| format!("{x:02x}")).collect::<String>();
    db.execute(
        "INSERT INTO lead_forms(pipeline_id,title,token) VALUES(?,?,?)",
        params![pid, title, token],
    )?;
    Ok(created(
        json!({"id":db.last_insert_rowid(),"pipeline_id":pid,"title":title,"token":token,"active":1}),
    ))
}

pub(super) fn update_form(db: &Connection, id: i64, b: &Value) -> Result<JsonResponse> {
    if !db
        .prepare_cached("SELECT 1 FROM lead_forms WHERE id=?")?
        .exists([id])?
    {
        return Ok(error(404, "Форма не найдена"));
    }
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let title = value(&b["title"], 120);
    let Some(active) = b["active"].as_bool().filter(|_| !title.is_empty()) else {
        return Ok(error(400, "Проверьте настройки формы"));
    };
    db.execute(
        "UPDATE lead_forms SET title=?,active=? WHERE id=?",
        params![title, active, id],
    )?;
    Ok(ok(
        json!({"id":id,"title":title,"active":i64::from(active)}),
    ))
}

pub(super) fn template(db: &Connection, id: Option<i64>, b: &Value) -> Result<JsonResponse> {
    let old = if let Some(id) = id {
        let Some(row) = db
            .query_row(
                "SELECT name,text,sort_order FROM message_templates WHERE id=?",
                [id],
                object,
            )
            .optional()?
        else {
            return Ok(error(404, "Шаблон не найден"));
        };
        row
    } else {
        json!({"sort_order":0})
    };
    let get = |key: &str| b.get(key).unwrap_or(&old[key]);
    let (Some(name), Some(text), Some(order)) = (
        required(get("name"), 120),
        required(get("text"), 4096),
        get("sort_order")
            .as_f64()
            .filter(|n| n.fract() == 0. && (0.0..9_007_199_254_740_992.).contains(n)),
    ) else {
        return Ok(error(400, "Проверьте название, текст и порядок шаблона"));
    };
    let row = |id: i64| json!({"id":id,"name":name,"text":text,"sort_order":order as i64});
    if let Some(id) = id {
        db.execute(
            "UPDATE message_templates SET name=?,text=?,sort_order=? WHERE id=?",
            params![name, text, order, id],
        )?;
        Ok(ok(row(id)))
    } else {
        db.execute(
            "INSERT INTO message_templates(name,text,sort_order) VALUES(?,?,?)",
            params![name, text, order],
        )?;
        Ok(created(row(db.last_insert_rowid())))
    }
}

pub(super) fn delete_template(db: &Connection, id: i64) -> Result<JsonResponse> {
    if db.execute("DELETE FROM message_templates WHERE id=?", [id])? == 0 {
        return Ok(error(404, "Шаблон не найден"));
    }
    Ok(ok(json!({"ok":true})))
}
