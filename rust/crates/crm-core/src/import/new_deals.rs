//! Новые сделки из строк таблицы. Права и видимость —
//! только по допуску; найденное ищется среди видимого. Повтор узнаётся по названию в
//! воронке, а с external_id — по внешнему номеру в карте переезда. Названия счётчиков
//! сводки те же, что в Node: их читает агент и сверяет применение.
use super::{
    Fail, Grant, Input, NO_DETAILS, Outcome, R, Report, Row,
    lookup::{Found, Lookup},
    ops::{Field, Ops, duplicate},
    read_only_field, require_columns, row_list,
    sheet::{
        cell, chars, clean, cut, format_phone, is_empty, lower, match_key, place_phone, render,
        slice, utf16,
    },
    stop,
};
use crate::{records::values::js, space};
use regex::Regex;
use rusqlite::OptionalExtension;
use serde_json::{Map, Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

#[derive(Default)]
struct Summary {
    rows: usize,
    pipeline: bool,
    companies_new: i64,
    companies_found: i64,
    contacts_new: i64,
    contacts_found: i64,
    deals: i64,
    skipped: i64,
    stages: Map<String, Value>,
}

impl Summary {
    fn value(self) -> Value {
        json!({
            "строк": self.rows,
            "воронка создана": self.pipeline,
            "компаний новых": self.companies_new,
            "компаний найдено": self.companies_found,
            "контактов новых": self.contacts_new,
            "контактов найдено": self.contacts_found,
            "сделок": self.deals,
            "пропущено (уже есть)": self.skipped,
            "по этапам": self.stages,
        })
    }
}

struct Part {
    name: String,
    deal_key: String,
    external: String,
    company: String,
    inn: String,
    values: Vec<(String, String)>,
    phone: String,
    email: String,
    match_key: String,
}

impl Part {
    fn value(&self, key: &str) -> &str {
        get(&self.values, key)
    }
}

fn get<'v>(values: &'v [(String, String)], key: &str) -> &'v str {
    values
        .iter()
        .find(|v| v.0 == key)
        .map_or("", |v| v.1.as_str())
}

struct DealField {
    field: Field,
    column: String,
    // Список: строчное написание → написание варианта.
    canon: Option<HashMap<String, String>>,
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

fn text<'v>(v: &'v Value, key: &str) -> &'v str {
    v[key].as_str().unwrap_or_default()
}

pub(super) fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| a.iter().map(js).collect())
        .unwrap_or_default()
}

// Пары «ключ → колонка» объекта настроек в его порядке.
pub(super) fn pairs(v: &Value) -> Vec<(String, String)> {
    v.as_object()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), js(v))).collect())
        .unwrap_or_default()
}

// Воронки, видимые по допуску, в порядке списка.
pub(super) fn pipelines(input: &Input<'_>) -> R<Vec<(i64, String)>> {
    let all: Vec<(i64, String)> = input
        .db
        .prepare_cached("SELECT id,name FROM pipelines ORDER BY sort_order,id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(all
        .into_iter()
        .filter(|p| {
            input
                .grant
                .pipeline_ids
                .as_ref()
                .is_none_or(|ids| ids.contains(&p.0))
        })
        .collect())
}

pub(super) fn no_pipeline(name: &str, visible: &[(i64, String)]) -> String {
    let list = if visible.is_empty() {
        "нет доступных воронок".to_owned()
    } else {
        visible
            .iter()
            .map(|p| p.1.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!("Воронки «{name}» нет. Есть: {list}")
}

pub(super) fn find_pipeline<'p>(
    name: &str,
    visible: &'p [(i64, String)],
) -> Option<&'p (i64, String)> {
    let wanted = lower(&clean(name));
    visible.iter().find(|p| lower(&p.1) == wanted)
}

// Math.round: половина округляется вверх и у отрицательных.
fn round(x: f64) -> f64 {
    let floor = x.floor();
    if x - floor >= 0.5 { floor + 1.0 } else { floor }
}

fn push(map: &mut Found, key: &str, id: i64) {
    if !key.is_empty() {
        let list = map.entry(key.to_owned()).or_default();
        if !list.contains(&id) {
            list.push(id)
        }
    }
}

fn first(map: &Found, key: &str) -> Option<i64> {
    if key.is_empty() {
        return None;
    }
    map.get(key)?.first().copied()
}

fn owner_of(grant: &Grant, settings: &Value) -> R<i64> {
    let name = text(settings, "owner");
    if name.is_empty() {
        return Ok(grant.user_id);
    }
    let wanted = lower(&clean(name));
    match grant.assignable_owners.iter().find(|u| u.email == wanted) {
        Some(u) => Ok(u.id),
        None => stop("Этого сотрудника нельзя назначить ответственным: можно только сотрудников в пределах вашего доступа".into()),
    }
}

fn setup(input: &Input<'_>, report: &mut Report, summary: &mut Summary) -> R<()> {
    static COLUMN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{([^}]+)\}").unwrap());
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
    let skip = strings(&settings["skip_values"]);
    let val = |row: &Row, column: &str| -> R<String> {
        if column.is_empty() {
            return Ok(String::new());
        }
        let v = cell(row, column, columns)?;
        Ok(if is_empty(&v, &skip) {
            String::new()
        } else {
            v
        })
    };
    let company = &settings["company"];
    let match_name = text(&settings["contact"], "match_field");
    let mut contact_cols = pairs(&settings["contact"]);
    contact_cols.retain(|c| c.0 != "match_field");
    let deal_name = text(settings, "deal_name");
    let price_col = text(settings, "price");
    let by_external = text(settings, "external_id");
    let note = strings(&settings["note"]);
    let deal_cols = pairs(&settings["deal_fields"]);

    let mut used: Vec<String> = COLUMN
        .captures_iter(deal_name)
        .map(|m| m[1].to_owned())
        .collect();
    for c in [text(&settings["stage"], "column"), price_col, by_external] {
        if !c.is_empty() {
            used.push(c.to_owned())
        }
    }
    used.extend(note.iter().cloned());
    used.extend(
        pairs(company)
            .into_iter()
            .filter(|c| c.0 != "inn_field")
            .map(|c| c.1),
    );
    used.extend(contact_cols.iter().chain(&deal_cols).map(|c| c.1.clone()));
    require_columns(&used, columns)?;
    if !grant.contact_details
        && (!text(company, "phone").is_empty()
            || !text(company, "email").is_empty()
            || !get(&contact_cols, "phone").is_empty()
            || !get(&contact_cols, "email").is_empty())
    {
        return stop(NO_DETAILS.into());
    }

    let owner = owner_of(grant, settings)?;
    let entity_owner = if grant.entity_owners.contains(&owner) {
        owner
    } else {
        grant.user_id
    };

    // Воронка и этапы.
    let visible = pipelines(input)?;
    let pipeline = text(settings, "pipeline");
    let mut created = None;
    let pid = if let Some(p) = find_pipeline(pipeline, &visible) {
        p.0
    } else {
        if !(grant.pipelines_admin && grant.pipeline_ids.is_none()) {
            return stop(format!(
                "{}. Создать воронку может сотрудник с правом настраивать воронки",
                no_pipeline(pipeline, &visible)
            ));
        }
        let from = text(settings, "stages_from");
        let stages: Vec<(String, String, String)> = if from.is_empty() {
            let names = if settings["stages"].is_array() {
                strings(&settings["stages"])
            } else {
                vec!["Новая".into()]
            };
            names
                .into_iter()
                .map(|n| (n, "#dce7fb".into(), "active".into()))
                .chain([
                    ("Успешно реализовано".into(), "#ccf2cc".into(), "won".into()),
                    (
                        "Закрыто и не реализовано".into(),
                        "#e5e7eb".into(),
                        "lost".into(),
                    ),
                ])
                .collect()
        } else {
            let Some(src) = find_pipeline(from, &visible) else {
                return stop(no_pipeline(from, &visible));
            };
            db.prepare_cached(
                "SELECT name,color,kind FROM stages WHERE pipeline_id=? ORDER BY sort_order,id",
            )?
            .query_map([src.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?
        };
        let (id, made) = ops.create_pipeline(&clean(pipeline), &stages)?;
        created = Some(made);
        summary.pipeline = true;
        id
    };
    let stage_rows: Vec<(i64, String, String)> = match &created {
        Some(made) => made.clone(),
        None => db
            .prepare_cached("SELECT id,name,kind FROM stages WHERE pipeline_id=? ORDER BY id")?
            .query_map([pid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?,
    };
    // Как Map: у повторного названия место первого и значение последнего.
    let mut stages: Vec<(String, i64, String)> = vec![];
    for (id, name, kind) in &stage_rows {
        let key = lower(name);
        match stages.iter_mut().find(|s| s.0 == key) {
            Some(s) => *s = (key, *id, kind.clone()),
            None => stages.push((key, *id, kind.clone())),
        }
    }
    let first_active: Option<String> = match &created {
        Some(made) => made.iter().find(|s| s.2 == "active").map(|s| s.1.clone()),
        None => db
            .query_row(
                "SELECT name FROM stages WHERE pipeline_id=? AND kind='active' ORDER BY sort_order,id LIMIT 1",
                [pid],
                |r| r.get(0),
            )
            .optional()?,
    };
    let conf = &settings["stage"];
    let stage_map: HashMap<String, String> = pairs(&conf["map"])
        .into_iter()
        .map(|(k, v)| (lower(&clean(&k)), v))
        .collect();
    let stage_of = |row: &Row| -> R<(String, i64, String)> {
        let column = text(conf, "column");
        let raw = if column.is_empty() {
            String::new()
        } else {
            lower(&cell(row, column, columns)?)
        };
        let name = stage_map.get(&raw).cloned().unwrap_or_else(|| {
            let default = text(conf, "default");
            if default.is_empty() {
                first_active.clone().unwrap_or_default()
            } else {
                default.to_owned()
            }
        });
        let key = lower(&name);
        match stages.iter().find(|s| !name.is_empty() && s.0 == key) {
            Some(s) => Ok((name, s.1, s.2.clone())),
            None => stop(format!(
                "В воронке нет этапа «{name}» (значение «{raw}»). Этапы: {}",
                stages
                    .iter()
                    .map(|s| s.0.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    };
    let mut lost_reason = text(settings, "lost_reason").to_owned();
    if lost_reason.is_empty() {
        lost_reason = db
            .query_row(
                "SELECT name FROM loss_reasons WHERE hidden=0 ORDER BY position LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default();
    }

    // Свои поля сделки: варианты списков дописываются.
    let mut deal_fields = vec![];
    for (name, column) in deal_cols {
        let mut field = ops.field("deal", &name)?;
        read_only_field(grant, &field, "сделки")?;
        let mut canon = None;
        if field.field_type == "select" {
            let options = field
                .options_json
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("[]");
            let Ok(options) = serde_json::from_str::<Value>(options) else {
                return Err(Fail::Crash("Варианты списка: неверный JSON".into()));
            };
            let mut options = strings(&options);
            let mut known: HashMap<String, String> =
                options.iter().map(|o| (lower(o), o.clone())).collect();
            let mut fresh = vec![];
            for row in rows.iter() {
                let row = &row;
                let v = val(row, &column)?;
                if v.is_empty() || known.contains_key(&lower(&v)) || chars(&v) > 120 {
                    continue;
                }
                known.insert(lower(&v), v.clone());
                fresh.push(v);
            }
            // Array.sort сравнивает единицы UTF-16.
            fresh.sort_by_cached_key(|v| v.encode_utf16().collect::<Vec<_>>());
            if !fresh.is_empty() {
                if !grant.pipelines_admin {
                    return stop(format!(
                        "В списке поля «{}» нет значений из таблицы, а добавлять варианты списка может только сотрудник с правом настраивать воронки и поля",
                        field.name
                    ));
                }
                if options.len() + fresh.len() > 50 {
                    return stop(format!(
                        "В списке поля «{}» было бы больше 50 вариантов: {} есть и {} новых из таблицы",
                        field.name,
                        options.len(),
                        fresh.len()
                    ));
                }
                options.extend(fresh);
                ops.set_options(&mut field, &options)?;
            }
            canon = Some(known);
        }
        deal_fields.push(DealField {
            field,
            column,
            canon,
        });
    }
    let tags = strings(&settings["tags"]).join(", ");
    if utf16(&tags) > 1000 {
        return stop("Теги не помещаются в 1000 знаков".into());
    }

    let inn_field = match text(company, "inn_field") {
        "" => None,
        name => Some(ops.field("company", name)?),
    };
    if let Some(f) = &inn_field {
        read_only_field(grant, f, "компании")?
    }
    let match_field = match match_name {
        "" => None,
        name => Some(ops.field("contact", name)?),
    };
    if let Some(f) = &match_field {
        read_only_field(grant, f, "контакта")?
    }
    for (key, _) in &contact_cols {
        if let Some(name) = key.strip_prefix("field:") {
            read_only_field(grant, &ops.field("contact", name)?, "контакта")?
        }
    }

    // Ключи строк для поиска пачкой.
    let company_col = text(company, "name");
    let match_col = format!("field:{match_name}");
    let mut parts = Vec::with_capacity(rows.len());
    for row in rows.iter() {
        let row = &row;
        let name = cut(&render(deal_name, row, columns)?, 255);
        let mut values = vec![];
        for (k, column) in contact_cols.iter().filter(|c| c.0 != "name") {
            values.push((k.clone(), val(row, column)?))
        }
        let mut inn = String::new();
        let external = val(row, by_external)?;
        let company_name = cut(&val(row, company_col)?, 255);
        if !company_col.is_empty() {
            inn = val(row, text(company, "inn"))?
                .chars()
                .filter(char::is_ascii_digit)
                .collect();
            if !matches!(inn.len(), 10 | 12) {
                inn.clear()
            }
        }
        parts.push(Part {
            deal_key: lower(&name),
            name,
            external,
            company: company_name,
            inn,
            phone: format_phone(get(&values, "phone")),
            email: lower(get(&values, "email")).replace(' ', ""),
            match_key: if match_field.is_some() {
                match_key(get(&values, &match_col))
            } else {
                String::new()
            },
            values,
        });
    }

    fn some(s: &str) -> Option<&str> {
        (!s.is_empty()).then_some(s)
    }
    // С external_id по названию сверяются только строки без номера.
    let named: Vec<&Part> = parts
        .iter()
        .filter(|p| by_external.is_empty() || p.external.is_empty())
        .collect();
    let mut existing: HashSet<String> = if summary.pipeline || named.is_empty() {
        HashSet::new()
    } else {
        lookup
            .deals_by_name(&[pid], named.iter().filter_map(|p| some(&p.deal_key)))?
            .into_keys()
            .collect()
    };
    let mut external_taken = if by_external.is_empty() {
        HashSet::new()
    } else {
        lookup.external_taken(parts.iter().filter_map(|p| some(&p.external)))?
    };
    let firsts = |found: Found| -> HashMap<String, i64> {
        found.into_iter().map(|(k, ids)| (k, ids[0])).collect()
    };
    let mut by_inn = match &inn_field {
        Some(f) => firsts(lookup.entities_by_value(
            "company",
            f.id,
            parts.iter().filter_map(|p| some(&p.inn)),
        )?),
        None => HashMap::new(),
    };
    let company_keys: Vec<String> = parts
        .iter()
        .filter(|p| !p.company.is_empty())
        .map(|p| lower(&p.company))
        .collect();
    let mut by_name = firsts(lookup.companies_by_name(company_keys.iter().map(String::as_str))?);
    let mut by_phone = lookup.contacts_by_phone(parts.iter().filter_map(|p| some(&p.phone)))?;
    let mut by_email = lookup.contacts_by_email(parts.iter().filter_map(|p| some(&p.email)))?;
    let mut by_match = match &match_field {
        Some(f) => {
            lookup.contacts_by_match_key(f.id, parts.iter().filter_map(|p| some(&p.match_key)))?
        }
        None => Found::new(),
    };

    let mut skip_fill: Vec<i64> = vec![];
    let mut no_name = vec![];
    let mut no_external = vec![];

    for (i, (row, part)) in rows.iter().zip(&parts).enumerate() {
        let row = &row;
        let n = i as i64 + 1;
        let mut one = || -> R<()> {
            if part.name.is_empty() {
                no_name.push(n);
                return Ok(());
            }
            let external = part.external.as_str();
            if !by_external.is_empty() && external.is_empty() {
                no_external.push(n)
            }
            if chars(external) > 100 {
                return report.deny(
                    n,
                    &format!("Внешний номер в колонке «{by_external}» длиннее 100 знаков"),
                );
            }
            let taken = if external.is_empty() {
                existing.contains(&part.deal_key)
            } else {
                external_taken.contains(external)
            };
            if taken {
                summary.skipped += 1;
                let mut item = json!({"строка": n, "название": part.name});
                if !external.is_empty() {
                    item["номер"] = external.into()
                }
                report.sample("пропущено", item);
                return Ok(());
            }
            let (stage_name, stage_id, kind) = match stage_of(row) {
                Err(Fail::Sheet(e)) => return report.deny(n, &e.text),
                other => other?,
            };
            // Бюджет как в загрузке CSV: пробелы и «₽» убираются, запятая — десятичная.
            let price: String = val(row, price_col)?
                .chars()
                .filter(|c| !space(*c) && *c != '₽')
                .collect();
            let price = price.replacen(',', ".", 1);
            let price = if price.is_empty() {
                0.0
            } else {
                round(crate::query::number(&price).unwrap_or(f64::NAN))
            };
            if !(0.0..1e12).contains(&price) {
                return report.deny(n, "Бюджет должен быть числом от 0 до 999 999 999 999");
            }

            let mut company_id = None;
            let mut linked_company = None;
            let mut linked_contact = None;
            if !part.company.is_empty() {
                let key = lower(&part.company);
                let phone = slice(&format_phone(&val(row, text(company, "phone"))?), 255);
                let email = slice(&lower(&val(row, text(company, "email"))?), 255);
                let known = if part.inn.is_empty() {
                    by_name.get(&key)
                } else {
                    by_inn.get(&part.inn)
                }
                .copied();
                // Та же компания может быть невидимой загружающему: берём её, не дописывая
                // (второй такой база не запишет).
                let found = match known {
                    Some(id) => Some(id),
                    None => {
                        linked_company = duplicate(
                            db,
                            "company",
                            &json!({"phone": phone, "email": email}),
                            std::slice::from_ref(&part.inn),
                            None,
                        )?;
                        linked_company
                    }
                };
                if found.is_some() {
                    summary.companies_found += 1;
                    company_id = found;
                } else {
                    if !grant.contacts_import {
                        return report.deny(n, "Нет права загружать контакты и компании: строка создала бы новую компанию");
                    }
                    let id = ops.insert_company(&part.company, entity_owner, &phone, &email)?;
                    if !part.inn.is_empty()
                        && let Some(f) = &inn_field
                    {
                        ops.set_field(f.id, id, &part.inn)?;
                        by_inn.insert(part.inn.clone(), id);
                    }
                    // И с ИНН: следующая строка с тем же названием без ИНН найдёт эту компанию.
                    by_name.insert(key, id);
                    ops.entity_log("company", id, "Компания создана из таблицы")?;
                    summary.companies_new += 1;
                    report.sample("компании", json!({"строка": n, "название": part.company}));
                    company_id = Some(id);
                }
            }

            let mut contact_id = None;
            let contact_name = val(row, get(&contact_cols, "name"))?;
            if !contact_name.is_empty() || part.values.iter().any(|v| !v.1.is_empty()) {
                let mut cid = first(&by_match, &part.match_key)
                    .or_else(|| first(&by_phone, &part.phone))
                    .or_else(|| first(&by_email, &part.email));
                if cid.is_none() {
                    // Тот же телефон или почта у контакта, которого загружающий не видит:
                    // сделка привязывается к нему, сам контакт не дописывается.
                    let (phone, work) = place_phone(part.value("phone"));
                    linked_contact = duplicate(
                        db,
                        "contact",
                        &json!({"phone": phone, "work_phone": work, "email": lower(part.value("email"))}),
                        &[],
                        None,
                    )?;
                    if linked_contact.is_some() {
                        cid = linked_contact;
                        skip_fill.push(n)
                    }
                }
                let id = if let Some(id) = cid {
                    summary.contacts_found += 1;
                    if !grant.contacts_edit && skip_fill.last() != Some(&n) {
                        skip_fill.push(n)
                    }
                    id
                } else {
                    if !grant.contacts_import {
                        return report.deny(n, "Нет права загружать контакты и компании: строка создала бы нового контакта");
                    }
                    let name = [
                        contact_name.as_str(),
                        part.value("phone"),
                        part.value("email"),
                    ]
                    .into_iter()
                    .find(|s| !s.is_empty())
                    .unwrap_or("Без имени");
                    let id = ops.insert_contact(&slice(name, 255), company_id, entity_owner)?;
                    ops.contact_log(id, "Контакт создан из таблицы")?;
                    summary.contacts_new += 1;
                    // Телефон и почта в образцы не идут: у роли без see.contact_details они скрыты.
                    let shown = if contact_name.is_empty() {
                        "Без имени"
                    } else {
                        &contact_name
                    };
                    report.sample("контакты", json!({"строка": n, "имя": shown}));
                    id
                };
                if skip_fill.last() != Some(&n) {
                    ops.fill_contact(id, &part.values, &[])?;
                    let c = ops.contact_row(id)?;
                    let field = |k: &str| c.get(k).map(js).unwrap_or_default();
                    push(&mut by_phone, &field("phone"), id);
                    push(&mut by_phone, &field("work_phone"), id);
                    push(&mut by_email, &lower(&field("email")), id);
                }
                push(&mut by_match, &part.match_key, id);
                contact_id = Some(id);
            }

            let deal = ops.insert_deal(
                &part.name,
                stage_id,
                company_id,
                contact_id,
                owner,
                &tags,
                price,
                if kind == "lost" { &lost_reason } else { "" },
            )?;
            existing.insert(part.deal_key.clone());
            if !external.is_empty() {
                external_taken.insert(external.to_owned());
                ops.map_external(deal, external)?;
            }
            if let Some(id) = contact_id {
                ops.link_contact(deal, id)?
            }
            for f in &deal_fields {
                let mut raw = val(row, &f.column)?;
                if let Some(canon) = f.canon.as_ref().filter(|_| !raw.is_empty()) {
                    let key = lower(&raw);
                    if chars(&raw) > 120 && !canon.contains_key(&key) {
                        return report.deny(
                            n,
                            &format!("Поле «{}»: вариант списка длиннее 120 знаков", f.field.name),
                        );
                    }
                    if let Some(v) = canon.get(&key) {
                        raw = v.clone()
                    }
                }
                let checked = ops.check_value(&f.field, &raw, "");
                if let Some(e) = checked.error {
                    return report.deny(n, &e);
                }
                if !checked.value.is_empty() {
                    ops.set_field(f.field.id, deal, &checked.value)?
                }
            }
            let plan = input
                .plan_id
                .map_or_else(|| "—".to_owned(), |id| id.to_string());
            ops.deal_log(
                deal,
                &format!("Сделка создана: загрузка из таблицы через агента (план {plan})"),
            )?;
            // След привязки в журнале найденных по ключам, может быть, невидимых записей.
            if let Some(id) = linked_company {
                ops.entity_log(
                    "company",
                    id,
                    &format!(
                        "Привязана к сделке #{deal} из таблицы: тот же ИНН, телефон или почта"
                    ),
                )?
            }
            if let Some(id) = linked_contact {
                ops.contact_log(
                    id,
                    &format!("Привязан к сделке #{deal} из таблицы: тот же телефон или почта"),
                )?
            }
            let mut lines = vec![];
            for column in &note {
                let v = val(row, column)?;
                if !v.is_empty() {
                    lines.push(format!("{column}: {v}"))
                }
            }
            if !lines.is_empty() {
                ops.insert_note(deal, &slice(&lines.join("\n"), 10000))?
            }
            summary.deals += 1;
            let count = summary
                .stages
                .get(&stage_name)
                .and_then(Value::as_i64)
                .unwrap_or_default();
            summary
                .stages
                .insert(stage_name.clone(), (count + 1).into());
            report.sample(
                "сделки",
                json!({"строка": n, "название": part.name, "этап": stage_name}),
            );
            Ok(())
        };
        match one() {
            Ok(()) | Err(Fail::Skip) => {}
            // Правило поля или тегов не пропустило значение: проблема строки, а не потеря.
            Err(Fail::Sheet(e)) => report.problem(Some(n), &e.text),
            Err(e) => return Err(e),
        }
    }
    if !no_name.is_empty() {
        report.warn(format!(
            "Строки без названия сделки пропущены: {}",
            row_list(&no_name)
        ))
    }
    if !no_external.is_empty() {
        report.warn(format!(
            "Строки без номера в колонке «{by_external}» сверены с воронкой по названию сделки: {}",
            row_list(&no_external)
        ))
    }
    if !skip_fill.is_empty() {
        report.warn(format!(
            "Найденные контакты не дополнены: у роли нет права редактировать контакты (строки {})",
            row_list(&skip_fill)
        ))
    }
    Ok(())
}
