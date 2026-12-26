use super::*;
use chrono::NaiveDate;
use regex::Regex;
use std::sync::LazyLock;

pub fn truth(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}
pub fn js_string(v: &Value) -> String {
    match v {
        Value::Object(_) => "[object Object]".into(),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if x.is_null() {
                    String::new()
                } else {
                    js_string(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::String(s) => s.clone(),
        _ => stringify(v),
    }
}
// У прежних клиентов в строке запроса True и False начинаются с заглавной.
pub fn text(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        _ => stringify(v),
    }
}
pub fn each(v: &Value) -> Result<Vec<Value>> {
    if !truth(v) {
        return Ok(vec![]);
    }
    match v {
        Value::Array(a) => Ok(a.clone()),
        Value::Object(m) => Ok(m.keys().cloned().map(Value::String).collect()),
        Value::String(s) => Ok(s.chars().map(|c| Value::String(c.to_string())).collect()),
        _ => Err(format!("нужен список: {}", text(v))),
    }
}
pub fn need<'a>(a: &'a Value, k: &str) -> Result<&'a Value> {
    a.get(k).ok_or_else(|| format!("{k}: нужно значение"))
}
pub fn int(v: &Value, k: &str) -> Result<i64> {
    let n = match v {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Number(n) => n.as_f64().map(|f| f as i64),
        Value::String(s) => s.trim_matches(crm_core::space).parse().ok(),
        _ => None,
    };
    n.filter(|i| i.unsigned_abs() < (1 << 53))
        .ok_or_else(|| format!("{k}: нужно целое число"))
}
pub fn number(a: &Value, k: &str) -> Result<i64> {
    int(need(a, k)?, k)
}

fn moscow(s: &str) -> Option<i64> {
    static DATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:([0-9]{4})-([0-9]{1,2})-( ?[0-9]{1,2})(?:\s+([0-9]{1,2}):([0-9]{1,2})(?::([0-9]{1,2}))?)?|( ?[0-9]{1,2})\.([0-9]{1,2})\.([0-9]{4}))$").unwrap()
    });
    let c = DATE.captures(s)?;
    let (year, month, day) = if c.get(1).is_some() {
        (1, 2, 3)
    } else {
        (9, 8, 7)
    };
    let num = |n| {
        c.get(n)
            .map_or("0", |m| m.as_str())
            .trim()
            .parse::<u32>()
            .ok()
    };
    if num(year)? == 0 || c[day].len() > 2 {
        return None;
    }
    Some(
        NaiveDate::from_ymd_opt(num(year)? as i32, num(month)?, num(day)?)?
            .and_hms_opt(num(4)?, num(5)?, num(6)?)?
            .and_utc()
            .timestamp()
            - 10800,
    )
}
pub fn unix(v: &Value) -> Result<Option<f64>> {
    if v.is_null() || v == "" {
        return Ok(None);
    }
    if let Some(b) = v.as_bool() {
        return Ok(Some(if b { 1. } else { 0. }));
    }
    if let Some(n) = v.as_f64() {
        return Ok(Some(n.trunc()));
    }
    let raw = text(v);
    let s = raw.trim_matches(crm_core::space);
    if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) {
        return Ok(s.parse().ok());
    }
    moscow(s)
        .map(|i| Some(i as f64))
        .ok_or_else(|| format!("не понял дату: {raw}"))
}
fn timestamp(v: &Value) -> Result<String> {
    Ok(unix(v)?.map_or_else(
        || "None".into(),
        |n| ryu_js::Buffer::new().format(n).to_owned(),
    ))
}

#[derive(Default)]
pub struct Query(Vec<(String, String)>);
impl Query {
    pub fn suffix(&self) -> String {
        let mut s = url::form_urlencoded::Serializer::new(String::new());
        s.extend_pairs(self.0.iter().filter(|(_, v)| !v.is_empty()));
        let qs = s.finish();
        if qs.is_empty() { qs } else { format!("?{qs}") }
    }
    pub fn put(&mut self, k: &str, v: impl ToString) {
        self.0.push((k.into(), v.to_string()));
    }
    pub fn arg(&mut self, k: &str, v: &Value) {
        if !v.is_null() {
            self.put(k, text(v));
        }
    }
    pub fn start_pages(&mut self, path: &str) {
        self.0.retain(|(k, _)| k != "page");
        if !self.0.iter().any(|(k, _)| k == "limit") {
            self.put("limit", if path == "/events" { 100 } else { 250 });
        }
    }
    pub fn page(&mut self, n: usize) {
        if n > 1 {
            self.0.pop();
        }
        self.put("page", n);
    }
    pub fn paging(&mut self, a: &Value) {
        self.arg("page", &a["page"]);
        self.put(
            "limit",
            if a["limit"].is_null() {
                String::new()
            } else {
                text(&a["limit"])
            },
        );
    }
    pub fn ids(&mut self, k: &str, v: &Value) {
        if v.is_null() {
            return;
        }
        let key = format!("{k}[]");
        if let Some(items) = v.as_array() {
            for i in items {
                self.put(&key, text(i));
            }
        } else {
            self.put(&key, text(v));
        }
    }
    pub fn filters(&mut self, a: &Value, names: &[&str]) {
        for k in names {
            if truth(&a[*k]) {
                self.put(&format!("filter[{k}]"), text(&a[*k]));
            }
        }
    }
    pub fn filter_ids(&mut self, a: &Value, names: &[&str]) {
        for k in names {
            let key = if *k == "ids" { "id" } else { k };
            self.ids(&format!("filter[{key}]"), &a[*k]);
        }
    }
    pub fn range(&mut self, a: &Value, k: &str, prefix: &str) -> Result<()> {
        for end in ["from", "to"] {
            let v = &a[format!("{k}_{end}")];
            if !v.is_null() {
                self.put(&format!("filter[{prefix}][{end}]"), timestamp(v)?);
            }
        }
        Ok(())
    }
    fn array(&mut self, key: &str, v: &Value) -> Result<()> {
        for i in each(v)? {
            self.arg(key, &i);
        }
        Ok(())
    }
    pub fn with(&mut self, options: &[(&str, bool)]) {
        let s = options
            .iter()
            .filter_map(|(k, b)| b.then_some(*k))
            .collect::<Vec<_>>()
            .join(",");
        self.put("with", s);
    }
    pub fn leads(&mut self, a: &Value, aggregate: bool) -> Result<()> {
        self.arg("query", &a["query"]);
        self.filter_ids(a, &["pipeline_id"]);
        for (i, s) in each(&a["statuses"])?.iter().enumerate() {
            let prefix = format!("filter[statuses][{i}]");
            self.put(
                &format!("{prefix}[pipeline_id]"),
                text(need(s, "pipeline_id")?),
            );
            if truth(&s["status_id"]) {
                self.put(&format!("{prefix}[status_id]"), text(&s["status_id"]));
            }
        }
        if !aggregate {
            self.filter_ids(a, &["ids"]);
        }
        self.filter_ids(a, &["responsible_user_id", "created_by"]);
        for end in ["from", "to"] {
            self.arg(&format!("filter[price][{end}]"), &a[format!("price_{end}")]);
        }
        let ranges = if aggregate {
            ["created", "updated", "closed"]
        } else {
            ["updated", "created", "closed"]
        };
        for k in ranges {
            self.range(a, k, &format!("{k}_at"))?;
        }
        for k in ["tags", "sources"] {
            self.array(&format!("filter[{k}][]"), &a[k])?;
        }
        if truth(&a["custom_fields"]) {
            for (id, v) in a["custom_fields"]
                .as_object()
                .ok_or("custom_fields: нужен объект")?
            {
                let key = format!("filter[custom_fields][{id}]");
                if v.is_array() {
                    self.ids(&key, v);
                } else {
                    self.put(&key, text(v));
                }
            }
        }
        self.filters(a, &["tasks", "preset", "name"]);
        self.filter_ids(a, &["contact_id", "company_id", "updated_by"]);
        if !aggregate && truth(&a["order_by"]) {
            self.arg(
                &format!("order[{}]", text(&a["order_by"])),
                a.get("order").unwrap_or(&json!("asc")),
            );
        }
        let mut with = if aggregate { vec![] } else { each(&a["with"])? };
        if truth(&a["only_deleted"]) {
            with.push(json!("only_deleted"));
        }
        self.put("with", with.iter().map(text).collect::<Vec<_>>().join(","));
        Ok(())
    }
    pub fn tasks(&mut self, a: &Value, aggregate: bool) -> Result<()> {
        if !aggregate {
            self.filters(a, &["entity_type"]);
            self.filter_ids(a, &["entity_id"]);
        }
        if !a["is_completed"].is_null() {
            self.put("filter[is_completed]", u8::from(truth(&a["is_completed"])));
        }
        if aggregate {
            self.filters(a, &["entity_type"]);
        }
        self.arg("query", &a["query"]);
        self.filters(a, &["state"]);
        self.filter_ids(
            a,
            &["ids", "responsible_user_id", "created_by", "pipeline_id"],
        );
        self.filters(a, &["status_id"]);
        self.array("filter[task_type][]", &a["task_type"])?;
        if truth(&a["is_important"]) {
            self.put("filter[is_important]", 1);
        }
        self.range(a, "created", "created_at")?;
        self.range(a, "due", "complete_till")?;
        self.range(a, "completed", "completed_at")?;
        if !aggregate {
            self.with(&[
                ("only_deleted", truth(&a["only_deleted"])),
                ("checklist", truth(&a["with_checklist"])),
            ]);
        }
        Ok(())
    }
    pub fn entities(&mut self, a: &Value, aggregate: bool) -> Result<()> {
        self.arg("query", &a["query"]);
        if !aggregate {
            self.filter_ids(a, &["ids"]);
        }
        self.filter_ids(a, &["responsible_user_id"]);
        self.array("filter[tags][]", &a["tags"])?;
        self.filters(a, &["preset"]);
        self.range(a, "created", "created_at")?;
        if !aggregate {
            self.with(&[
                ("leads", truth(&a["with_leads"])),
                ("only_deleted", truth(&a["only_deleted"])),
            ]);
        }
        Ok(())
    }
    pub fn unsorted(&mut self, a: &Value) -> Result<()> {
        self.arg("query", &a["query"]);
        self.filter_ids(a, &["pipeline_id"]);
        self.filters(a, &["state", "source"]);
        self.range(a, "created", "created_at")?;
        self.range(a, "resolved", "resolved_at")
    }
    pub fn aggregate(&mut self, a: &Value) -> Result<()> {
        let entity = need(a, "entity")?;
        self.arg("entity", entity);
        self.paging(a);
        self.array("group_by[]", &a["group_by"])?;
        if !a["tz_offset"].is_null() {
            self.put("tz_offset", number(a, "tz_offset")?);
        }
        let empty = json!({});
        let f = if truth(&a["filter"]) {
            &a["filter"]
        } else {
            &empty
        };
        if !f.is_object() {
            return Err("filter: нужен объект".into());
        }
        match entity.as_str() {
            Some("leads") => self.leads(f, true),
            Some("tasks") => self.tasks(f, true),
            Some("contacts" | "companies") => self.entities(f, true),
            _ => self.unsorted(f),
        }
    }
    pub fn reports(&mut self, a: &Value, stage: bool) -> Result<()> {
        if stage {
            self.put("pipeline_id", number(a, "pipeline_id")?);
        } else {
            self.ids("pipeline_id", &a["pipeline_id"]);
        }
        for k in ["from", "to"] {
            let v = &a[k];
            if v.is_null() || (!stage && v == "") {
                continue;
            }
            let raw = text(v);
            let s = raw.trim_matches(crm_core::space);
            // Индексы строки и её длина считаются в единицах UTF-16.
            let mut units = s.encode_utf16();
            if !stage && units.nth(4) == Some(45) && units.nth(2) == Some(45) && units.count() == 2
            {
                self.put(k, s);
            } else {
                self.put(k, timestamp(v)?);
            }
        }
        self.ids("responsible_user_id", &a["responsible_user_id"]);
        if !stage && truth(&a["abandon_days"]) {
            self.put("abandon_days", number(a, "abandon_days")?);
        }
        Ok(())
    }
}

#[test]
fn dates_and_integer_bounds() {
    assert_eq!(moscow("1970-1-1 3:00"), Some(0));
    assert_eq!(moscow("1.1.1970"), Some(-10800));
    assert_eq!(moscow("2026-02-30"), None);
    assert_eq!(int(&json!(-1.7), "id").unwrap(), -1);
    assert!(int(&json!(1e300), "id").is_err());
}

#[test]
fn dates_like_node() {
    for (args, expected) in crate::node_answers::of("unix") {
        let raw = if args[0]["$undefined"] == 1 {
            &Value::Null
        } else {
            &args[0]
        };
        match unix(raw) {
            Ok(n) => assert_eq!(n, expected.as_f64(), "{args:?}"),
            Err(e) => assert_eq!(e, expected["error"], "{args:?}"),
        }
    }
}
