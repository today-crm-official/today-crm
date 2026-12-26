//! Обновление сделок по строкам таблицы. Только
//! видимое по допуску: номер чужой сделки даёт ту же ошибку, что несуществующий. Сделка
//! на нужном этапе не двигается, тег не повторяется, у контакта заполняется только пустое.
use super::{
    Fail, Input, NO_DETAILS, Outcome, R, Report, Row,
    lookup::{Found, Lookup},
    new_deals::{find_pipeline, no_pipeline, pairs, pipelines, strings},
    ops::Ops,
    query, read_only_field, require_columns, row_list,
    sheet::{cell, clean, cut, format_phone, is_empty, lower, match_key, slice, utf16},
    stop,
};
use crate::records::values::js;
use rusqlite::{OptionalExtension, ToSql};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

const MAX_NUMBERS: usize = 50;

#[derive(Default)]
struct Summary {
    rows: usize,
    found: i64,
    moved: i64,
    same: i64,
    closed: i64,
    tagged: i64,
    stages: Vec<Value>,
    contacts: i64,
    filled: i64,
    kept: i64,
    lost_rows: i64,
    numbers: Vec<i64>,
}

impl Summary {
    fn value(self) -> Value {
        json!({
            "строк": self.rows,
            "сделок найдено": self.found,
            "переведено": self.moved,
            "уже на этапе": self.same,
            "закрытые пропущены": self.closed,
            "тег поставлен": self.tagged,
            "этапы созданы": self.stages,
            "контактов создано": self.contacts,
            "полей контакта дописано": self.filled,
            "полей уже было": self.kept,
            "строк без сделок": self.lost_rows,
            "строки без сделок": self.numbers,
        })
    }
}

pub(super) fn run(input: &Input<'_>) -> Result<Outcome, Fail> {
    let mut report = Report::default();
    let mut summary = Summary {
        rows: input.rows.len(),
        ..Summary::default()
    };
    match setup(input, &mut report, &mut summary) {
        Err(Fail::Sheet(e)) => report.problem(e.row, &e.text),
        Err(e) => return Err(e),
        Ok(()) => {}
    }
    Ok(report.done(summary.value()))
}

fn id(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_i64)
}

// Целевые этапы воронок поиска: найденный или новый после указанного.
fn targets(
    input: &Input<'_>,
    ops: &mut Ops<'_>,
    summary: &mut Summary,
    visible: &[(i64, String)],
    unique: &[(i64, String)],
) -> R<Vec<(i64, i64)>> {
    let db = input.db;
    let Some(stage) = input.settings["stage"].as_str() else {
        return Ok(vec![]);
    };
    let wanted = lower(&clean(stage));
    let mut out = vec![];
    for (pid, name) in unique {
        let found: Option<i64> = db
            .query_row(
                "SELECT id FROM stages WHERE pipeline_id=? AND ru_lower(name)=? ORDER BY id LIMIT 1",
                (pid, &wanted),
                |r| r.get(0),
            )
            .optional()?;
        if let Some(sid) = found {
            out.push((*pid, sid));
            continue;
        }
        let Some(after) = input.settings["create_stage_after"].as_str() else {
            return stop(format!(
                "В воронке «{name}» нет этапа «{stage}»; создать его можно с настройкой create_stage_after"
            ));
        };
        if !input.grant.pipelines_admin {
            return stop(format!(
                "В воронке «{name}» нет этапа «{stage}», а создавать этапы может только сотрудник с правом настраивать воронки"
            ));
        }
        let anchor: Option<(i64, Option<String>)> = db
            .query_row(
                "SELECT sort_order,color FROM stages WHERE pipeline_id=? AND ru_lower(name)=? ORDER BY id LIMIT 1",
                (pid, lower(&clean(after))),
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((order, near)) = anchor else {
            return stop(format!(
                "В воронке «{name}» нет этапа «{after}», после которого ставить «{stage}»"
            ));
        };
        // Цвет — как у этапа с тем же названием в другой видимой воронке.
        let ids = crate::response::stringify(visible.iter().map(|p| p.0).collect::<Vec<_>>());
        let same: Option<Option<String>> = db
            .query_row(
                "SELECT color FROM stages WHERE ru_lower(name)=? AND pipeline_id IN (SELECT value FROM json_each(?)) ORDER BY id LIMIT 1",
                (&wanted, ids),
                |r| r.get(0),
            )
            .optional()?;
        let color = [same.flatten(), near]
            .into_iter()
            .flatten()
            .find(|c| !c.is_empty())
            .unwrap_or_else(|| "#cbd9ee".into());
        let sid = ops.add_stage_after(*pid, &clean(stage), order, &color)?;
        out.push((*pid, sid));
        summary
            .stages
            .push(json!({"воронка": name, "этап": clean(stage)}));
    }
    Ok(out)
}

// Видимые сделки контактов всей пачки: два запроса по индексам без условия видимости,
// потом видимость одним запросом. Условие на каждую строку стоило минут на 10 000 строк.
fn contact_deals(
    input: &Input<'_>,
    contacts: &Found,
    pipes: &str,
) -> R<HashMap<i64, BTreeMap<i64, i64>>> {
    let mut out: HashMap<i64, BTreeMap<i64, i64>> = HashMap::new();
    let ids: HashSet<i64> = contacts.values().flatten().copied().collect();
    if ids.is_empty() {
        return Ok(out);
    }
    let ids = crate::response::stringify(ids);
    let args: [(&str, &dyn ToSql); 2] = [("@contacts", &ids), ("@pipelines", &pipes)];
    let mut found: Vec<(i64, i64, i64)> = vec![];
    for sql in [
        "SELECT d.id,d.contact_id cid,s.pipeline_id pid FROM deals d JOIN stages s ON s.id=d.stage_id WHERE d.contact_id IN (SELECT value FROM json_each(@contacts)) AND d.deleted_at IS NULL AND s.pipeline_id IN (SELECT value FROM json_each(@pipelines))",
        "SELECT d.id,dc.contact_id cid,s.pipeline_id pid FROM deal_contacts dc JOIN deals d ON d.id=dc.deal_id JOIN stages s ON s.id=d.stage_id WHERE dc.contact_id IN (SELECT value FROM json_each(@contacts)) AND d.deleted_at IS NULL AND s.pipeline_id IN (SELECT value FROM json_each(@pipelines))",
    ] {
        found.extend(query(input.db, sql, None, &args, |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?)
    }
    let deals = crate::response::stringify(found.iter().map(|f| f.0).collect::<HashSet<_>>());
    let seen: HashSet<i64> = query(
        input.db,
        &format!(
            "SELECT d.id FROM json_each(@ids) j CROSS JOIN deals d ON d.id=j.value WHERE {}",
            input.scope.deal
        ),
        Some(input.scope),
        &[("@ids", &deals)],
        |r| r.get(0),
    )?
    .into_iter()
    .collect();
    for (deal, contact, pipe) in found {
        if seen.contains(&deal) {
            out.entry(contact).or_default().insert(deal, pipe);
        }
    }
    Ok(out)
}

fn setup(input: &Input<'_>, report: &mut Report, summary: &mut Summary) -> R<()> {
    let Input {
        db,
        settings,
        grant,
        rows,
        columns,
        ..
    } = *input;
    if !grant.deals_import {
        return stop("Нет прав на загрузку сделок".into());
    }
    let mut ops = Ops::new(db, grant, !input.apply)?;
    let lookup = Lookup::new(db, input.scope);
    let find = &settings["find"];
    let Some((find_key, find_value)) = find
        .as_object()
        .and_then(|m| m.iter().find(|(k, _)| *k != "pipelines"))
    else {
        return Err(Fail::Crash("В настройках нет способа поиска".into()));
    };
    let find_columns = if find_value.is_array() {
        strings(find_value)
    } else {
        vec![js(find_value)]
    };
    let conf = &settings["contact"];
    let fill = pairs(&conf["fill"]);
    let create_name = conf["create_name"].as_str().unwrap_or_default();
    let check_name = settings["check_name"].as_str().unwrap_or_default();
    let tags = strings(&settings["add_tags"]);

    let mut used = find_columns.clone();
    if !check_name.is_empty() {
        used.push(check_name.to_owned())
    }
    used.extend(fill.iter().map(|f| f.1.clone()));
    if !create_name.is_empty() {
        used.push(create_name.to_owned())
    }
    require_columns(&used, columns)?;
    if (settings["stage"].is_string() || !tags.is_empty()) && !grant.deals_edit {
        return stop(
            "Нет права редактировать сделки: перевод на этап и теги недоступны вашей роли".into(),
        );
    }
    let details = ["phone", "work_phone", "email", "email2", "email3"];
    if !grant.contact_details
        && (fill.iter().any(|f| details.contains(&f.0.as_str()))
            || ["contact_phone", "contact_email"].contains(&find_key.as_str()))
    {
        return stop(NO_DETAILS.into());
    }
    for (key, _) in &fill {
        if let Some(name) = key.strip_prefix("field:") {
            read_only_field(grant, &ops.field("contact", name)?, "контакта")?
        }
    }
    let find_field = match find_key.strip_prefix("contact_field:") {
        Some(name) => {
            let field = ops.field("contact", name)?;
            read_only_field(grant, &field, "контакта")?;
            Some(field)
        }
        None => None,
    };
    let skip = strings(&settings["skip_values"]);
    let skip_closed = settings["skip_closed"].as_bool().unwrap_or(true);

    // Воронки, где искать.
    let visible = pipelines(input)?;
    let mut unique: Vec<(i64, String)> = vec![];
    for name in strings(&find["pipelines"]) {
        let Some(p) = find_pipeline(&name, &visible) else {
            return stop(no_pipeline(&name, &visible));
        };
        if !unique.iter().any(|u| u.0 == p.0) {
            unique.push(p.clone())
        }
    }
    let pipe_ids: Vec<i64> = unique.iter().map(|p| p.0).collect();
    let pipes = crate::response::stringify(&pipe_ids);

    let target = targets(input, &mut ops, summary, &visible, &unique)?;
    let kind_of = |sid: i64| -> R<String> {
        if sid < 0 {
            return Ok("active".into());
        }
        Ok(db
            .prepare_cached("SELECT kind FROM stages WHERE id=?")?
            .query_row([sid], |r| r.get(0))?)
    };
    // Этап «отказ» как цель: без причины отказа план остановлен.
    let mut lost: HashMap<i64, String> = HashMap::new();
    for &(pid, sid) in &target {
        if kind_of(sid)? == "lost" {
            let Some(reason) = settings["lost_reason"].as_str() else {
                return stop(format!(
                    "Этап «{}» — отказ: укажите причину отказа в настройке lost_reason",
                    js(&settings["stage"])
                ));
            };
            lost.insert(pid, reason.to_owned());
        }
    }

    // Значения поиска и карты.
    let mut all: Vec<Vec<String>> = Vec::with_capacity(rows.len());
    for row in rows.iter() {
        let row = &row;
        let mut values = vec![];
        for column in &find_columns {
            let v = cell(row, column, columns)?;
            if !is_empty(&v, &[]) {
                values.push(v)
            }
        }
        all.push(values)
    }
    let key_of = |v: &str| match find_key.as_str() {
        "deal_name" => lower(v),
        "contact_phone" => format_phone(v),
        "contact_email" => lower(&v.replace(' ', "")),
        _ => match_key(v),
    };
    let keys: Vec<String> = if find_key == "deal_id" {
        vec![]
    } else {
        all.iter().flatten().map(|v| key_of(v)).collect()
    };
    let keys = || keys.iter().map(String::as_str);
    let mut by_name = Found::new();
    let mut contacts = Found::new();
    match find_key.as_str() {
        "deal_name" => by_name = lookup.deals_by_name(&pipe_ids, keys())?,
        "contact_phone" => contacts = lookup.contacts_by_phone(keys())?,
        "contact_email" => contacts = lookup.contacts_by_email(keys())?,
        _ => {
            if let Some(f) = &find_field {
                contacts = lookup.contacts_by_match_key(f.id, keys())?
            }
        }
    }
    let of_contacts = contact_deals(input, &contacts, &pipes)?;

    let deal_by_id = format!(
        "SELECT d.id,s.pipeline_id pid FROM deals d JOIN stages s ON s.id=d.stage_id WHERE d.id=@id AND d.deleted_at IS NULL AND s.pipeline_id IN (SELECT value FROM json_each(@pipelines)) AND {}",
        input.scope.deal
    );
    // Сделки строки: номер → воронка, по возрастанию номера.
    let find_deals = |report: &mut Report, n: i64, values: &[String]| -> R<BTreeMap<i64, i64>> {
        let mut found = BTreeMap::new();
        for v in values {
            if find_key == "deal_id" {
                if !crate::query::digits(v) {
                    return report.deny(
                        n,
                        &format!(
                            "«{v}» в колонке {} — не номер сделки",
                            find_columns.join(", ")
                        ),
                    );
                }
                // Число длиннее i64 — заведомо не номер сделки.
                let list: Vec<(i64, i64)> = match v.parse::<i64>() {
                    Ok(num) => query(
                        db,
                        &deal_by_id,
                        Some(input.scope),
                        &[("@id", &num), ("@pipelines", &pipes)],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?,
                    Err(_) => vec![],
                };
                if list.is_empty() {
                    return report.deny(
                        n,
                        &format!(
                            "Сделки {v} нет в указанных воронках, она удалена или недоступна вам"
                        ),
                    );
                }
                found.extend(list)
            } else if find_key == "deal_name" {
                for &deal in by_name.get(&key_of(v)).into_iter().flatten() {
                    let pipe = db
                        .prepare_cached("SELECT s.pipeline_id FROM deals d JOIN stages s ON s.id=d.stage_id WHERE d.id=?")?
                        .query_row([deal], |r| r.get(0))?;
                    found.insert(deal, pipe);
                }
            } else {
                for contact in contacts.get(&key_of(v)).into_iter().flatten() {
                    if let Some(deals) = of_contacts.get(contact) {
                        found.extend(deals)
                    }
                }
            }
        }
        Ok(found)
    };

    let mut no_fill = vec![];
    let mut no_create = vec![];
    let mut no_name = vec![];

    for (i, row) in rows.iter().enumerate() {
        let row = &row;
        let n = i as i64 + 1;
        let mut one = || -> R<()> {
            let deals = find_deals(report, n, &all[i])?;
            if deals.is_empty() {
                summary.lost_rows += 1;
                if summary.numbers.len() < MAX_NUMBERS {
                    summary.numbers.push(n)
                }
                return Ok(());
            }
            let mut contact_id: Option<i64> = None;
            let mut row_deals = vec![];
            for (&did, pid) in &deals {
                // Сделка сейчас: из слоя (план) или базы (применение), вместе с видом этапа.
                let d: Row = ops.deal_state(did)?.clone();
                let stage_id = id(d.get("stage_id")).unwrap_or_default();
                let kind = kind_of(stage_id)?;
                let deal_contact = id(d.get("contact_id"));
                let name = d.get("name").map(js).unwrap_or_default();
                if !check_name.is_empty() {
                    let shown = lower(&name);
                    let words = lower(&clean(&row.get(check_name).map(js).unwrap_or_default()))
                        .replace(['(', ')'], " ");
                    let words: Vec<&str> = words.split(' ').filter(|w| utf16(w) > 3).collect();
                    if !words.is_empty() && !words.iter().any(|w| shown.contains(w)) {
                        let label = cell(row, check_name, columns)?;
                        return report.deny(n, &format!("Сделка {did} «{name}» не похожа на «{label}» — проверьте сопоставление"));
                    }
                }
                summary.found += 1;
                if skip_closed && kind != "active" {
                    summary.closed += 1;
                    continue;
                }
                if let Some(&(_, sid)) = target.iter().find(|t| t.0 == *pid) {
                    if stage_id == sid {
                        summary.same += 1
                    } else {
                        ops.move_deal(did, sid, lost.get(pid).map_or("", String::as_str))?;
                        summary.moved += 1
                    }
                }
                if !tags.is_empty() && ops.add_tags(did, &tags)? {
                    summary.tagged += 1
                }
                if conf.is_object() {
                    // Контакт из корзины считается отсутствующим: его не дописываем.
                    let own = match deal_contact {
                        Some(c) if c < 0 => Some(c),
                        Some(c) => db
                            .prepare_cached(
                                "SELECT id FROM contacts WHERE id=? AND deleted_at IS NULL",
                            )?
                            .query_row([c], |r| r.get(0))
                            .optional()?,
                        None => None,
                    };
                    let mut cid = own.or(contact_id);
                    if cid.is_none() && !create_name.is_empty() {
                        let person = cell(row, create_name, columns)?;
                        if is_empty(&person, &skip) {
                            // Пустое имя или «-»: контакт не создаётся.
                            no_name.push(n)
                        } else if !grant.contacts_create || !grant.deals_edit {
                            no_create.push(n)
                        } else {
                            let owner = id(d.get("owner_id"))
                                .filter(|o| grant.entity_owners.contains(o))
                                .unwrap_or(grant.user_id);
                            let new = ops.insert_contact(
                                &slice(&cut(&person, 255), 255),
                                id(d.get("company_id")),
                                owner,
                            )?;
                            ops.contact_log(new, "Контакт создан из таблицы")?;
                            summary.contacts += 1;
                            cid = Some(new)
                        }
                    }
                    // Привязать контакт другой сделки строки — правка сделки: нужно deals.edit.
                    if let Some(c) = cid {
                        if deal_contact != Some(c) && grant.deals_edit {
                            ops.set_deal_contact(did, c)?
                        }
                        if deal_contact == Some(c) || grant.deals_edit {
                            ops.link_contact(did, c)?
                        }
                        contact_id = Some(c)
                    }
                }
                row_deals.push(did)
            }
            if let Some(c) = contact_id
                && conf["fill"].is_object()
            {
                if !grant.contacts_edit {
                    no_fill.push(n)
                } else {
                    let values: Vec<(String, String)> = fill
                        .iter()
                        .map(|(k, col)| (k.clone(), row.get(col).map(js).unwrap_or_default()))
                        .collect();
                    let done = ops.fill_contact(c, &values, &skip)?;
                    if !done.filled.is_empty() {
                        ops.contact_log(
                            c,
                            &format!("Дописано из таблицы: {}", done.filled.join(", ")),
                        )?
                    }
                    summary.filled += done.filled.len() as i64;
                    summary.kept += done.kept
                }
            }
            report.sample("строки", json!({"строка": n, "сделки": row_deals}));
            Ok(())
        };
        match one() {
            Ok(()) | Err(Fail::Skip) => {}
            // Правило поля или тегов не пропустило значение: проблема строки, а не потеря.
            Err(Fail::Sheet(e)) => report.problem(Some(n), &e.text),
            Err(e) => return Err(e),
        }
    }
    if summary.lost_rows > 0 {
        let mut text = format!("Строки без сделок: {}", row_list(&summary.numbers));
        if summary.lost_rows > summary.numbers.len() as i64 {
            text.push_str(&format!(" (всего {})", summary.lost_rows))
        }
        report.warn(text)
    }
    if !no_fill.is_empty() {
        report.warn(format!(
            "Контакты не дописаны: у роли нет права редактировать контакты (строки {})",
            row_list(&no_fill)
        ))
    }
    if !no_name.is_empty() {
        report.warn(format!(
            "Контакты не созданы: имя пустое (строки {})",
            row_list(&no_name)
        ))
    }
    if !no_create.is_empty() {
        report.warn(format!(
            "Контакты не созданы: нужны права создавать контакты и редактировать сделки (строки {})",
            row_list(&no_create)
        ))
    }
    Ok(())
}
