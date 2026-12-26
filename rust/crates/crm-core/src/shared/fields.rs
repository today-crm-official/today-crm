//! Свои поля сделки, контакта и компании: создание и правка.
use super::*;
use crate::{records::values, response::object};
use rusqlite::OptionalExtension;

fn kind(v: &Value) -> Option<&str> {
    v.as_str()
        .filter(|s| matches!(*s, "deal" | "contact" | "company"))
}

// fieldOptions: от 1 до 50 вариантов, каждый после обрезки от 1 до 120 единиц UTF-16,
// без повторов без учёта регистра.
fn field_options(input: &Value) -> Option<Vec<Value>> {
    let list = input.as_array().filter(|a| (1..=50).contains(&a.len()))?;
    let options: Vec<String> = list
        .iter()
        .map(|item| {
            item.as_str()
                .map(|s| s.trim_matches(space))
                .unwrap_or("")
                .to_string()
        })
        .collect();
    if options
        .iter()
        .any(|o| o.is_empty() || o.encode_utf16().count() > 120)
    {
        return None;
    }
    let mut keys: Vec<String> = options
        .iter()
        .map(|o| crate::sql::search::lower(o))
        .collect();
    keys.sort();
    keys.dedup();
    (keys.len() == options.len()).then(|| options.into_iter().map(Value::from).collect())
}

// storedOptions: сохранённый JSON-массив, иначе пустой список.
fn stored_options(raw: &Value) -> Vec<Value> {
    raw.as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| match v {
            Value::Array(a) => Some(a),
            _ => None,
        })
        .unwrap_or_default()
}

fn duplicate(db: &Connection, kind: &str, name: &str, except: Option<i64>) -> Result<bool> {
    db.prepare_cached(
        "SELECT 1 FROM custom_fields WHERE entity_type=? AND lower(name)=lower(?) AND (? IS NULL OR id<>?)",
    )?
    .exists(params![kind, name, except, except])
}

pub(super) fn create(db: &Connection, b: &Value) -> Result<JsonResponse> {
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let kind = kind(&b["entity_type"]);
    let field_type = b["field_type"]
        .as_str()
        .filter(|t| matches!(*t, "text" | "number" | "date" | "url" | "select"));
    let name = values::value(&b["name"], 120);
    let options = if field_type == Some("select") {
        field_options(&b["options"])
    } else {
        Some(vec![])
    };
    let (Some(field_type), Some(options)) = (field_type, options) else {
        return Ok(error(400, "Проверьте поле и варианты"));
    };
    let Some(entity_type) = kind.filter(|_| !name.is_empty()) else {
        return Ok(error(400, "Проверьте поле и варианты"));
    };
    if duplicate(db, entity_type, &name, None)? {
        return Ok(error(409, "Поле с таким названием уже есть"));
    }
    let order: i64 = db.query_row(
        "SELECT COUNT(*) FROM custom_fields WHERE entity_type=?",
        [entity_type],
        |r| r.get(0),
    )?;
    let options_json = stringify(Value::Array(options));
    let api_only = (b["api_only"] == true) as i64;
    db.execute(
        "INSERT INTO custom_fields (entity_type,name,field_type,options_json,sort_order,api_only) VALUES (?,?,?,?,?,?)",
        params![entity_type, name, field_type, options_json, order, api_only],
    )?;
    Ok(created(json!({
        "id": db.last_insert_rowid(),
        "entity_type": entity_type,
        "name": name,
        "field_type": field_type,
        "options_json": options_json,
        "sort_order": order,
        "api_only": api_only,
    })))
}

pub(super) fn update(db: &Connection, id: i64, b: &Value) -> Result<JsonResponse> {
    let Some(mut old) = db
        .query_row("SELECT * FROM custom_fields WHERE id=?", [id], object)
        .optional()?
    else {
        return Ok(error(404, "Поле не найдено"));
    };
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let name = values::value(&b["name"], 120);
    if name.is_empty() {
        return Ok(error(400, "Укажите название поля"));
    }
    let entity_type = old["entity_type"].as_str().unwrap_or_default().to_string();
    if duplicate(db, &entity_type, &name, Some(id))? {
        return Ok(error(409, "Поле с таким названием уже есть"));
    }
    let select = old["field_type"] == "select";
    let options = if select && b.get("options").is_some() {
        field_options(&b["options"])
    } else {
        Some(stored_options(&old["options_json"]))
    };
    let Some(options) = options else {
        return Ok(error(400, "Проверьте варианты"));
    };
    if select {
        let used = db
            .prepare(
                "SELECT DISTINCT value FROM custom_field_values WHERE field_id=? AND value<>''",
            )?
            .query_map([id], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>>>()?;
        if used.iter().any(|v| !options.iter().any(|o| o == v)) {
            return Ok(error(
                400,
                "Нельзя удалить вариант, который уже используется",
            ));
        }
    }
    let options_json = stringify(Value::Array(options));
    let api_only = match &b["api_only"] {
        Value::Bool(v) => Value::from(*v as i64),
        _ => old["api_only"].clone(),
    };
    db.execute(
        "UPDATE custom_fields SET name=?,options_json=?,api_only=? WHERE id=?",
        params![name, options_json, api_only.as_i64(), id],
    )?;
    // Поле стало или перестало быть «ИНН»: ключи защиты от дублей строятся заново.
    let old_name = old["name"].as_str().unwrap_or_default().to_string();
    let inn =
        |n: &str| -> Result<bool> { db.query_row("SELECT dup_inn_field(?)=1", [n], |r| r.get(0)) };
    if matches!(entity_type.as_str(), "contact" | "company") && inn(&old_name)? != inn(&name)? {
        rebuild_inn_keys(db, &entity_type)?;
    }
    old["name"] = name.into();
    old["options_json"] = options_json.into();
    old["api_only"] = api_only;
    Ok(ok(old))
}

// Ключи дублей по ИНН после правки поля.
pub(crate) fn rebuild_inn_keys(db: &Connection, kind: &str) -> Result<()> {
    db.execute(
        "DELETE FROM entity_keys WHERE kind=? AND key>='inn:' AND key<'inn;'",
        [kind],
    )?;
    let (table, company, person) = if kind == "contact" {
        ("contacts", "e.company_id", "dup_person(e.name)")
    } else {
        ("companies", "NULL", "''")
    };
    db.execute(
        &format!(
            "INSERT INTO entity_keys (kind,key,entity_id,company_id,person)
             SELECT DISTINCT ?1, 'inn:' || dup_inn(v.value), v.entity_id, {company}, {person}
             FROM custom_fields f JOIN custom_field_values v ON v.field_id=f.id JOIN {table} e ON e.id=v.entity_id
             WHERE f.entity_type=?1 AND dup_inn_field(f.name)=1 AND dup_inn(v.value)<>'' AND e.deleted_at IS NULL"
        ),
        [kind],
    )?;
    Ok(())
}
