//! Записи Битрикс24 в формате выгрузки ОМА: дальше план и
//! перенос общие. Номера Битрикс24 уникальны только внутри портала и вида записи, поэтому к номеру
//! прибавляются портал и вид. У примечаний номер — ещё и имя файла: только цифры.
use super::js;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

pub fn key(base: &str, kind: &str, id: &str) -> String {
    let host = base.strip_prefix("https://").unwrap_or(base);
    format!("{host}:{kind}:{id}")
}
pub fn note_id(parts: &[Value]) -> String {
    let hash = Sha256::digest(js::compact(&parts));
    let mut head = [0; 16];
    head.copy_from_slice(&hash[..16]);
    format!("0{}", u128::from_be_bytes(head))
}

/// Секунды от эпохи. Битрикс24 отдаёт ISO 8601 с поясом; дата без времени — полночь UTC, как у
/// Date.parse. Прочего вида дат REST не присылает — это null.
pub fn unix(date: &Value) -> Value {
    static ISO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(\d{4})-(\d\d)-(\d\d)(?:T(\d\d):(\d\d)(?::(\d\d)(?:\.\d+)?)?(Z|[+-]\d\d:?\d\d)?)?$",
        )
        .expect("выражение проверено тестами")
    });
    let seconds = |text: &str| -> Option<i64> {
        let c = ISO.captures(text)?;
        let n = |i: usize| c.get(i).map_or(Some(0), |m| m.as_str().parse::<i64>().ok());
        let (day, hour, minute, second) = (n(3)?, n(4)?, n(5)?, n(6)?);
        let late = hour > 24 || (hour == 24 && minute + second > 0);
        if !(1..=31).contains(&day) || late || minute > 59 || second > 59 {
            return None;
        }
        let offset = match c.get(7).map(|m| m.as_str()) {
            None | Some("Z") => 0,
            Some(zone) => {
                let (h, m) = (
                    zone[1..3].parse::<i64>().ok()?,
                    zone[zone.len() - 2..].parse::<i64>().ok()?,
                );
                if h > 23 || m > 59 {
                    return None;
                }
                (h * 60 + m) * if zone.starts_with('-') { -60 } else { 60 }
            }
        };
        // День до 31 JavaScript переносит в следующий месяц: 30 февраля — 1 или 2 марта.
        let month = chrono::NaiveDate::from_ymd_opt(n(1)? as i32, n(2)? as u32, 1)?;
        let start = month.and_hms_opt(0, 0, 0)?.and_utc().timestamp();
        Some(start + (day - 1) * 86400 + hour * 3600 + minute * 60 + second - offset)
    };
    date.as_str().and_then(seconds).into()
}

pub fn person(r: &Value) -> String {
    let parts = [&r["NAME"], &r["SECOND_NAME"], &r["LAST_NAME"]];
    js::join(parts.into_iter().filter(|v| js::truthy(v)), " ")
}
pub fn user_id(base: &str, id: &Value) -> Value {
    if js::number(id) > 0. {
        key(base, "user", &js::string(id)).into()
    } else {
        Value::Null
    }
}
fn list(value: &Value) -> Vec<&Value> {
    match value {
        Value::Null => vec![],
        Value::Array(items) => items.iter().collect(),
        value => vec![value],
    }
}
fn links(base: &str, kind: &str, id: &Value) -> Value {
    if js::number(id) > 0. {
        json!([{"id": key(base, kind, &js::string(id))}])
    } else {
        json!([])
    }
}
fn known(v: &Value) -> Option<Value> {
    (!v.is_null()).then(|| v.clone())
}
fn text_or(items: &[&Value], other: impl FnOnce() -> String) -> Value {
    let found = js::or(items);
    if js::truthy(found) {
        found.clone()
    } else {
        other().into()
    }
}

pub fn stage(r: &Value) -> Value {
    static WON: LazyLock<Regex> = LazyLock::new(|| Regex::new("(^|:)WON$|^CONVERTED$").unwrap());
    static LOST: LazyLock<Regex> = LazyLock::new(|| Regex::new("(^|:)LOSE$|^JUNK$").unwrap());
    let extra = &r["EXTRA"];
    let meaning = js::or(&[&r["SEMANTICS"], &extra["SEMANTICS"]]);
    let plain = !js::truthy(meaning);
    let id = js::string(&r["STATUS_ID"]);
    let is = |words: &[&str]| words.iter().any(|w| meaning == w);
    let kind = if is(&["S", "success"]) || (plain && WON.is_match(&id)) {
        "won"
    } else if is(&["F", "failure", "apology"]) || (plain && LOST.is_match(&id)) {
        "lost"
    } else {
        "active"
    };
    js::object([
        ("id", r.get("STATUS_ID").cloned()),
        ("name", r.get("NAME").cloned()),
        ("sort", Some(js::json_number(js::number_at(r, "SORT")))),
        (
            "color",
            if js::truthy(&r["COLOR"]) {
                r.get("COLOR").cloned()
            } else {
                extra.get("COLOR").cloned()
            },
        ),
        ("kind", Some(kind.into())),
    ])
}

fn field_type(kind: &Value) -> Option<&'static str> {
    Some(match kind.as_str()? {
        "string" | "datetime" => "text",
        "double" | "integer" => "numeric",
        "boolean" => "checkbox",
        "date" => "date",
        "url" => "url",
        "enumeration" => "select",
        _ => return None,
    })
}
const EXTRAS: [(&str, &str); 5] = [
    ("CURRENCY_ID", "Валюта Битрикс24"),
    ("OPPORTUNITY", "Сумма Битрикс24"),
    ("BEGINDATE", "Дата начала Битрикс24"),
    ("CLOSEDATE", "Дата закрытия Битрикс24"),
    ("DATE_CLOSED", "Дата завершения лида Битрикс24"),
];

/// Свои поля вида записи. Одинаковые названия различает код поля.
pub fn fields_of(base: &str, kind: &str, fields: &Value) -> Value {
    let mut out = vec![];
    let mut names = HashSet::new();
    let mut add = |code: &str, name: &Value, kind_of: &str, enums: Option<Value>| {
        let title = js::slice(&js::string(name), 120);
        let unique = if names.contains(&title.to_lowercase()) {
            format!("{} ({code})", js::slice(&title, 70))
        } else {
            title
        };
        names.insert(unique.to_lowercase());
        out.push(js::object([
            ("id", Some(key(base, kind, code).into())),
            ("name", Some(unique.into())),
            ("code", Some(code.into())),
            ("type", Some(kind_of.into())),
            ("enums", enums),
        ]));
    };
    if matches!(kind, "deal" | "lead") {
        for (code, name) in EXTRAS {
            if js::truthy(&fields[code]) || matches!(code, "CURRENCY_ID" | "OPPORTUNITY") {
                add(code, &name.into(), "text", None);
            }
        }
    }
    for (code, f) in js::entries(fields) {
        if !code.starts_with("UF_") {
            continue;
        }
        let kind_of = field_type(&f["type"]);
        let many = f["isMultiple"] == true || f["isMultiple"] == "Y";
        let code_value = Value::from(code.clone());
        let name = js::or(&[&f["formLabel"], &f["listLabel"], &f["title"], &code_value]);
        let kind_of = match kind_of {
            _ if f["type"] == "file" => "file",
            Some(kind_of) if !many || kind_of == "text" => kind_of,
            _ => "unsupported",
        };
        let enums = f["items"].as_array().map(|items| {
            items
                .iter()
                .map(|i| {
                    js::object([
                        ("id", Some(js::string(&i["ID"]).into())),
                        ("value", i.get("VALUE").cloned()),
                    ])
                })
                .collect::<Value>()
        });
        add(&code, name, kind_of, enums);
    }
    out.into()
}
pub fn supported(fields: &Value) -> Value {
    list(fields)
        .into_iter()
        .filter(|f| f["type"] != "file" && f["type"] != "unsupported")
        .cloned()
        .collect()
}
fn render(value: &Value) -> String {
    if value.is_array() || value.is_object() {
        js::compact(value)
    } else {
        js::string(value)
    }
}
fn blank(value: &Value) -> bool {
    value.is_null() || value == ""
}

// Поля записи: в формат ОМА, файлы и остатки, которым в формате места нет (они уходят в примечание).
fn custom(row: &Value, fields: &Value) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
    let (mut values_out, mut files, mut fallback) = (vec![], vec![], vec![]);
    let mut seen = HashSet::new();
    for f in list(fields) {
        let code = js::string(&f["code"]);
        let name = js::string(&f["name"]);
        let raw: Vec<_> = list(&row[&code])
            .into_iter()
            .filter(|x| !blank(x))
            .collect();
        seen.insert(code.clone());
        if raw.is_empty() {
            continue;
        }
        if f["type"] == "file" {
            for entry in raw {
                if !js::truthy(entry) || entry == "0" {
                    continue;
                }
                let id = js::coalesce(js::coalesce(&entry["id"], &entry["ID"]), entry);
                let number = js::string(id);
                if js::digits(&number) {
                    files.push(json!({
                        "id": id,
                        "field": code,
                        "original_name": text_or(&[&entry["name"]], || format!("{name} #{number}")),
                    }));
                } else {
                    fallback.push(format!("{name} — Битрикс24 не указал номер файла").into());
                }
            }
            continue;
        }
        let values: Vec<Value> = raw
            .into_iter()
            .map(|x| {
                let enums = f["enums"].as_array().filter(|e| !e.is_empty());
                if let Some(enums) = enums {
                    let id = js::string(x);
                    let found = enums.iter().find(|e| e["id"] == id.as_str());
                    return found
                        .and_then(|e| known(&e["value"]))
                        .unwrap_or_else(|| render(x).into());
                }
                if f["type"] == "checkbox" {
                    let on = [json!(true), json!(1), json!("1"), json!("Y"), json!("true")];
                    return (on.contains(x) || x.as_f64() == Some(1.)).into();
                }
                render(x).into()
            })
            .collect();
        let text = js::join(values.iter(), ", ");
        if f["type"] == "unsupported" || js::units(&text) > 2000 {
            fallback.push(format!("{name} — {text}").into());
        } else {
            let values: Vec<_> = values.into_iter().map(|v| json!({"value": v})).collect();
            values_out.push(json!({
                "field_id": f["id"],
                "field_name": f["name"],
                "field_type": f["type"],
                "values": values,
            }));
        }
    }
    for (code, v) in js::entries(row) {
        if code.starts_with("UF_") && !seen.contains(&code) && !blank(v) {
            fallback.push(format!("{code} — {}", render(v)).into());
        }
    }
    (values_out, files, fallback)
}

/// Запись Битрикс24 вида kind: deal, lead, contact, company или leadContact (человек из лида).
pub fn record(
    base: &str,
    kind: &str,
    r: &Value,
    fields: &Value,
    sources: &HashMap<String, Value>,
) -> Value {
    let empty = json!({});
    let row = if kind == "leadContact" { &empty } else { r };
    let (mut custom_values, files, mut fallback) = custom(row, fields);
    let mut related = Map::new();
    related.insert("companies".into(), links(base, "company", &r["COMPANY_ID"]));
    let deal = matches!(kind, "deal" | "lead");
    let mut contact = None;
    if deal {
        let mut contacts = links(base, "contact", &r["CONTACT_ID"]);
        let filled = |v: &Value| match v {
            Value::Array(a) => !a.is_empty(),
            Value::String(s) => !s.is_empty(),
            _ => false,
        };
        let person_known = !person(r).is_empty() || filled(&r["PHONE"]) || filled(&r["EMAIL"]);
        if kind == "lead" && contacts == json!([]) && person_known {
            let made = record(base, "leadContact", r, &json!([]), sources);
            contacts = json!([{"id": made["id"]}]);
            contact = Some(made);
        }
        related.insert("contacts".into(), contacts);
    } else {
        for code in ["PHONE", "EMAIL", "WEB", "ADDRESS", "POSITION"] {
            let source = if code == "POSITION" { "POST" } else { code };
            let values: Vec<_> = list(&r[source])
                .into_iter()
                .map(|v| {
                    js::object([
                        ("value", Some(js::coalesce(&v["VALUE"], v).clone())),
                        (
                            "enum_code",
                            if v["VALUE_TYPE"] == "MOBILE" {
                                Some("MOB".into())
                            } else {
                                v.get("VALUE_TYPE").cloned()
                            },
                        ),
                    ])
                })
                .collect();
            if !values.is_empty() {
                custom_values.push(json!({"field_code": code, "values": values}));
            }
        }
        if js::truthy(&r["COMMENTS"]) && kind != "leadContact" {
            fallback.push(r["COMMENTS"].clone());
        }
    }
    let id = js::string(&r["ID"]);
    let mut item = json!({
        "id": key(base, kind, &id),
        "remoteId": r["ID"],
        "kind": kind,
        "created_at": unix(&r["DATE_CREATE"]),
        "updated_at": unix(&r["DATE_MODIFY"]),
        "responsible_user_id": user_id(base, &r["ASSIGNED_BY_ID"]),
        "created_by": user_id(base, &r["CREATED_BY_ID"]),
        "_embedded": related,
        "custom_fields_values": custom_values,
        "files": files,
        "fallback": fallback,
    });
    let rest = if deal {
        let title = if kind == "lead" {
            "Лид"
        } else {
            "Сделка"
        };
        let source = &r["SOURCE_ID"];
        let named = sources.get(&js::compact(source)).unwrap_or(&Value::Null);
        js::object([
            (
                "name",
                Some(text_or(&[&r["TITLE"]], || format!("{title} {id}"))),
            ),
            (
                "status_id",
                r.get(if kind == "deal" {
                    "STAGE_ID"
                } else {
                    "STATUS_ID"
                })
                .cloned(),
            ),
            ("source", Some(text_or(&[named, source], String::new))),
            ("price", r.get("OPPORTUNITY").cloned()),
            ("description", Some(text_or(&[&r["COMMENTS"]], String::new))),
            ("contact", contact),
        ])
    } else {
        let person = person(r);
        let name = if kind == "company" || person.is_empty() {
            r.get("TITLE").cloned()
        } else {
            Some(person.into())
        };
        js::object([("name", name)])
    };
    if let (Value::Object(item), Value::Object(rest)) = (&mut item, rest) {
        item.extend(rest);
    }
    item
}

/// Откуда примечание: вид источника, его номер, автор и время.
pub struct Origin<'a> {
    pub kind: &'a str,
    pub id: &'a Value,
    pub by: Value,
    pub at: Value,
}

/// Текст и вложения одной записи — примечаниями. В CRM примечание вмещает 10 000 знаков: хвост
/// длинного текста уходит в следующие.
pub fn add_notes(
    notes: &mut Vec<Value>,
    item: &Value,
    origin: &Origin<'_>,
    text: &str,
    files: Vec<Value>,
) {
    const PART: usize = 10_000;
    let item_id = &item["id"];
    let kind = Value::from(origin.kind);
    let mut push = |id: String, note_type: &str, params: Value| {
        notes.push(json!({
            "entity_id": item_id,
            "created_by": origin.by,
            "created_at": origin.at,
            "id": id,
            "note_type": note_type,
            "params": params,
        }));
    };
    let chars: Vec<char> = text.trim_matches(crm_core::space).chars().collect();
    for (i, part) in chars.chunks(PART).enumerate() {
        let id = note_id(&[
            item_id.clone(),
            kind.clone(),
            origin.id.clone(),
            (i * PART).into(),
        ]);
        push(
            id,
            "common",
            json!({"text": part.iter().collect::<String>()}),
        );
    }
    for f in files {
        let id = note_id(&[
            item_id.clone(),
            kind.clone(),
            origin.id.clone(),
            "file".into(),
            f["field"].clone(),
            f["id"].clone(),
        ]);
        push(id, "attachment", f);
    }
}

fn lines(parts: &[&Value]) -> String {
    js::join(parts.iter().copied().filter(|v| js::truthy(v)), "\n")
}
fn filled(text: String, other: &str) -> String {
    if text.is_empty() { other.into() } else { text }
}

/// Дело: звонок и письмо — примечанием, остальное — задачей. Дело-двойник задачи пропускается.
pub fn activity(
    base: &str,
    item: &Value,
    a: &Value,
    notes: &mut Vec<Value>,
    tasks: &mut Vec<Value>,
    task_ids: &HashSet<String>,
) {
    let at = unix(js::or(&[&a["CREATED"], &a["START_TIME"]]));
    let by = user_id(base, js::or(&[&a["AUTHOR_ID"], &a["RESPONSIBLE_ID"]]));
    let text = lines(&[&a["SUBJECT"], &a["DESCRIPTION"]]);
    let kind = js::number_at(a, "TYPE_ID");
    if kind == 2. || kind == 4. {
        let (name, other) = if kind == 2. {
            ("call", "Звонок")
        } else {
            ("email", "Письмо")
        };
        let way = if js::number_at(a, "DIRECTION") == 1. {
            "in"
        } else {
            "out"
        };
        notes.push(json!({
            "id": note_id(&[item["id"].clone(), "activity".into(), a["ID"].clone()]),
            "entity_id": item["id"],
            "created_at": at,
            "created_by": by,
            "note_type": format!("{name}_{way}"),
            "params": {"text": filled(text, other)},
        }));
        return;
    }
    if (kind == 3. || a["PROVIDER_ID"] == "TASKS")
        && task_ids.contains(&js::string(&a["ASSOCIATED_ENTITY_ID"]))
    {
        return;
    }
    let item_id = js::string(&item["id"]);
    let updated = unix(js::or(&[&a["LAST_UPDATED"], &a["END_TIME"]]));
    tasks.push(json!({
        "id": format!("{}:{item_id}", key(base, "activity", &js::string(&a["ID"]))),
        "entity_type": "leads",
        "entity_id": item["id"],
        "text": filled(text, "Дело"),
        "task_type_id": 1,
        "complete_till": unix(js::or(&[&a["DEADLINE"], &a["END_TIME"]])),
        "is_completed": a["COMPLETED"] == "Y",
        "updated_at": js::or(&[&updated, &at]),
        "created_at": at,
        "created_by": by,
        "responsible_user_id": user_id(base, &a["RESPONSIBLE_ID"]),
    }));
}

pub fn task(base: &str, item: &Value, t: &Value) -> Value {
    let item_id = js::string(&item["id"]);
    json!({
        "id": format!("{}:{item_id}", key(base, "task", &js::string(&t["id"]))),
        "entity_type": "leads",
        "entity_id": item["id"],
        "task_type_id": 2,
        "text": lines(&[&t["title"], &t["description"]]),
        "complete_till": unix(&t["deadline"]),
        "is_completed": js::number_at(t, "status") == 5.,
        "updated_at": unix(js::or(&[&t["closedDate"], &t["changedDate"], &t["createdDate"]])),
        "created_at": unix(&t["createdDate"]),
        "created_by": user_id(base, &t["createdBy"]),
        "responsible_user_id": user_id(base, &t["responsibleId"]),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_follow_date_parse() {
        for (text, want) in [
            ("2026-02-12T10:00:00+03:00", Some(1_770_879_600)),
            ("2026-02-12T07:00:00Z", Some(1_770_879_600)),
            ("2026-02-12T07:00:00.900Z", Some(1_770_879_600)),
            ("2026-02-12", Some(1_770_854_400)),
            ("2026-02-30T00:00:00Z", Some(1_772_409_600)),
            ("2026-02-12T24:00:00Z", Some(1_770_940_800)),
            ("2026-13-01T00:00:00Z", None),
            ("2026-02-12T25:00:00Z", None),
            ("", None),
            ("скоро", None),
        ] {
            assert_eq!(unix(&text.into()), Value::from(want), "{text}");
        }
        assert_eq!(unix(&Value::Null), Value::Null);
    }

    #[test]
    fn long_text_is_split_and_ids_are_digits() {
        let mut notes = vec![];
        let origin = Origin {
            kind: "fields",
            id: &json!(0),
            by: Value::Null,
            at: Value::Null,
        };
        let item = json!({"id": "p:deal:1"});
        add_notes(
            &mut notes,
            &item,
            &origin,
            &format!(" {} ", "😀".repeat(10_001)),
            vec![],
        );
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[1]["params"]["text"], "😀");
        assert!(notes.iter().all(|n| js::digits(&js::string(&n["id"]))));
        assert_ne!(notes[0]["id"], notes[1]["id"]);
    }

    #[test]
    fn same_field_names_are_told_apart() {
        let fields = json!({"UF_A": {"type": "string", "title": "Город"}, "UF_B": {"type": "money", "title": "город"}});
        let made = fields_of("https://p.bitrix24.ru", "contact", &fields);
        assert_eq!(made[0]["name"], "Город");
        assert_eq!(made[1]["name"], "город (UF_B)");
        assert_eq!(made[1]["type"], "unsupported");
    }
}
