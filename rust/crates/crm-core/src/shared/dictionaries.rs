//! Справочники настроек воронок: причины отказа, группы воронок и сквозной порядок меню.
use super::*;
use crate::{boot::Read, records::values, response::object};
use rusqlite::OptionalExtension;

const NO_REASON: &str = "Без причины";

// Название причины: строка, пробелы по краям, не длиннее 120 единиц UTF-16.
fn reason_name(v: &Value) -> Option<String> {
    let name = values::value(v, 120);
    (!name.is_empty() && name != NO_REASON && !name.contains('\n')).then_some(name)
}

// toLocaleLowerCase('ru-RU') в Node: сравнение без учёта регистра в справочнике.
fn taken(db: &Connection, name: &str, except: i64) -> Result<bool> {
    let key = crate::sql::search::lower(name);
    let mut stmt = db.prepare_cached("SELECT name FROM loss_reasons WHERE id<>?")?;
    let names = stmt
        .query_map([except], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>>>()?;
    Ok(names.iter().any(|n| crate::sql::search::lower(n) == key))
}

// lossReasonRows(true): тот же ответ, что у GET /api/loss-reasons для настройщика.
fn reason_rows(db: &Connection, p: &Policy<'_>) -> Result<Vec<Value>> {
    let list = boot::read(db, p, &Read::LossReasons, &Query::default())?;
    Ok(serde_json::from_str(&list.body).unwrap_or_default())
}

pub(super) fn create_reason(db: &Connection, b: &Value) -> Result<JsonResponse> {
    // Без разобранного тела Node падает на чтении req.body.name.
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let Some(name) = reason_name(&b["name"]) else {
        return Ok(error(400, "Введите причину отказа"));
    };
    if taken(db, &name, 0)? {
        return Ok(error(409, "Такая причина уже есть"));
    }
    // (MAX(position) || 0) + 1: пустой справочник и позиция 0 дают 1.
    let top: Option<f64> =
        db.query_row("SELECT MAX(position) FROM loss_reasons", [], |r| r.get(0))?;
    let position = top.filter(|t| *t != 0.0).unwrap_or(0.0) + 1.0;
    db.execute(
        "INSERT INTO loss_reasons (name,position) VALUES (?,?)",
        params![name, position],
    )?;
    let mut row = db.query_row(
        "SELECT id,name,position,hidden FROM loss_reasons WHERE id=?",
        [db.last_insert_rowid()],
        object,
    )?;
    row["deals"] = 0.into();
    Ok(created(row))
}

pub(super) fn update_reason(
    db: &Connection,
    p: &Policy<'_>,
    id: Option<i64>,
    b: &Value,
) -> Result<JsonResponse> {
    let old: Option<String> = match id {
        Some(id) => db
            .query_row("SELECT name FROM loss_reasons WHERE id=?", [id], |r| {
                r.get(0)
            })
            .optional()?,
        None => None,
    };
    let (Some(id), Some(old)) = (id, old) else {
        return Ok(error(404, "Причина не найдена"));
    };
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let name = match b.get("name") {
        Some(v) => match reason_name(v) {
            Some(name) => Some(name),
            None => return Ok(error(400, "Введите причину отказа")),
        },
        None => None,
    };
    if let Some(name) = &name
        && taken(db, name, id)?
    {
        return Ok(error(409, "Такая причина уже есть"));
    }
    let mut changed = 0;
    if let Some(name) = &name {
        db.execute(
            "UPDATE loss_reasons SET name=? WHERE id=?",
            params![name, id],
        )?;
        // Дата изменения сделок не меняется. Тот же отбор, что в Node, тот же порядок событий.
        if b["rename_deals"] != false && *name != old {
            let deals = db
                .prepare("SELECT id FROM deals WHERE loss_reason=? COLLATE NOCASE")?
                .query_map([&old], |r| r.get::<_, i64>(0))?
                .collect::<Result<Vec<_>>>()?;
            let message = format!("Причина отказа переименована: {old} → {name}");
            for deal in deals {
                db.prepare_cached("UPDATE deals SET loss_reason=? WHERE id=?")?
                    .execute(params![name, deal])?;
                db.prepare_cached(
                    "INSERT INTO activity (deal_id,user_id,event,via) VALUES (?,?,?,?)",
                )?
                .execute(params![deal, p.me(), message, p.via()])?;
                changed += 1;
            }
        }
    }
    if let Some(hidden) = b.get("hidden") {
        db.execute(
            "UPDATE loss_reasons SET hidden=? WHERE id=?",
            params![truthy(hidden) as i64, id],
        )?;
    }
    let reason = reason_rows(db, p)?
        .into_iter()
        .find(|r| r["id"] == id)
        .unwrap_or(Value::Null);
    Ok(ok(json!({"reason":reason,"changed":changed})))
}

pub(super) fn order_reasons(db: &Connection, p: &Policy<'_>, b: &Value) -> Result<JsonResponse> {
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let ids: Vec<Option<i64>> = b["ids"]
        .as_array()
        .map(|a| a.iter().map(values::int).collect())
        .unwrap_or_default();
    let all = db
        .prepare("SELECT id FROM loss_reasons")?
        .query_map([], |r| r.get::<_, i64>(0))?
        .collect::<Result<Vec<_>>>()?;
    let mut seen = std::collections::HashSet::new();
    if ids.len() != all.len()
        || ids.iter().any(|id| !id.is_some_and(|id| all.contains(&id)))
        || !ids.iter().all(|id| seen.insert(*id))
    {
        return Ok(error(400, "Неверный порядок причин"));
    }
    for (index, id) in ids.iter().enumerate() {
        db.prepare_cached("UPDATE loss_reasons SET position=? WHERE id=?")?
            .execute(params![(index + 1) as f64, id])?;
    }
    Ok(ok(reason_rows(db, p)?))
}

pub(super) fn delete_reason(db: &Connection, id: Option<i64>) -> Result<JsonResponse> {
    let name: Option<String> = match id {
        Some(id) => db
            .query_row("SELECT name FROM loss_reasons WHERE id=?", [id], |r| {
                r.get(0)
            })
            .optional()?,
        None => None,
    };
    let Some(name) = name else {
        return Ok(error(404, "Причина не найдена"));
    };
    if db
        .prepare("SELECT 1 FROM deals WHERE loss_reason=? COLLATE NOCASE LIMIT 1")?
        .exists([&name])?
    {
        return Ok(error(409, "Причина уже стоит в сделках — её можно скрыть"));
    }
    db.execute("DELETE FROM loss_reasons WHERE id=?", [id])?;
    Ok(ok(json!({"ok":true})))
}

// Истинность значения в JavaScript.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

// Обязательное название: строка, после обрезки пробелов от 1 до 120 единиц UTF-16.
fn group_name(v: &Value) -> Option<&str> {
    let s = v.as_str()?.trim_matches(space);
    (!s.is_empty() && s.encode_utf16().count() <= 120).then_some(s)
}

fn group_row(db: &Connection, id: i64) -> Result<Value> {
    db.query_row("SELECT * FROM pipeline_groups WHERE id=?", [id], object)
}

fn group_exists(db: &Connection, id: Option<i64>) -> Result<Option<i64>> {
    let Some(id) = id else { return Ok(None) };
    Ok(db
        .prepare_cached("SELECT 1 FROM pipeline_groups WHERE id=?")?
        .exists([id])?
        .then_some(id))
}

pub(super) fn create_group(db: &Connection, b: &Value) -> Result<JsonResponse> {
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let Some(name) = group_name(&b["name"]) else {
        return Ok(error(400, "Укажите название группы"));
    };
    db.execute(
        "INSERT INTO pipeline_groups (name,sort_order) VALUES (?,?)",
        params![name, 1_000_000_000],
    )?;
    let id = db.last_insert_rowid();
    order::renumber(db)?;
    Ok(created(group_row(db, id)?))
}

pub(super) fn update_group(db: &Connection, id: Option<i64>, b: &Value) -> Result<JsonResponse> {
    let Some(id) = group_exists(db, id)? else {
        return Ok(error(404, "Группа не найдена"));
    };
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let Some(name) = group_name(&b["name"]) else {
        return Ok(error(400, "Укажите название группы"));
    };
    db.execute(
        "UPDATE pipeline_groups SET name=? WHERE id=?",
        params![name, id],
    )?;
    Ok(ok(group_row(db, id)?))
}

pub(super) fn delete_group(db: &Connection, id: Option<i64>) -> Result<JsonResponse> {
    let Some(id) = group_exists(db, id)? else {
        return Ok(error(404, "Группа не найдена"));
    };
    db.execute("UPDATE pipelines SET group_id=NULL WHERE group_id=?", [id])?;
    db.execute("DELETE FROM pipeline_groups WHERE id=?", [id])?;
    order::renumber(db)?;
    Ok(ok(json!({"ok":true})))
}

pub(super) fn pipeline_order(db: &Connection, b: &Value) -> Result<JsonResponse> {
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    Ok(match order::apply(db, &b["items"])? {
        None => ok(json!({"ok":true})),
        Some((status, text)) => error(status, text),
    })
}

// Порядок полей сделки: общий список ключей и места своих полей сделки по нему.
pub(super) fn deal_field_order(db: &Connection, b: &Value) -> Result<JsonResponse> {
    if b.is_null() {
        return Ok(error(500, "Ошибка сервера"));
    }
    let keys = &b["keys"];
    if !boot::valid_keys(db, keys, false)? {
        return Ok(error(400, "Неверный порядок полей"));
    }
    save(db, "deal_field_order", &stringify(keys))?;
    let fields = keys
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|k| k.as_str()?.strip_prefix("field:")?.parse::<i64>().ok());
    for (i, id) in fields.enumerate() {
        db.prepare_cached(
            "UPDATE custom_fields SET sort_order=? WHERE id=? AND entity_type='deal'",
        )?
        .execute(params![(i + 1) as i64, id])?;
    }
    Ok(ok(keys.clone()))
}

pub(crate) fn renumber(db: &Connection) -> Result<()> {
    order::renumber(db)
}

mod order {
    //! Сквозной порядок воронок и групп.
    use super::*;

    struct Pipeline {
        id: i64,
        order: f64,
        group: Option<i64>,
        archived: bool,
    }
    struct Loaded {
        active: Vec<Pipeline>,
        archived: Vec<i64>,
        groups: Vec<(i64, f64)>,
    }

    // byOrder: sort_order, затем номер.
    fn by_order(a: &Pipeline, b: &Pipeline) -> std::cmp::Ordering {
        a.order.total_cmp(&b.order).then(a.id.cmp(&b.id))
    }

    fn load(db: &Connection) -> Result<Loaded> {
        let all = db
            .prepare("SELECT id,sort_order,group_id,archived_at FROM pipelines")?
            .query_map([], |r| {
                Ok(Pipeline {
                    id: r.get(0)?,
                    order: r.get::<_, Option<f64>>(1)?.unwrap_or(0.0),
                    group: r.get(2)?,
                    // !archived_at: пустая строка и ноль в JavaScript тоже ложь.
                    archived: match r.get_ref(3)? {
                        rusqlite::types::ValueRef::Null => false,
                        rusqlite::types::ValueRef::Integer(n) => n != 0,
                        rusqlite::types::ValueRef::Real(n) => n != 0.0 && !n.is_nan(),
                        rusqlite::types::ValueRef::Text(s) => !s.is_empty(),
                        rusqlite::types::ValueRef::Blob(_) => true,
                    },
                })
            })?
            .collect::<Result<Vec<_>>>()?;
        let groups = db
            .prepare("SELECT id,sort_order FROM pipeline_groups")?
            .query_map([], |r| {
                Ok((r.get(0)?, r.get::<_, Option<f64>>(1)?.unwrap_or(0.0)))
            })?
            .collect::<Result<Vec<_>>>()?;
        let (archived, active): (Vec<_>, Vec<_>) = all.into_iter().partition(|p| p.archived);
        let mut archived = archived;
        archived.sort_by(by_order);
        Ok(Loaded {
            active,
            archived: archived.iter().map(|p| p.id).collect(),
            groups,
        })
    }

    enum Top {
        Pipeline(i64),
        Group(i64),
    }

    fn write(
        db: &Connection,
        top: &[Top],
        members: impl Fn(i64) -> Vec<i64>,
        archived: &[i64],
    ) -> Result<()> {
        let mut n: i64 = 0;
        for item in top {
            match item {
                Top::Pipeline(id) => {
                    db.prepare_cached("UPDATE pipelines SET sort_order=?, group_id=? WHERE id=?")?
                        .execute(params![n, Option::<i64>::None, id])?;
                    n += 1;
                }
                Top::Group(group) => {
                    db.prepare_cached("UPDATE pipeline_groups SET sort_order=? WHERE id=?")?
                        .execute(params![n, group])?;
                    let list = members(*group);
                    if list.is_empty() {
                        n += 1;
                    }
                    for id in list {
                        db.prepare_cached(
                            "UPDATE pipelines SET sort_order=?, group_id=? WHERE id=?",
                        )?
                        .execute(params![n, group, id])?;
                        n += 1;
                    }
                }
            }
        }
        for id in archived {
            db.prepare_cached("UPDATE pipelines SET sort_order=? WHERE id=?")?
                .execute(params![n, id])?;
            n += 1;
        }
        Ok(())
    }

    pub(super) fn renumber(db: &Connection) -> Result<()> {
        let Loaded {
            active,
            archived,
            groups,
        } = load(db)?;
        let ids: std::collections::HashSet<i64> = groups.iter().map(|g| g.0).collect();
        // key, kind, id: группа раньше воронки с тем же номером.
        let mut top: Vec<(f64, u8, i64)> = groups.iter().map(|g| (g.1, 0, g.0)).collect();
        top.extend(
            active
                .iter()
                .filter(|p| !p.group.is_some_and(|g| ids.contains(&g)))
                .map(|p| (p.order, 1, p.id)),
        );
        top.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        let top: Vec<Top> = top
            .into_iter()
            .map(|(_, kind, id)| {
                if kind == 0 {
                    Top::Group(id)
                } else {
                    Top::Pipeline(id)
                }
            })
            .collect();
        let members = |group: i64| {
            let mut list: Vec<&Pipeline> =
                active.iter().filter(|p| p.group == Some(group)).collect();
            list.sort_by(|a, b| by_order(a, b));
            list.iter().map(|p| p.id).collect()
        };
        write(db, &top, members, &archived)
    }

    // Number.isInteger и сравнение === у чисел JSON: 5.0 и 5 — одно и то же.
    fn integer(v: &Value) -> Option<f64> {
        let x = v.as_f64()?;
        (x.is_finite() && x.fract() == 0.0).then_some(x)
    }

    pub(super) fn apply(db: &Connection, items: &Value) -> Result<Option<(u16, &'static str)>> {
        let invalid = Some((400, "Укажите все рабочие воронки и группы без повторов"));
        let Some(items) = items.as_array() else {
            return Ok(invalid);
        };
        let Loaded {
            active,
            archived,
            groups,
        } = load(db)?;
        let (mut pipelines, mut seen_groups) = (Vec::new(), Vec::new());
        let mut top = Vec::new();
        let mut lists: Vec<(f64, Vec<Value>)> = Vec::new();
        for item in items {
            // typeof item === 'object' и не null: массив тоже объект, но без нужных полей.
            if !(item.is_object() || item.is_array()) {
                return Ok(invalid);
            }
            let group = &item["group"];
            if !group.is_null() {
                let (Some(g), Some(list)) = (integer(group), item["pipelines"].as_array()) else {
                    return Ok(invalid);
                };
                seen_groups.push(Value::from(g));
                pipelines.extend(list.iter().cloned());
                // Map.set: повтор той же группы заменяет список, а место берётся у первой записи.
                match lists.iter_mut().find(|(k, _)| *k == g) {
                    Some(entry) => entry.1 = list.clone(),
                    None => lists.push((g, list.clone())),
                }
                top.push(Top::Group(g as i64));
            } else if let Some(p) = integer(&item["pipeline"]) {
                pipelines.push(Value::from(p));
                top.push(Top::Pipeline(p as i64));
            } else {
                return Ok(invalid);
            }
        }
        let same = |seen: &[Value], actual: Vec<f64>| {
            let nums: Vec<Option<f64>> = seen.iter().map(|v| v.as_f64()).collect();
            let mut distinct: Vec<String> = seen.iter().map(key).collect();
            distinct.sort();
            distinct.dedup();
            seen.len() == actual.len()
                && distinct.len() == seen.len()
                && nums
                    .iter()
                    .zip(seen)
                    .all(|(n, v)| v.is_number() && n.is_some_and(|n| actual.contains(&n)))
        };
        if !same(&pipelines, active.iter().map(|p| p.id as f64).collect())
            || !same(&seen_groups, groups.iter().map(|g| g.0 as f64).collect())
        {
            return Ok(Some((
                409,
                "Список воронок изменился: меню обновлено, перетащите ещё раз",
            )));
        }
        let members = |group: i64| -> Vec<i64> {
            lists
                .iter()
                .find(|(k, _)| *k == group as f64)
                .map(|(_, list)| {
                    list.iter()
                        .filter_map(|v| v.as_f64())
                        .map(|v| v as i64)
                        .collect()
                })
                .unwrap_or_default()
        };
        write(db, &top, members, &archived)?;
        Ok(None)
    }

    // Ключ Set по SameValueZero для значений JSON: числа по величине, остальное по виду.
    fn key(v: &Value) -> String {
        match v.as_f64() {
            Some(n) if v.is_number() => format!("n{n}"),
            _ => format!("v{v}"),
        }
    }
}
