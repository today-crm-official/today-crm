//! Настройки загрузки таблицы. Неизвестный ключ —
//! ошибка: опечатка не должна молча менять смысл. Порядок ключей результата тот же,
//! что у объекта out в Node: настройки уходят в import_plans.settings_json.
use super::sheet::{clean, lower, utf16};
use serde_json::{Map, Value, json};

const MAX_COLUMN: usize = 200;
const MAX_LIST: usize = 100;
const MAX_TAGS: usize = 50;
const MAX_TEXT: usize = 255;

const NEW_KEYS: [&str; 16] = [
    "pipeline",
    "stages_from",
    "stages",
    "actor",
    "owner",
    "deal_name",
    "stage",
    "tags",
    "price",
    "company",
    "contact",
    "deal_fields",
    "note",
    "skip_values",
    "lost_reason",
    "external_id",
];
const UPDATE_KEYS: [&str; 10] = [
    "actor",
    "find",
    "check_name",
    "stage",
    "create_stage_after",
    "add_tags",
    "contact",
    "skip_closed",
    "skip_values",
    "lost_reason",
];
const COMPANY_KEYS: [&str; 5] = ["name", "inn", "inn_field", "phone", "email"];
const CONTACT_PLAIN: [&str; 5] = ["name", "position", "phone", "email", "match_field"];
const FILL_PLAIN: [&str; 6] = [
    "phone",
    "work_phone",
    "email",
    "email2",
    "email3",
    "position",
];
pub(crate) const FIND_PLAIN: [&str; 4] = ["deal_id", "deal_name", "contact_phone", "contact_email"];

pub(crate) struct Parsed {
    pub settings: Option<Value>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

// /^field:.+/ и /^contact_field:.+/: после приставки хотя бы один знак не конца строки.
pub(crate) fn prefixed(key: &str, prefix: &str) -> bool {
    key.strip_prefix(prefix).is_some_and(|rest| {
        rest.chars()
            .any(|c| !matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
    })
}

struct Check {
    errors: Vec<String>,
}

impl Check {
    fn err(&mut self, key: &str, text: &str) {
        self.errors.push(format!("Настройки, «{key}»: {text}"))
    }
    fn text(&mut self, raw: &Value, key: &str, required: bool, max: usize) -> Option<String> {
        let v = &raw[key];
        if v.is_null() || v == "" {
            if required {
                self.err(key, "обязательный ключ")
            }
            return None;
        }
        let Some(s) = v.as_str() else {
            self.err(key, "нужна строка");
            return None;
        };
        if utf16(s) > max {
            self.err(key, &format!("длиннее {max} знаков"));
            return None;
        }
        Some(s.to_owned())
    }
    fn column(&mut self, value: &Value, where_: &str) -> Option<String> {
        let Some(s) = value
            .as_str()
            .filter(|s| !s.trim_matches(crate::space).is_empty())
        else {
            self.err(where_, "нужно название колонки таблицы");
            return None;
        };
        if utf16(s) > MAX_COLUMN {
            self.err(
                where_,
                &format!("название колонки длиннее {MAX_COLUMN} знаков"),
            );
            return None;
        }
        Some(s.to_owned())
    }
    fn str_list(&mut self, value: &Value, max: usize, where_: &str) -> Option<Vec<String>> {
        let Some(list) = value.as_array() else {
            self.err(where_, "нужен список строк");
            return None;
        };
        if list.len() > max {
            self.err(where_, &format!("в списке больше {max} значений"));
            return None;
        }
        if list
            .iter()
            .any(|v| v.as_str().is_none_or(|s| utf16(s) > MAX_TEXT))
        {
            self.err(where_, &format!("значения — строки до {MAX_TEXT} знаков"));
            return None;
        }
        Some(
            list.iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect(),
        )
    }
    // Названия этапов и тегов: невидимое убирается, пустое — ошибка, повтор без учёта регистра — тоже.
    fn names(&mut self, key: &str, list: Option<Vec<String>>, dupes: bool) -> Option<Vec<String>> {
        let out: Vec<String> = list?.iter().map(|s| clean(s)).collect();
        if out.iter().any(String::is_empty) {
            self.err(key, "пустое название")
        }
        if dupes {
            let mut seen = std::collections::HashSet::new();
            for v in &out {
                if !seen.insert(lower(v)) {
                    self.err(key, &format!("название «{v}» повторяется"))
                }
            }
        }
        Some(out)
    }
}

fn put(out: &mut Map<String, Value>, key: &str, v: Option<Value>) {
    if let Some(v) = v {
        out.insert(key.into(), v);
    }
}

fn list(v: Vec<String>) -> Value {
    json!(v)
}

pub(crate) fn parse(kind: &Value, raw: &Value) -> Parsed {
    let mut warnings = vec![];
    let kind = kind.as_str().unwrap_or_default();
    if kind != "new_deals" && kind != "update_deals" {
        return Parsed {
            settings: None,
            errors: vec!["kind: new_deals или update_deals".into()],
            warnings,
        };
    }
    let Some(obj) = raw.as_object() else {
        return Parsed {
            settings: None,
            errors: vec!["Настройки: нужен объект".into()],
            warnings,
        };
    };
    let mut c = Check { errors: vec![] };
    let allowed: &[&str] = if kind == "new_deals" {
        &NEW_KEYS
    } else {
        &UPDATE_KEYS
    };
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            c.err(
                key,
                &format!("неизвестный ключ. Допустимые: {}", allowed.join(", ")),
            )
        }
    }
    let mut out = Map::new();
    if obj.contains_key("actor") {
        warnings.push("Настройка «actor» не нужна и игнорируется: правки идут от сотрудника, чьим ключом работает агент".into());
    }
    let present = |k: &str| obj.get(k).is_some_and(|v| !v.is_null());
    if kind == "new_deals" {
        put(
            &mut out,
            "pipeline",
            c.text(raw, "pipeline", true, MAX_TEXT).map(Value::from),
        );
        put(
            &mut out,
            "deal_name",
            c.text(raw, "deal_name", true, MAX_TEXT).map(Value::from),
        );
        put(
            &mut out,
            "stages_from",
            c.text(raw, "stages_from", false, MAX_TEXT).map(Value::from),
        );
        if obj.contains_key("stages") {
            let l = c.str_list(&raw["stages"], MAX_LIST, "stages");
            put(&mut out, "stages", c.names("stages", l, true).map(list));
        }
        put(
            &mut out,
            "owner",
            c.text(raw, "owner", false, MAX_TEXT).map(Value::from),
        );
        put(
            &mut out,
            "lost_reason",
            c.text(raw, "lost_reason", false, 120).map(Value::from),
        );
        if present("stage") {
            let st = &raw["stage"];
            if let Some(s) = st.as_str() {
                out.insert("stage".into(), json!({"default": s}));
            } else if let Some(o) = st.as_object() {
                let mut s = Map::new();
                for k in o.keys() {
                    if !["column", "map", "default"].contains(&k.as_str()) {
                        c.err("stage", &format!("неизвестный ключ «{k}»"))
                    }
                }
                if o.contains_key("column") {
                    put(
                        &mut s,
                        "column",
                        c.column(&o["column"], "stage.column").map(Value::from),
                    );
                }
                if o.contains_key("default") {
                    if let Some(d) = o["default"].as_str() {
                        s.insert("default".into(), d.into());
                    } else {
                        c.err("stage", "default — строка")
                    }
                }
                if o.contains_key("map") {
                    match o["map"].as_object() {
                        None => c.err("stage", "map — объект «значение: этап»"),
                        Some(m) if m.len() > MAX_LIST => {
                            c.err("stage", &format!("в map больше {MAX_LIST} значений"))
                        }
                        Some(m) if m.values().any(|v| !v.is_string()) => {
                            c.err("stage", "в map этапы — строки")
                        }
                        Some(_) => {
                            s.insert("map".into(), o["map"].clone());
                        }
                    }
                }
                out.insert("stage".into(), Value::Object(s));
            } else {
                c.err("stage", "строка или объект {column, map, default}")
            }
        }
        if obj.contains_key("tags") {
            let l = c.str_list(&raw["tags"], MAX_TAGS, "tags");
            let tags = c
                .names("tags", l, false)
                .map(|t| t.into_iter().filter(|s| !s.is_empty()).collect());
            put(&mut out, "tags", tags.map(list));
        }
        if present("price") {
            put(
                &mut out,
                "price",
                c.column(&raw["price"], "price").map(Value::from),
            );
        }
        if present("external_id") {
            put(
                &mut out,
                "external_id",
                c.column(&raw["external_id"], "external_id")
                    .map(Value::from),
            );
        }
        if obj.contains_key("note")
            && let Some(l) = c.str_list(&raw["note"], MAX_LIST, "note")
        {
            let cols: Vec<Value> = l
                .iter()
                .map(|v| c.column(&json!(v), "note").map_or(Value::Null, Value::from))
                .collect();
            out.insert("note".into(), Value::Array(cols));
        }
        if obj.contains_key("company") {
            match raw["company"].as_object() {
                None => c.err("company", "нужен объект"),
                Some(o) => {
                    let mut m = Map::new();
                    for (k, v) in o {
                        if !COMPANY_KEYS.contains(&k.as_str()) {
                            c.err(
                                "company",
                                &format!(
                                    "неизвестный ключ «{k}». Допустимые: {}",
                                    COMPANY_KEYS.join(", ")
                                ),
                            );
                        } else if k == "inn_field" {
                            match v.as_str().filter(|s| !s.is_empty()) {
                                Some(s) => {
                                    m.insert(k.clone(), s.into());
                                }
                                None => {
                                    c.err("company", "inn_field — название своего поля компании")
                                }
                            }
                        } else {
                            put(
                                &mut m,
                                k,
                                c.column(v, &format!("company.{k}")).map(Value::from),
                            );
                        }
                    }
                    out.insert("company".into(), Value::Object(m));
                }
            }
        }
        if obj.contains_key("contact") {
            match raw["contact"].as_object() {
                None => c.err("contact", "нужен объект"),
                Some(o) => {
                    let mut m = Map::new();
                    for (k, v) in o {
                        if k == "match_field" {
                            match v.as_str().filter(|s| !s.is_empty()) {
                                Some(s) => {
                                    m.insert(k.clone(), s.into());
                                }
                                None => {
                                    c.err("contact", "match_field — название своего поля контакта")
                                }
                            }
                        } else if CONTACT_PLAIN.contains(&k.as_str()) || prefixed(k, "field:") {
                            put(
                                &mut m,
                                k,
                                c.column(v, &format!("contact.{k}")).map(Value::from),
                            );
                        } else {
                            c.err("contact", &format!("неизвестный ключ «{k}». Допустимые: name, position, phone, email, field:<своё поле>, match_field"))
                        }
                    }
                    out.insert("contact".into(), Value::Object(m));
                }
            }
        }
        if obj.contains_key("deal_fields") {
            match raw["deal_fields"].as_object() {
                None => c.err("deal_fields", "нужен объект «своё поле сделки: колонка»"),
                Some(o) => {
                    let mut m = Map::new();
                    for (k, v) in o {
                        put(
                            &mut m,
                            k,
                            c.column(v, &format!("deal_fields.{k}")).map(Value::from),
                        );
                    }
                    out.insert("deal_fields".into(), Value::Object(m));
                }
            }
        }
        if obj.contains_key("skip_values") {
            let l = c.str_list(&raw["skip_values"], MAX_LIST, "skip_values");
            put(&mut out, "skip_values", l.map(list));
        }
    } else {
        match raw["find"].as_object() {
            None => c.err(
                "find",
                "обязательный ключ: объект с одним способом поиска и pipelines",
            ),
            Some(o) => {
                let mut find = Map::new();
                let ways: Vec<&String> = o
                    .keys()
                    .filter(|k| FIND_PLAIN.contains(&k.as_str()) || prefixed(k, "contact_field:"))
                    .collect();
                for k in o.keys() {
                    if k != "pipelines" && !ways.contains(&k) {
                        c.err("find", &format!("неизвестный ключ «{k}»"))
                    }
                }
                if ways.len() != 1 {
                    c.err(
                        "find",
                        &format!(
                            "нужен ровно один способ поиска: {} или contact_field:<поле>",
                            FIND_PLAIN.join(", ")
                        ),
                    )
                } else {
                    let way = ways[0];
                    let v = &o[way.as_str()];
                    if way == "deal_id"
                        && let Some(a) = v.as_array()
                    {
                        if a.is_empty() || a.len() > 10 {
                            c.err("find", "deal_id: от 1 до 10 колонок")
                        } else {
                            let cols: Vec<Value> = a
                                .iter()
                                .map(|x| {
                                    c.column(x, "find.deal_id").map_or(Value::Null, Value::from)
                                })
                                .collect();
                            find.insert(way.clone(), Value::Array(cols));
                        }
                    } else {
                        put(
                            &mut find,
                            way,
                            c.column(v, &format!("find.{way}")).map(Value::from),
                        );
                    }
                }
                match o.get("pipelines").and_then(Value::as_array) {
                    Some(p) if !p.is_empty() => {
                        let l = c.str_list(&o["pipelines"], MAX_LIST, "find.pipelines");
                        put(&mut find, "pipelines", l.map(list));
                    }
                    _ => c.err("find", "pipelines: перечислите воронки, где искать сделки"),
                }
                out.insert("find".into(), Value::Object(find));
            }
        }
        if present("check_name") {
            put(
                &mut out,
                "check_name",
                c.column(&raw["check_name"], "check_name").map(Value::from),
            );
        }
        let stage = c.text(raw, "stage", false, MAX_TEXT);
        let after = c.text(raw, "create_stage_after", false, MAX_TEXT);
        if after.is_some() && stage.is_none() {
            c.err("create_stage_after", "нужен stage")
        }
        put(&mut out, "stage", stage.map(Value::from));
        put(&mut out, "create_stage_after", after.map(Value::from));
        if obj.contains_key("add_tags") {
            let l = c.str_list(&raw["add_tags"], MAX_TAGS, "add_tags");
            let tags = c
                .names("add_tags", l, false)
                .map(|t| t.into_iter().filter(|s| !s.is_empty()).collect());
            put(&mut out, "add_tags", tags.map(list));
        }
        put(
            &mut out,
            "lost_reason",
            c.text(raw, "lost_reason", false, 120).map(Value::from),
        );
        if obj.contains_key("skip_closed") {
            match raw["skip_closed"].as_bool() {
                Some(b) => {
                    out.insert("skip_closed".into(), b.into());
                }
                None => c.err("skip_closed", "true или false"),
            }
        }
        if obj.contains_key("skip_values") {
            let l = c.str_list(&raw["skip_values"], MAX_LIST, "skip_values");
            put(&mut out, "skip_values", l.map(list));
        }
        if obj.contains_key("contact") {
            match raw["contact"].as_object() {
                None => c.err("contact", "нужен объект {fill, create_name}"),
                Some(o) => {
                    let mut m = Map::new();
                    for k in o.keys() {
                        if k != "fill" && k != "create_name" {
                            c.err("contact", &format!("неизвестный ключ «{k}»"))
                        }
                    }
                    if o.contains_key("create_name") {
                        put(
                            &mut m,
                            "create_name",
                            c.column(&o["create_name"], "contact.create_name")
                                .map(Value::from),
                        );
                    }
                    if o.contains_key("fill") {
                        match o["fill"].as_object() {
                            None => c.err("contact", "fill — объект «поле контакта: колонка»"),
                            Some(f) => {
                                let mut fill = Map::new();
                                for (k, v) in f {
                                    if FILL_PLAIN.contains(&k.as_str()) || prefixed(k, "field:") {
                                        put(
                                            &mut fill,
                                            k,
                                            c.column(v, &format!("contact.fill.{k}"))
                                                .map(Value::from),
                                        );
                                    } else {
                                        c.err("contact", &format!("fill: неизвестное поле «{k}». Допустимые: phone, work_phone, email, email2, email3, position, field:<своё поле>"))
                                    }
                                }
                                m.insert("fill".into(), Value::Object(fill));
                            }
                        }
                    }
                    out.insert("contact".into(), Value::Object(m));
                }
            }
        }
        let tags = out
            .get("add_tags")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        let contact = out.get("contact");
        let fill = contact.is_some_and(|c| c.get("fill").is_some());
        let create = contact.is_some_and(|c| c.get("create_name").is_some());
        if !out.contains_key("stage") && !tags && !fill && !create {
            c.err(
                "stage",
                "нечего делать: задайте stage, add_tags или contact",
            )
        }
    }
    let errors = c.errors;
    Parsed {
        settings: errors.is_empty().then_some(Value::Object(out)),
        errors,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_deals_order_and_errors() {
        let p = parse(
            &json!("new_deals"),
            &json!({"stage":"Новая","deal_name":"{A}","pipeline":"П","tags":[" a ",""],"actor":"x"}),
        );
        // tags с пустым названием — ошибка
        assert!(p.settings.is_none());
        assert_eq!(p.errors, vec!["Настройки, «tags»: пустое название"]);
        let p = parse(
            &json!("new_deals"),
            &json!({"stage":"Новая","deal_name":"{A}","pipeline":"П","tags":[" a "]}),
        );
        assert_eq!(
            serde_json::to_string(&p.settings.unwrap()).unwrap(),
            r#"{"pipeline":"П","deal_name":"{A}","stage":{"default":"Новая"},"tags":["a"]}"#
        );
    }

    #[test]
    fn update_needs_work() {
        let p = parse(
            &json!("update_deals"),
            &json!({"find":{"deal_id":"Сделка","pipelines":["П"]}}),
        );
        assert_eq!(
            p.errors,
            vec!["Настройки, «stage»: нечего делать: задайте stage, add_tags или contact"]
        );
        let p = parse(
            &json!("update_deals"),
            &json!({"find":{"deal_id":"Сделка","pipelines":["П"]},"contact":{"fill":{}}}),
        );
        assert!(p.settings.is_some());
    }

    // Справка — то, по чему агент пишет настройки: пример, который не проходит, сломал бы каждую загрузку.
    #[test]
    fn help_examples_pass() {
        let examples: Vec<Value> = crate::entities::transfer::HELP
            .lines()
            .filter(|l| l.starts_with('{'))
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let kinds: Vec<&Value> = examples.iter().map(|e| &e["kind"]).collect();
        assert_eq!(kinds, ["new_deals", "update_deals"]);
        let done: Vec<Value> = examples
            .iter()
            .map(|e| {
                let p = parse(&e["kind"], &e["settings"]);
                assert!(p.errors.is_empty() && p.warnings.is_empty(), "{e}");
                // Прежний ключ actor не мешает и только предупреждает.
                let mut old = e["settings"].clone();
                old["actor"] = "import@example.test".into();
                let legacy = parse(&e["kind"], &old);
                assert!(legacy.errors.is_empty());
                assert_eq!(legacy.warnings.len(), 1);
                assert!(legacy.warnings[0].contains("actor"));
                assert_eq!(legacy.settings, p.settings);
                p.settings.unwrap()
            })
            .collect();
        assert_eq!(done[0]["stage"]["map"]["написали"], "Написали в холод");
        assert_eq!(
            done[1]["find"]["deal_id"],
            json!(["Сделка в воронке 1", "Сделка в воронке 2"])
        );
    }

    fn refused(kind: &str, raw: Value, parts: &[&str]) {
        let p = parse(&json!(kind), &raw);
        assert!(p.settings.is_none(), "{raw}");
        assert!(
            p.errors.iter().any(|e| parts.iter().all(|x| e.contains(x))),
            "{parts:?}: {:?}",
            p.errors
        );
    }

    #[test]
    fn errors_name_the_key() {
        let typo = json!({"deal_name":"{A}","pipelin":"x"});
        refused("new_deals", typo.clone(), &["«pipelin»"]);
        refused("new_deals", typo, &["«pipeline»", "обязательный"]);
        refused(
            "update_deals",
            json!({"find":{"deal_id":"A","deal_name":"B","pipelines":["П"]},"stage":"x"}),
            &["ровно один способ"],
        );
        refused(
            "update_deals",
            json!({"find":{"deal_id":"A"},"stage":"x"}),
            &["pipelines"],
        );
        refused(
            "new_deals",
            json!({"pipeline":"П","deal_name":"{A}","contact":{"naem":"x"}}),
            &["«contact»", "naem"],
        );
        refused("x", json!({}), &["kind"]);
    }

    fn new_deals(extra: Value) -> Parsed {
        let mut raw = json!({"pipeline":"П","deal_name":"{A}"});
        for (k, v) in extra.as_object().unwrap() {
            raw[k] = v.clone();
        }
        parse(&json!("new_deals"), &raw)
    }

    #[test]
    fn stage_text_is_the_default_stage() {
        let short = new_deals(json!({"stage":"Новая"})).settings.unwrap();
        let long = new_deals(json!({"stage":{"default":"Новая"}}));
        assert_eq!(Some(short), long.settings);
    }

    #[test]
    fn sizes_are_limited() {
        for (extra, key) in [
            (json!({"price":"я".repeat(201)}), "«price»"),
            (json!({"skip_values":vec!["x"; 101]}), "«skip_values»"),
            (json!({"tags":vec!["x"; 51]}), "«tags»"),
        ] {
            let p = new_deals(extra);
            assert!(p.settings.is_none() && p.errors[0].contains(key), "{key}");
        }
        assert!(
            new_deals(json!({"price":"я".repeat(200)}))
                .errors
                .is_empty()
        );
    }

    #[test]
    fn external_id_is_a_column_of_new_deals() {
        let p = new_deals(json!({"external_id":"ID"}));
        assert!(p.errors.is_empty());
        assert_eq!(p.settings.unwrap()["external_id"], "ID");
        let none = new_deals(json!({})).settings.unwrap();
        assert!(none.get("external_id").is_none());
        for bad in [
            json!(""),
            json!("  "),
            json!(5),
            json!(["ID"]),
            json!("x".repeat(201)),
        ] {
            let p = new_deals(json!({"external_id": bad}));
            assert!(p.settings.is_none(), "{bad}");
            assert!(p.errors[0].contains("«external_id»"), "{:?}", p.errors);
        }
        refused(
            "update_deals",
            json!({"find":{"deal_id":"ID","pipelines":["Продажи"]},"stage":"x","external_id":"ID"}),
            &["«external_id»", "неизвестный ключ"],
        );
    }
}
