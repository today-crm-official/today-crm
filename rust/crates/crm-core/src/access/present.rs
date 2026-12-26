use super::*;
use crate::{
    space,
    sql::{duplicates::phone, mask},
};
use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Deal,
    Contact,
    Company,
    Task,
    Checklist,
    Lead,
    Activity,
    Journal,
    Note,
    Communication,
    Attachment,
    User,
}
use Kind::*;
const DETAILS: &[&str] = &["phone", "work_phone", "email", "email2", "email3"];
const HIDDEN: &str = "скрыто";
fn set(v: &mut Value, keys: &[&str], value: Value) {
    for &k in keys {
        if let Some(field) = v.get_mut(k) {
            *field = value.clone()
        }
    }
}
fn masked(v: &mut Value, keys: &[&str]) {
    for &k in keys {
        if let Some(s) = v[k].as_str() {
            v[k] = mask(s).into()
        }
    }
}
fn remove(v: &mut Value, key: &str) -> Option<Value> {
    v.as_object_mut()?.shift_remove(key)
}
fn has(v: &Value, k: &str) -> bool {
    v.get(k).is_some()
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn event(s: &str) -> String {
    static FIELD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^Поле «([^»]+)»([^:]*):").unwrap());
    static API: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^ через API \(«[^»]*»\)$").unwrap());
    if let Some(m) = FIELD.captures(s)
        && messenger(&m[1])
    {
        return format!(
            "Поле «{}» изменено{}",
            &m[1],
            if API.is_match(&m[2]) { &m[2] } else { "" }
        );
    }
    mask(s)
}
fn addresses(row: &Value) -> bool {
    ["recording_url", "external_files_json", "meta_json"]
        .iter()
        .any(|k| has(row, k))
}
fn needs_thread(row: &Value) -> bool {
    has(row, "conv_key")
        || (row["kind"] == "message"
            && !has(row, "thread")
            && !row["integration_id"].is_null()
            && !text(&row["channel"]).is_empty()
            && !text(&row["peer"]).is_empty())
}
fn mail_view(raw: &str, details: bool) -> Value {
    let Ok(meta) = crate::json::stored(raw) else {
        return Value::Null;
    };
    if !meta.is_object() && !meta.is_array() {
        return Value::Null;
    }
    let one = |v: &Value| {
        (v.is_object()||v.is_array()).then(||json!({"name":text(&v["name"]),"address":if details{text(&v["address"])}else{HIDDEN}}))
    };
    let many = |k: &str| list(&meta[k]).iter().filter_map(one).collect::<Vec<_>>();
    json!({"from":one(&meta["from"]),"to":many("to"),"cc":many("cc")})
}
// Только для строк без столбца conv_key. Секрет Node хранит в виде текста hex, ключом служат все 64 байта.
fn thread(secret: &str, link: i64, channel: &str, peer: &str) -> String {
    static SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"@[a-zA-Z0-9_.-]+$").unwrap());
    let peer = peer.trim_matches(space);
    let number = if matches!(channel, "telegram" | "email") && !peer.starts_with('+') {
        None
    } else {
        SUFFIX
            .replace(peer, "")
            .split([',', ';', '/', '\n'])
            .find_map(phone)
    };
    let identity = number.map_or_else(|| peer.to_owned(), |n| format!("phone:{n}"));
    // HMAC-SHA256 (RFC 2104). Внешний идентификатор Node берёт из первых 22 знаков base64url.
    let mut key = [0u8; 64];
    if secret.len() > 64 {
        key[..32].copy_from_slice(&Sha256::digest(secret))
    } else {
        key[..secret.len()].copy_from_slice(secret.as_bytes())
    }
    let inner = Sha256::new()
        .chain_update(key.map(|b| b ^ 0x36))
        .chain_update(format!("{link}\n{channel}\n{identity}"))
        .finalize();
    let mac = Sha256::new()
        .chain_update(key.map(|b| b ^ 0x5c))
        .chain_update(inner)
        .finalize();
    BASE64_URL_SAFE_NO_PAD.encode(mac)[..22].into()
}

impl Policy<'_> {
    fn full(&self) -> bool {
        !self.role.guest()
            && self.can(SEE_CONTACT_DETAILS)
            && self.can(SEE_NOTES)
            && self.can(SEE_FILES)
            && self.hidden.is_empty()
    }
    fn omit(&self, k: Kind) -> bool {
        (matches!(k, Activity | Note | Communication | Journal | Checklist) && !self.can(SEE_NOTES))
            || (k == Attachment && !self.can(SEE_FILES))
    }
    fn masked_text(&self, v: &Value) -> String {
        if self.can(SEE_CONTACT_DETAILS) {
            text(v).into()
        } else {
            mask(text(v))
        }
    }
    fn communication(&self, v: &mut Value) -> Result<()> {
        if needs_thread(v) {
            let stored = remove(v, "conv_key");
            if let Some(id) = v["integration_id"].as_i64()
                && !has(v, "thread")
                && matches!(text(&v["kind"]), "message" | "email")
            {
                if let Some(key) = stored {
                    if !text(&key).is_empty() {
                        v["thread"] = key
                    }
                } else if let Some(secret) = self
                    .db
                    .prepare_cached(
                        "SELECT value FROM app_settings WHERE key='comms_thread_secret'",
                    )?
                    .query_row([], |r| r.get::<_, String>(0))
                    .optional()?
                    .filter(|s| !s.is_empty())
                {
                    v["thread"] = thread(&secret, id, text(&v["channel"]), text(&v["peer"])).into()
                }
            }
        }
        let details = self.can(SEE_CONTACT_DETAILS);
        if !details {
            masked(v, &["subject", "body", "error_text", "thread_subject"]);
            if !text(&v["peer"]).is_empty() {
                v["peer"] = HIDDEN.into()
            }
        }
        if let Some(url) = remove(v, "recording_url") {
            v["has_recording"] = (!text(&url).is_empty()).into()
        }
        if let Some(raw) = remove(v, "external_files_json") {
            let files: Vec<Value> = if self.can(SEE_FILES) {
                serde_json::from_str(text(&raw)).unwrap_or_default()
            } else {
                vec![]
            };
            let public=files.iter().enumerate().map(|(n,f)|{
                let size=f["size"].as_f64().filter(|n|n.fract()==0.0 && n.abs()<=9_007_199_254_740_991.0).map(|n|n as i64);
                json!({"n":n, "name":self.masked_text(&f["name"]), "mime":text(&f["mime"]), "size":size})
            }).collect();
            v["external_files"] = Value::Array(public);
        }
        if let Some(meta) = remove(v, "meta_json") {
            v["mail"] = if v["kind"] == "email" {
                mail_view(text(&meta), details)
            } else {
                Value::Null
            }
        }
        remove(v, "thread_key");
        Ok(())
    }
    fn hide_fields(&self, v: &mut Value) {
        if self.hidden.is_empty() {
            return;
        }
        let hidden = |key: &str| self.hidden.iter().any(|n| n.to_string() == key);
        if let Some(fields) = v.get_mut("custom_fields").and_then(Value::as_array_mut) {
            for f in fields {
                if f["id"].as_i64().is_some_and(|id| self.hidden.contains(&id))
                    || hidden(text(&f["id"]))
                {
                    f["value"] = "".into()
                }
            }
        }
        for key in ["custom", "custom_values"] {
            let Some(values) = v.get_mut(key) else {
                continue;
            };
            let raw = key == "custom_values" && values.is_string();
            let mut parsed;
            let data = if raw {
                parsed = serde_json::from_str(text(values)).unwrap_or(json!({}));
                &mut parsed
            } else {
                &mut *values
            };
            if key == "custom_values"
                && let Some(array) = data.as_array()
            {
                *data = Value::Object(
                    array
                        .iter()
                        .enumerate()
                        .map(|(i, x)| (i.to_string(), x.clone()))
                        .collect(),
                )
            }
            if let Some(map) = data.as_object_mut() {
                map.retain(|k, _| !hidden(k));
                if raw {
                    // JSON.stringify перечисляет числовые ключи по возрастанию.
                    let mut keys: Vec<_> = map.keys().collect();
                    keys.sort_by_key(|s| s.parse::<u32>().unwrap_or(u32::MAX));
                    let fields = keys
                        .iter()
                        .map(|k| format!("{}:{}", json!(k), map[*k]))
                        .collect::<Vec<_>>()
                        .join(",");
                    *values = format!("{{{fields}}}").into()
                }
            }
        }
    }
    pub fn present(&self, k: Kind, mut row: Value) -> Result<Value> {
        if !row.is_object() {
            return Ok(row);
        }
        if self.omit(k) {
            return Ok(Value::Null);
        }
        if self.full() {
            match k {
                Communication if addresses(&row) || needs_thread(&row) => {
                    self.communication(&mut row)?
                }
                Deal if list(&row["communications"])
                    .iter()
                    .any(|r| addresses(r) || needs_thread(r)) =>
                {
                    self.nested(&mut row, "communications", Communication)?
                }
                _ => {}
            }
            return Ok(row);
        }
        let details = self.can(SEE_CONTACT_DETAILS);
        let notes = self.can(SEE_NOTES);
        let v = &mut row;
        remove(v, "__proto__");
        if !self.can(SEE_FILES) && matches!(k, Task | Communication | Note) {
            set(v, &["attachments"], json!([]));
            set(v, &["attachments_json"], json!("[]"))
        }
        match k {
            Deal | Contact | Company => {
                if k == Deal {
                    if !details {
                        set(v, &["company_phone", "company_email"], json!(""));
                        masked(
                            v,
                            &[
                                "contact_name",
                                "contact_names",
                                "company_name",
                                "match_contact",
                                "last_communication_text",
                            ],
                        );
                    }
                    if !notes {
                        set(v, &["last_communication_text"], json!(""));
                        set(v, &["last_communication_kind", "comms_unseen"], Value::Null)
                    }
                    self.nested(v, "notes", Note)?;
                    self.nested(v, "communications", Communication)?;
                } else {
                    if !details {
                        set(v, DETAILS, json!(""));
                        masked(
                            v,
                            &["name", "first_name", "last_name", "company_name", "notes"],
                        );
                    }
                    if !notes {
                        set(v, &["notes"], json!(""));
                        set(v, &["comms_chat"], Value::Null)
                    }
                    self.hide_fields(v);
                    self.nested(v, "deals", Deal)?;
                    self.nested(v, "timeline_notes", Note)?;
                }
                for (key, kind) in [
                    ("contacts", Contact),
                    ("tasks", Task),
                    ("activity", Activity),
                    ("attachments", Attachment),
                ] {
                    self.nested(v, key, kind)?
                }
                if !notes {
                    set(v, &["activity_total"], json!(0))
                }
            }
            Task => {
                if !details {
                    set(v, &["contact_phone"], json!(""));
                    masked(
                        v,
                        &[
                            "title",
                            "completion_result",
                            "contact_name",
                            "deal_contact_name",
                            "company_name",
                            "deal_company_name",
                            "name",
                        ],
                    );
                }
                if !notes {
                    set(v, &["checklist_total", "checklist_done"], json!(0))
                }
            }
            Communication => self.communication(v)?,
            User if self.role.guest() => {
                remove(v, "email");
            }
            Lead if !details => {
                set(v, &["phone", "email", "peer_key"], json!(""));
                masked(v, &["message", "title", "contact_name", "company_name"])
            }
            Checklist if !details => masked(v, &["text"]),
            Note if !details => masked(v, &["body"]),
            Attachment if !details => masked(v, &["entity_name"]),
            Activity | Journal if !details => {
                if let Some(s) = v["event"].as_str() {
                    v["event"] = event(s).into()
                }
                if k == Journal {
                    masked(v, &["entity_name"])
                }
            }
            _ => {}
        }
        Ok(row)
    }
    fn nested(&self, v: &mut Value, key: &str, k: Kind) -> Result<()> {
        if let Some(rows) = v.get_mut(key).and_then(Value::as_array_mut) {
            *rows = self.present_all(k, std::mem::take(rows))?
        }
        Ok(())
    }
    pub fn present_all(&self, k: Kind, rows: Vec<Value>) -> Result<Vec<Value>> {
        // Полная видимость в Node обходит массив только при наличии адресов сервиса.
        if self.full() && (k != Communication || !rows.iter().any(addresses)) {
            return Ok(rows);
        }
        rows.into_iter()
            .map(|row| self.present(k, row))
            .filter(|r| !matches!(r, Ok(Value::Null)))
            .collect()
    }
    pub fn present_page(&self, k: Kind, mut page: Value) -> Result<Value> {
        if self.full() && (k != Communication || !list(&page["items"]).iter().any(addresses)) {
            return Ok(page);
        }
        if self.omit(k) {
            return Ok(json!({"items":[],"total":0}));
        }
        self.nested(&mut page, "items", k)?;
        Ok(json!({"items":page["items"],"total":page["total"]}))
    }
    pub fn drop_hidden(&self, mut body: Value, old: &Value) -> Value {
        if !self.can(SEE_CONTACT_DETAILS) {
            for key in DETAILS {
                remove(&mut body, key);
            }
            let mut dropped = vec![];
            for key in ["name", "first_name", "last_name"] {
                if let Some(s) = old[key].as_str()
                    && let shown = mask(s)
                    && shown != s
                    && body[key] == shown
                {
                    remove(&mut body, key);
                    dropped.push(key);
                }
            }
            if has(&body, "first_name") || has(&body, "last_name") {
                for key in dropped {
                    if key != "name" {
                        body[key] = old[key].clone()
                    }
                }
            }
        }
        if !self.can(SEE_NOTES) {
            remove(&mut body, "notes");
        }
        body
    }
    pub fn keep_hidden_text<'a>(
        &self,
        old: &'a str,
        new: &'a str,
    ) -> std::result::Result<&'a str, &'static str> {
        if !self.can(SEE_CONTACT_DETAILS) {
            let shown = mask(old);
            if shown != old {
                if shown.trim_matches(space) == new.trim_matches(space) {
                    return Ok(old);
                }
                if new.contains(HIDDEN) {
                    return Err("В тексте есть скрытые контактные данные — правка недоступна");
                }
            }
        }
        Ok(new)
    }
    pub fn may_write_field(&self, id: i64, previous: Option<&str>) -> bool {
        !self.hidden.contains(&id) || previous.is_none_or(str::is_empty)
    }
    pub fn hidden_duplicate_keys(&self) -> &'static [&'static str] {
        if self.can(SEE_CONTACT_DETAILS) {
            &[]
        } else {
            &["phone", "email"]
        }
    }
    pub fn search_terms(&self, q: &str) -> String {
        if self.can(SEE_CONTACT_DETAILS) {
            return q.to_owned();
        }
        q.split(space)
            .filter(|s| {
                !s.contains(['@', '_', '%'])
                    && !s.chars().any(crate::sql::search::number)
                    && s.chars().any(crate::sql::search::letter)
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
    pub fn search_columns<'a>(&self, lead: bool, columns: &[&'a str]) -> Vec<&'a str> {
        let hidden = if lead { &DETAILS[..1] } else { DETAILS };
        columns
            .iter()
            .copied()
            .filter(|s| self.can(SEE_CONTACT_DETAILS) || (!hidden.contains(s) && *s != "email"))
            .collect()
    }
    pub fn search_types(&self, k: Search, texts: bool) -> Vec<&'static str> {
        let mut types = vec![];
        match k {
            Search::Task => {
                types.push("task");
                for kind in [Search::Deal, Search::Contact, Search::Company] {
                    types.extend(self.search_types(kind, false))
                }
            }
            Search::Deal => {
                types.push("deal");
                if texts {
                    types.push("deal_text");
                    if self.can(SEE_NOTES) {
                        types.extend(["note", "communication"])
                    }
                }
            }
            Search::Contact | Search::Company => {
                let (name, details, notes) = if k == Search::Contact {
                    ("contact", "contact_details", "contact_notes")
                } else {
                    ("company", "company_details", "company_notes")
                };
                types.push(name);
                if self.can(SEE_CONTACT_DETAILS) {
                    types.push(details)
                }
                if texts && self.can(SEE_NOTES) {
                    types.push(notes)
                }
            }
        }
        types
    }
    pub fn masked_name_sql(&self, column: &'static str) -> String {
        if self.can(SEE_CONTACT_DETAILS) {
            column.to_owned()
        } else {
            format!(
                "(CASE WHEN {column} GLOB '*[0-9@]*' THEN mask_details({column}) ELSE {column} END)"
            )
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Search {
    Task,
    Deal,
    Contact,
    Company,
}
pub fn search_nothing(asked: &str, terms: &str) -> bool {
    !asked.trim_matches(space).is_empty() && terms.trim_matches(space).is_empty()
}
/// Имена в журнале доступа разделены только перед следующим знаком изменения.
/// В самом названии воронки может быть запятая.
pub fn mask_pipelines(event: &str, names: Option<&[String]>) -> String {
    let Some(names) = names else {
        return event.to_owned();
    };
    let label = "воронки: ";
    let at = if event.starts_with(label) {
        0
    } else if let Some(i) = event.find(": воронки: ") {
        i + 2
    } else {
        return event.to_owned();
    };
    let (head, mut tail) = event.split_at(at + label.len());
    let mut result = head.to_owned();
    loop {
        let end = [", + ", ", − "]
            .iter()
            .filter_map(|s| tail.find(s))
            .min()
            .unwrap_or(tail.len());
        let part = &tail[..end];
        if let Some(name) = part.strip_prefix("+ ").or_else(|| part.strip_prefix("− ")) {
            result.push_str(&part[..part.len() - name.len()]);
            result.push_str(if names.iter().any(|n| n == name) {
                name
            } else {
                "скрытая воронка"
            });
        } else {
            result.push_str("скрытая воронка")
        }
        if end == tail.len() {
            break;
        }
        tail = &tail[end + 2..];
        result.push_str(", ");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn masks() {
        assert_eq!(
            thread(&"1".repeat(64), 8, "whatsapp", "+7 (916) 123-45-67@c.us"),
            "hal1tObE3qZ3VczDV6cR3C"
        );
        assert_eq!(
            event("Поле «Telegram» через API («ключ»): — → @ник"),
            "Поле «Telegram» изменено через API («ключ»)"
        );
        assert_eq!(
            event("Поле «TG» через API («к:л»): — → @ник"),
            "Поле «TG» изменено"
        );
        assert_eq!(
            event("2026-03-01 10:15 1 500 000 ₽ +7 (901) 123-45-67"),
            "2026-03-01 10:15 1 500 000 ₽ скрыто"
        );
    }
    // Ответы сервера Node на случаи прежнего tests/access-present.test.js: функция, видимость роли, вход, ответ.
    #[test]
    fn answers_like_node() -> Result<()> {
        let db = Connection::open_in_memory()?;
        let mut count = 0;
        for line in include_str!("../../fixtures/present.jsonl").lines() {
            let case: Value = serde_json::from_str(line).unwrap();
            let (role, input) = (&case["role"], &case["input"]);
            let kind = if role["guest"] == true {
                "guest"
            } else {
                "staff"
            };
            let p = Policy {
                db: &db,
                role: Role::from_row(3, kind, &role["rights"].to_string(), "all", "all"),
                me: 5,
                scope: Scope::All,
                group: None,
                source: Source::Browser,
                team: vec![],
                pipes: None,
                hidden: serde_json::from_value(role["hidden"].clone()).unwrap_or_default(),
            };
            let kind = || serde_json::from_value(input[0].clone()).unwrap();
            let got = match text(&case["fn"]) {
                "mask" => mask(text(input)).into(),
                "nothing" => search_nothing(text(&input[0]), text(&input[1])).into(),
                "terms" => p.search_terms(text(&input[0])).into(),
                "one" => p.present(kind(), input[1].clone())?,
                "all" => p.present_all(kind(), list(&input[1]).to_vec())?.into(),
                "page" => p.present_page(kind(), input[1].clone())?,
                "drop" => p.drop_hidden(input[1].clone(), &input[2]),
                "types" => {
                    let search = match text(&input[0]) {
                        "task" => Search::Task,
                        "deal" => Search::Deal,
                        "contact" => Search::Contact,
                        _ => Search::Company,
                    };
                    json!(p.search_types(search, input[1]["texts"] != false))
                }
                name => panic!("{name}"),
            };
            assert_eq!(got, case["out"], "{line}");
            count += 1;
        }
        assert_eq!(count, 152);
        Ok(())
    }
    #[test]
    fn closed_fields() -> Result<()> {
        let db = Connection::open_in_memory()?;
        let p = Policy {
            db: &db,
            role: Role::from_row(3, "guest", "[]", "all", "all"),
            me: 4,
            scope: Scope::All,
            group: None,
            source: Source::Browser,
            team: vec![],
            pipes: Some(vec![]),
            hidden: vec![8],
        };
        let body =
            json!({"email":"a@b.test","first_name":"скрыто","last_name":"Иванов","notes":"нет"});
        let old = json!({"first_name":"123456789"});
        assert_eq!(
            p.drop_hidden(body, &old),
            json!({"first_name":"123456789","last_name":"Иванов"})
        );
        assert_eq!(
            p.present(User, json!({"email":"a@b.test","id":9}))?,
            json!({"id":9})
        );
        assert_eq!(
            p.present_page(Note, json!({"items":[{"body":"текст"}],"total":1}))?,
            json!({"items":[],"total":0})
        );
        assert_eq!(p.present(Contact,json!({"custom_fields":[{"id":8,"value":"ник"}],"custom":{"8":"ник"},"custom_values":"{\"8\":123}"}))?,json!({"custom_fields":[{"id":8,"value":""}],"custom":{},"custom_values":"{}"}));
        assert_eq!(p.keep_hidden_text("123456789", " скрыто "), Ok("123456789"));
        assert!(p.keep_hidden_text("123456789", "номер скрыто").is_err());
        assert_eq!(p.keep_hidden_text("123456789", "новый"), Ok("новый"));
        assert_eq!(
            p.search_terms("2026 𝟚 _имя имя@домен.test % --- Иван"),
            "Иван"
        );
        assert_eq!(
            p.search_types(Search::Task, true),
            ["task", "deal", "contact", "company"]
        );
        assert!(!p.may_write_field(8, Some("ник")));
        assert!(p.may_write_field(8, None));
        Ok(())
    }
}
