use super::*;
use rusqlite::OptionalExtension;
use std::collections::HashSet;

// Параметры отчёта в Node проходят Number, а не строгую проверку типа JSON.
fn integer(value: &Value) -> Option<i64> {
    let n = match value {
        Value::Number(n) => n.as_f64()?,
        Value::Bool(v) => return Some(i64::from(*v)),
        Value::Null => return Some(0),
        Value::String(s) if s.trim_matches(space).is_empty() => return Some(0),
        Value::String(s) => crate::query::number(s)?,
        Value::Array(a) if a.is_empty() => return Some(0),
        Value::Array(a) if a.len() == 1 && !a[0].is_boolean() => return integer(&a[0]),
        _ => return None,
    };
    (n.fract() == 0. && n.abs() < 9_007_199_254_740_992.).then_some(n as i64)
}

fn time(value: &Value) -> Option<&str> {
    let s = value.as_str()?;
    match s.as_bytes() {
        [b'0'..=b'2', b'0'..=b'9', b':', b'0'..=b'5', b'0'..=b'9'] if s < "24:00" => Some(s),
        _ => None,
    }
}

pub(super) fn put(db: &Connection, b: &Value) -> Result<JsonResponse> {
    let mut days = vec![];
    if let Some(list) = b["work_days"].as_array() {
        for day in list.iter().filter_map(integer) {
            if (0..=6).contains(&day) && !days.contains(&day) {
                days.push(day)
            }
        }
    } else {
        days.extend(1..=5)
    }
    let start = time(&b["work_start"]);
    let end = time(&b["work_end"]);
    if start.is_none() || start >= end || days.is_empty() {
        return Ok(error(400, "Проверьте рабочее время"));
    }
    let Some(abandon) = integer(&b["abandon_days"]).filter(|n| (1..=90).contains(n)) else {
        return Ok(error(400, "Брошенный лид: от 1 до 90 дней"));
    };
    let mut settings =
        json!({"work_days":days,"work_start":start,"work_end":end,"abandon_days":abandon});
    if let Some(users) = b.get("service_users") {
        let Some(list) = users.as_array().filter(|a| a.len() <= 1000) else {
            return Ok(error(400, "Проверьте служебные учётки"));
        };
        let mut query = db.prepare_cached("SELECT 1 FROM users WHERE id=?")?;
        let mut valid = indexmap::IndexSet::new();
        for user in list.iter().filter_map(integer) {
            if user > 0 && query.exists([user])? {
                valid.insert(user);
            }
        }
        settings["service_users"] = json!(valid.into_iter().collect::<Vec<_>>());
    } else if let Some(saved) = db
        .query_row(
            "SELECT value FROM app_settings WHERE key='report_settings'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        && let Ok(old) = serde_json::from_str::<Value>(&saved)
        && old["service_users"].is_array()
    {
        settings["service_users"] = old["service_users"].clone();
    }
    save(db, "report_settings", &stringify(settings))?;
    let roles = &b["roles"];
    if let Some(pid) = integer(&b["pipeline_id"]).filter(|&n| n > 0)
        && (roles.is_object() || roles.is_array())
        && db
            .prepare_cached("SELECT 1 FROM pipelines WHERE id=?")?
            .exists([pid])?
    {
        return replace_roles(db, pid, roles);
    }
    Ok(ok(json!({"ok":true})))
}

fn replace_roles(db: &Connection, pid: i64, roles: &Value) -> Result<JsonResponse> {
    let stages = db
        .prepare_cached("SELECT id FROM stages WHERE pipeline_id=?")?
        .query_map([pid], |r| r.get::<_, i64>(0))?
        .collect::<Result<HashSet<_>>>()?;
    let entries = roles
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((crate::query::positive(k)?, v)))
        .chain(
            roles
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(i, v)| (i as i64, v)),
        );
    let mut selected = std::collections::HashMap::new();
    for (stage, v) in entries {
        if let Some(role @ ("first_touch" | "ping" | "replied" | "proposal" | "meeting")) =
            v.as_str()
            && stages.contains(&stage)
            && selected.insert(stage, role).is_some()
        {
            // "1" и "01" — один ключ SQLite. В Node транзакция ролей откатится,
            // а отдельная запись настроек перед ней уже зафиксирована.
            return Ok(error(500, "Ошибка сервера"));
        }
    }
    db.execute("DELETE FROM report_stage_roles WHERE stage_id IN (SELECT id FROM stages WHERE pipeline_id=?)",[pid])?;
    let mut insert =
        db.prepare_cached("INSERT INTO report_stage_roles(stage_id,role) VALUES(?,?)")?;
    for (stage, role) in selected {
        insert.execute(params![stage, role])?;
    }
    Ok(ok(json!({"ok":true})))
}

/// Роль этапа по названию для воронки без разметки. Тем же правилом размечают и сами отчёты.
pub fn guess_role(name: &str, kind: &str) -> &'static str {
    let n = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
    // \bping: перед словом не буква, цифра или _ (граница слова ASCII в JavaScript).
    let ping = || {
        n.match_indices("ping").any(|(i, _)| {
            i == 0 || !matches!(n.as_bytes()[i - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_')
        })
    };
    if kind != "active" || has(&["не интерес", "отказ", "уточнит", "найти"])
    {
        ""
    } else if has(&["пинг", "напомн", "follow"]) || ping() {
        "ping"
    } else if has(&[
        "написал",
        "взяли в работу",
        "первое касание",
        "связал",
        "холод",
        "тепл",
        "тёпл",
    ]) {
        "first_touch"
    } else if has(&["интерес", "ответил", "потребност", "квалиф"]) {
        "replied"
    } else if has(&["кп", "предложени"]) {
        "proposal"
    } else if has(&["встреч", "созвон", "демо"]) {
        "meeting"
    } else {
        ""
    }
}

/// Служебная учётка по почте или имени, пока настройку не сохраняли.
pub fn service_guess(name: &str, email: &str) -> bool {
    let prefix = email
        .split(['@', '.', '_', '+', '-'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    name.eq_ignore_ascii_case("claude")
        || matches!(
            prefix.as_str(),
            "claude" | "bot" | "robot" | "import" | "integration" | "api"
        )
}

/// GET /api/reports/settings: настройка отчётов, роли этапов воронки и её этапы.
pub(crate) fn view(db: &Connection, p: &Policy<'_>, pid: i64) -> Result<JsonResponse> {
    use crate::access::{Record, Trash};
    if pid == 0 || !p.visible(Record::Pipeline, pid, Trash::Live)? {
        return Ok(error(404, "Воронка не найдена"));
    }
    let stages = db
        .prepare_cached(
            "SELECT id,name,kind,sort_order FROM stages WHERE pipeline_id=? ORDER BY sort_order,id",
        )?
        .query_map([pid], crate::response::object)?
        .collect::<Result<Vec<_>>>()?;
    // У объекта JavaScript ключи-числа идут по возрастанию.
    let stored = db
        .prepare_cached("SELECT r.stage_id,r.role FROM report_stage_roles r JOIN stages s ON s.id=r.stage_id WHERE s.pipeline_id=?")?
        .query_map([pid], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<std::collections::BTreeMap<_, _>>>()?;
    let roles = if stored.is_empty() {
        stages
            .iter()
            .filter_map(|s| {
                let role = guess_role(s["name"].as_str()?, s["kind"].as_str()?);
                (!role.is_empty()).then(|| (s["id"].as_i64().unwrap_or_default(), role.to_owned()))
            })
            .collect()
    } else {
        stored.clone()
    };
    let roles = roles
        .into_iter()
        .map(|(id, role)| (id.to_string(), Value::String(role)))
        .collect::<serde_json::Map<_, _>>();
    // readSettings: значения по умолчанию, поверх — сохранённые (только объект).
    let mut settings = json!({"work_days": [1, 2, 3, 4, 5], "work_start": "10:00", "work_end": "19:00", "abandon_days": 7});
    let saved = db
        .query_row(
            "SELECT value FROM app_settings WHERE key='report_settings'",
            [],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    if let Some(Value::Object(saved)) = saved {
        for (k, v) in saved {
            settings[k] = v;
        }
    }
    settings["service_users"] = service_users(db, &settings["service_users"])?;
    let users = if p.can(crate::access::catalog::SETTINGS_PIPELINES) {
        db.prepare_cached("SELECT id,name,email FROM users ORDER BY name,id")?
            .query_map([], crate::response::object)?
            .collect::<Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    Ok(ok(json!({
        "settings": settings,
        "users": users,
        "stored": !stored.is_empty(),
        "roles": roles,
        "stages": stages,
    })))
}

// serviceUsers: сохранённый список (Number, без нулей и NaN, без повторов)
// или угаданные по почте и имени в порядке строк таблицы.
fn service_users(db: &Connection, saved: &Value) -> Result<Value> {
    if let Some(list) = saved.as_array() {
        let mut seen = Vec::<f64>::new();
        for n in list.iter().map(crate::records::values::number) {
            if n != 0. && !n.is_nan() && !seen.contains(&n) {
                seen.push(n);
            }
        }
        return Ok(json!(
            seen.into_iter()
                .map(|n| if n.fract() == 0. && n.abs() < 9e15 {
                    json!(n as i64)
                } else {
                    json!(n)
                })
                .collect::<Vec<_>>()
        ));
    }
    let mut ids = Vec::new();
    let mut stmt = db.prepare_cached("SELECT id,name,email FROM users")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let name: Option<String> = row.get(1)?;
        let email: Option<String> = row.get(2)?;
        if service_guess(
            name.as_deref().unwrap_or_default(),
            email.as_deref().unwrap_or_default(),
        ) {
            ids.push(row.get::<_, i64>(0)?);
        }
    }
    Ok(json!(ids))
}

#[test]
fn roles_like_node() {
    for (args, expected) in crate::node_answers::of("guessRoles") {
        for stage in args[0].as_array().unwrap() {
            let role = guess_role(
                stage["name"].as_str().unwrap(),
                stage["kind"].as_str().unwrap(),
            );
            let known = expected[stage["id"].to_string()].as_str().unwrap_or("");
            assert_eq!(role, known, "{stage}");
        }
    }
}
