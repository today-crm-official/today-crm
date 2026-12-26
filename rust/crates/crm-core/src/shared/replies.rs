//! Правила автоответа. Кэша у правил нет:
//! отправитель читает таблицу при каждом входящем, поэтому сигнал после записи не нужен.
use super::*;
use crate::response::object;
use regex::Regex;
use rusqlite::OptionalExtension;
use std::sync::LazyLock;

const MAX_TEXT: usize = 4096;
const FIELDS: &str = "id,integration_id,kind,keywords_json,text,enabled,sort_order";

fn invalid() -> JsonResponse {
    error(
        400,
        "Проверьте аккаунт, условие, текст и порядок автоответа",
    )
}
fn missing() -> JsonResponse {
    error(404, "Правило не найдено")
}

// Number.isSafeInteger для числа JSON: 5.0 тоже целое.
fn safe_integer(v: &Value) -> Option<i64> {
    let x = v.as_f64()?;
    (v.is_number() && x.fract() == 0.0 && x.abs() <= 9_007_199_254_740_991.0).then_some(x as i64)
}

// words() не пуст, если есть буква, метка, цифра или подчёркивание.
fn has_word(k: &str) -> bool {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{L}\p{M}\p{N}_]").unwrap());
    WORD.is_match(k)
}

struct Rule {
    integration_id: Option<i64>,
    kind: String,
    keywords_json: String,
    text: String,
    enabled: bool,
    sort_order: i64,
}

// rule(body): значения по умолчанию подставляются только вместо отсутствующих полей, не вместо null.
fn rule(db: &Connection, body: &serde_json::Map<String, Value>) -> Result<Option<Rule>> {
    let get = |k: &str| body.get(k);
    let Some(text) = get("text")
        .and_then(Value::as_str)
        .map(|s| s.trim_matches(space))
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let enabled = match get("enabled") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Ok(None),
    };
    let sort_order = match get("sort_order") {
        None => 0,
        Some(v) => match safe_integer(v) {
            Some(n) if n >= 0 => n,
            _ => return Ok(None),
        },
    };
    if text.encode_utf16().count() > MAX_TEXT {
        return Ok(None);
    }
    let integration_id = match get("integration_id") {
        None | Some(Value::Null) => None,
        Some(v) => match safe_integer(v) {
            Some(id)
                if id > 0
                    && db
                        .prepare_cached(
                            "SELECT 1 FROM integration_links WHERE id=? AND kind='messaging'",
                        )?
                        .exists([id])? =>
            {
                Some(id)
            }
            _ => return Ok(None),
        },
    };
    let Some(kind) = get("kind")
        .and_then(Value::as_str)
        .filter(|k| matches!(*k, "first" | "keywords"))
    else {
        return Ok(None);
    };
    let empty = vec![];
    let keywords = match get("keywords") {
        None => &empty,
        Some(Value::Array(list)) => list,
        Some(_) => return Ok(None),
    };
    if keywords.len() > 50
        || (kind == "keywords") == keywords.is_empty()
        || keywords.iter().any(|k| {
            !k.as_str()
                .is_some_and(|k| k.encode_utf16().count() <= 120 && has_word(k))
        })
    {
        return Ok(None);
    }
    let trimmed: Vec<Value> = keywords
        .iter()
        .filter_map(Value::as_str)
        .map(|k| Value::from(k.trim_matches(space)))
        .collect();
    Ok(Some(Rule {
        integration_id,
        kind: kind.into(),
        keywords_json: stringify(Value::Array(trimmed)),
        text: text.into(),
        enabled,
        sort_order,
    }))
}

// view(): поля в порядке выборки без keywords_json и enabled, затем enabled и keywords.
fn view(id: i64, r: &Rule) -> Value {
    json!({
        "id": id,
        "integration_id": r.integration_id,
        "kind": r.kind,
        "text": r.text,
        "sort_order": r.sort_order,
        "enabled": r.enabled,
        "keywords": serde_json::from_str::<Value>(&r.keywords_json).unwrap_or_default(),
    })
}

pub(super) fn create(db: &Connection, b: &Value) -> Result<JsonResponse> {
    // rule(req.body ?? {}): тело не объект — полей нет.
    let empty = serde_json::Map::new();
    let body = b.as_object().unwrap_or(&empty);
    let Some(r) = rule(db, body)? else {
        return Ok(invalid());
    };
    db.execute(
        "INSERT INTO autoreply_rules(integration_id,kind,keywords_json,text,enabled,sort_order)
         VALUES (?,?,?,?,?,?)",
        params![
            r.integration_id,
            r.kind,
            r.keywords_json,
            r.text,
            r.enabled as i64,
            r.sort_order
        ],
    )?;
    Ok(created(view(db.last_insert_rowid(), &r)))
}

pub(super) fn update(db: &Connection, id: i64, b: &Value) -> Result<JsonResponse> {
    let Some(old) = db
        .query_row(
            &format!("SELECT {FIELDS} FROM autoreply_rules WHERE id=?"),
            [id],
            object,
        )
        .optional()?
    else {
        return Ok(missing());
    };
    // { ...view(old), ...req.body }: сохранённые поля, поверх них присланные.
    let mut merged = serde_json::Map::new();
    for key in ["id", "integration_id", "kind", "text", "sort_order"] {
        merged.insert(key.into(), old[key].clone());
    }
    merged.insert("enabled".into(), (old["enabled"] != 0).into());
    let keywords = old["keywords_json"]
        .as_str()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or(Value::Null);
    merged.insert("keywords".into(), keywords);
    if let Some(body) = b.as_object() {
        for (k, v) in body {
            merged.insert(k.clone(), v.clone());
        }
    }
    let Some(r) = rule(db, &merged)? else {
        return Ok(invalid());
    };
    db.execute(
        "UPDATE autoreply_rules SET integration_id=?,kind=?,keywords_json=?,text=?,enabled=?,sort_order=?
         WHERE id=?",
        params![r.integration_id, r.kind, r.keywords_json, r.text, r.enabled as i64, r.sort_order, id],
    )?;
    Ok(ok(view(id, &r)))
}

pub(super) fn delete(db: &Connection, id: i64) -> Result<JsonResponse> {
    if db.execute("DELETE FROM autoreply_rules WHERE id=?", [id])? == 0 {
        return Ok(missing());
    }
    Ok(ok(json!({"ok":true})))
}
