//! Сотрудники, свои поля, компании и контакты. Запись источника
//! берётся по карте прошлых переносов, иначе склеивается с карточкой с теми же ключами,
//! иначе заводится. Склейка только дописывает пустое; значения, которые база уже держит
//! за другой записью, не пишутся (триггер отменил бы воронку), а попадают в отчёт.
use super::{
    Ctx, Fail, R, alive, bind, cut, first, js, js_order, list, live_row, map_get, map_set, number,
    or, stop, time, trim, truthy,
};
use super::{
    keys::{self, KeyIndex, Keys, Kind, Source},
    phones::{Phones, field_name, filled, mail},
};
use crate::sql::duplicates::{emails, inn, inn_field, person, phone, site};
use indexmap::IndexMap;
use rusqlite::{OptionalExtension, params_from_iter, types::Value as Sql};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

// Записи источника, ставшие одной карточкой в этом задании (idx_migration_map_crm).
pub(super) const MERGE_SRC: &str = "SELECT src_id FROM migration_map WHERE kind=? AND crm_id=? AND job_id=? ORDER BY CAST(src_id AS INTEGER),src_id";

const MEMBER_ROLE: &str = "Сотрудник";
// Включённый сотрудник, не гость: только ему переезд отдаёт сделки, контакты и задачи.
const STAFF: &str = "SELECT 1 FROM users u WHERE u.id=? AND u.disabled_at IS NULL
  AND (u.access_until IS NULL OR u.access_until>?)
  AND NOT EXISTS(SELECT 1 FROM roles r WHERE r.id=u.role_id AND r.kind='guest')";

pub(super) struct Field {
    pub id: i64,
    pub kind: &'static str,
    name: String,
}

pub(super) struct People {
    pub users: HashMap<String, Option<i64>>,
    pub fields: HashMap<String, Field>,
    pub companies: HashMap<String, i64>,
    pub contacts: HashMap<String, i64>,
    pub merges: Vec<Value>,
}

impl People {
    pub fn user(&self, src: &Value) -> Option<i64> {
        self.users.get(&js(src)).copied().flatten()
    }
}

pub(super) fn type_of(source: &Value) -> &'static str {
    match source.as_str().unwrap_or_default() {
        "numeric" => "number",
        "date" | "birthday" | "date_time" => "date",
        "url" => "url",
        "select" | "multiselect" | "radiobutton" | "checkbox" => "select",
        _ => "text",
    }
}

// Встроенные поля источника: у CRM для них свои колонки.
fn builtin(entity: &str, code: &Value) -> bool {
    let codes: &[&str] = match entity {
        "contacts" => &["POSITION", "PHONE", "EMAIL"],
        "companies" => &["PHONE", "EMAIL", "WEB", "ADDRESS"],
        _ => &[],
    };
    code.as_str().is_some_and(|c| codes.contains(&c))
}

pub(super) fn tags(item: &Value) -> String {
    let names: Vec<_> = list(&item["_embedded"]["tags"])
        .iter()
        .map(|t| js(&t["name"]))
        .collect();
    cut(&names.join(","), 1000)
}

// Значение поля строкой: дата — по Москве, флажок — «да» или «нет», несколько — через «, ».
pub(super) fn field_value(f: &Value, kind: &str) -> R<String> {
    let mut values = filled(f);
    let Some(one) = values.next() else {
        return Ok(String::new());
    };
    if kind == "date" {
        let text = js(one);
        return if crate::query::digits(text.trim_start_matches('-')) {
            Ok(super::moment(one, 3.0 * 3600.0)?
                .format("%Y-%m-%d")
                .to_string())
        } else {
            Ok(crate::query::truncate(&text, 10))
        };
    }
    if f["field_type"] == "checkbox" {
        let on = *one == true || *one == 1 || *one == "1" || *one == "true";
        return Ok(if on { "да" } else { "нет" }.into());
    }
    Ok(std::iter::once(one)
        .chain(values)
        .map(|v| trim(&js(v)).to_owned())
        .collect::<Vec<_>>()
        .join(", "))
}

fn blank(v: &Value) -> bool {
    trim(&js(v)).is_empty()
}

// ── сотрудники ──

impl Ctx<'_> {
    fn staff(&self, id: i64) -> R<bool> {
        Ok(self
            .db
            .prepare_cached(STAFF)?
            .exists((id, crate::maintenance::now_ms() / 1000))?)
    }

    fn create_user(&self, person: &Value, src: &str, role: &Value, source: &str) -> R<i64> {
        let email = trim(&js(&person["email"])).to_lowercase();
        if !email.contains('@') {
            return stop(format!(
                "У сотрудника {source} #{src} нет почты: учётку не завести, выберите сотрудника CRM"
            ));
        }
        // Почта уже есть: тот же сотрудник, но не гость и не отключённый — иначе сделки
        // ушли бы человеку снаружи команды.
        let found = self
            .db
            .query_row("SELECT id FROM users WHERE lower(email)=?", [&email], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(id) = found {
            if !self.staff(id)? {
                return stop(format!(
                    "Почта {email} (сотрудник {source} #{src}) в CRM у гостя или отключённого сотрудника: выберите сотрудника CRM вручную"
                ));
            }
            return Ok(id);
        }
        let find = |filter: &str, arg: &dyn rusqlite::ToSql| {
            self.db
                .query_row(
                    &format!("SELECT * FROM roles WHERE {filter} ORDER BY id LIMIT 1"),
                    [arg],
                    crate::object,
                )
                .optional()
        };
        let role = if role.is_null() {
            // В старых базах встроенной роли менеджера нет.
            match find("builtin=?", &"manager")? {
                Some(role) => role,
                None => find("name=?", &MEMBER_ROLE)?.ok_or_else(|| {
                    Fail::Text(format!(
                        "Роли «{MEMBER_ROLE}» нет в CRM, встроенной роли менеджера тоже: выберите роль для новых учёток (сотрудник {email})"
                    ))
                })?,
            }
        } else {
            find("id=?", &bind(role))?.ok_or_else(|| {
                Fail::Text(format!("Роли #{} нет в CRM (сотрудник {email})", js(role)))
            })?
        };
        let role_name = js(&role["name"]);
        if let Some(error) = crate::access::assign_error(&role) {
            return stop(format!("Сотрудник {email}, роль «{role_name}»: {error}"));
        }
        let name = cut(
            &or(trim(&js(&person["name"])).into(), || email.clone()),
            120,
        );
        // Пароля никто не знает: вход закрыт, пока администратор не задаст свой.
        self.db.execute(
            "INSERT INTO users (name,email,password_hash,role_id) VALUES (?,?,?,?)",
            (
                &name,
                &email,
                crate::auth::manage::password::unknown()?,
                bind(&role["id"]),
            ),
        )?;
        let id = self.db.last_insert_rowid();
        self.journal(
            id,
            &name,
            &format!("{name}: добавлен в CRM с ролью «{role_name}» при переезде из {source}"),
        )?;
        Ok(id)
    }

    pub fn journal(&self, user: i64, name: &str, event: &str) -> R<()> {
        self.db.prepare_cached(
            "INSERT INTO access_activity (target_type,target_id,target_name,user_id,event,via) VALUES ('user',?,?,?,?,NULL)",
        )?.execute((user, name, self.owner, event))?;
        Ok(())
    }

    fn users(&self) -> R<HashMap<String, Option<i64>>> {
        let known = self.export.read("users")?;
        let mut users = HashMap::new();
        // Порядок ключей JavaScript: от него зависят номера новых учёток.
        let chosen = js_order(self.settings["users"].clone());
        for (src, choice) in chosen.as_object().into_iter().flatten() {
            let source = if src.contains(":user:") {
                "Битрикс24"
            } else {
                "ОМА"
            };
            let id = match choice["mode"].as_str() {
                Some("me") => self.owner,
                Some("user") => {
                    let id = number(&choice["userId"]) as i64;
                    if !alive(self.db, "user", id)? {
                        return stop(format!(
                            "Сотрудника #{} нет в CRM (сотрудник {source} #{src})",
                            js(&choice["userId"])
                        ));
                    }
                    if !self.staff(id)? {
                        return stop(format!(
                            "Сотрудник CRM #{id} отключён или гость: сделки ему не переносятся (сотрудник {source} #{src})"
                        ));
                    }
                    Some(id)
                }
                Some("create") => {
                    let person = list(&known).iter().find(|u| js(&u["id"]) == *src);
                    Some(self.create_user(
                        person.unwrap_or(&Value::Null),
                        src,
                        &choice["roleId"],
                        source,
                    )?)
                }
                _ => return stop(format!("Не выбрано, кем стать сотруднику {source} #{src}")),
            };
            users.insert(src.clone(), id);
            if let Some(id) = id {
                map_set(self.db, self.job, "user", src, id, None)?;
            }
        }
        Ok(users)
    }

    // Свои поля находятся по имени без учёта регистра.
    fn fields(&self, custom: &Value) -> R<HashMap<String, Field>> {
        let mut fields = HashMap::new();
        for (entity, items) in custom.as_object().into_iter().flatten() {
            let kind = match entity.as_str() {
                "leads" => "deal",
                "contacts" => "contact",
                "companies" => "company",
                _ => continue,
            };
            let mut existing = HashMap::<String, (i64, String)>::new();
            let mut query = self
                .db
                .prepare("SELECT id,name FROM custom_fields WHERE entity_type=? ORDER BY id")?;
            for row in query.query_map([kind], |r| Ok((r.get(0)?, r.get::<_, String>(1)?)))? {
                let (id, name) = row?;
                existing.entry(name.to_lowercase()).or_insert((id, name));
            }
            let mut sorted: Vec<_> = list(items).iter().collect();
            sorted.sort_by(|a, b| number(&a["sort"]).total_cmp(&number(&b["sort"])));
            for (order, f) in sorted.into_iter().enumerate() {
                if f["type"] == "tracking_data" || builtin(entity, &f["code"]) {
                    continue;
                }
                let field_type = type_of(&f["type"]);
                let options: Vec<Value> = if f["type"] == "checkbox" {
                    vec!["да".into(), "нет".into()]
                } else if field_type == "select" {
                    list(&f["enums"])
                        .iter()
                        .map(|e| e["value"].clone())
                        .collect()
                } else {
                    vec![]
                };
                let name = cut(trim(&js(&f["name"])), 120);
                let key = name.to_lowercase();
                let (id, name) = match existing.get(&key) {
                    Some(found) => found.clone(),
                    None => {
                        self.db.execute(
                            "INSERT INTO custom_fields (entity_type,name,field_type,options_json,sort_order) VALUES (?,?,?,?,?)",
                            (kind, &name, field_type, crate::response::stringify(options), order as i64),
                        )?;
                        let made = (self.db.last_insert_rowid(), name);
                        existing.insert(key, made.clone());
                        made
                    }
                };
                let src = js(&f["id"]);
                map_set(self.db, self.job, "field", &src, id, None)?;
                fields.insert(
                    src,
                    Field {
                        id,
                        kind: field_type,
                        name,
                    },
                );
            }
        }
        Ok(fields)
    }
}

// Названия полей источника по их номерам.
pub(super) fn field_names(custom: &Value, entity: &str) -> HashMap<String, String> {
    list(&custom[entity])
        .iter()
        .map(|f| (js(&f["id"]), first(&[&f["name"]])))
        .collect()
}

pub(super) fn company_src(contact: &Value) -> Option<String> {
    list(&contact["_embedded"]["companies"])
        .first()
        .map(|c| js(&c["id"]))
}

// ── карточки ──

// Новые почты — в пустые «Почта», «Почта 2», «Почта 3», остальные через «, » в третью.
fn append_emails(row: &Value, fresh: &[String]) -> [String; 3] {
    let mut out = ["email", "email2", "email3"].map(|c| js(&row[c]));
    let mut have: HashSet<_> = emails(&out.join(",")).map(str::to_lowercase).collect();
    for raw in fresh {
        for part in emails(raw) {
            if !have.insert(part.to_lowercase()) {
                continue;
            }
            match out.iter_mut().find(|s| s.is_empty()) {
                Some(slot) => *slot = part.to_owned(),
                None => out[2] = format!("{}, {part}", out[2]),
            }
        }
    }
    out
}

fn email_keys(raw: &str) -> Vec<String> {
    emails(raw)
        .map(|s| format!("email:{}", s.to_lowercase()))
        .collect()
}
fn phone_keys(raw: &str) -> Vec<String> {
    raw.split([',', ';', '/', '\n'])
        .filter_map(phone)
        .map(|n| format!("phone:{n}"))
        .collect()
}
fn site_keys(raw: &str) -> Vec<String> {
    site(raw).map(|h| format!("site:{h}")).into_iter().collect()
}

// Что сделала склейка: дописанное и то, что база уже держит за другой записью.
#[derive(Default)]
struct Log {
    phones: Vec<Value>,
    emails: Vec<Value>,
    fields: Vec<Value>,
    skipped: [Vec<Value>; 4],
}
const SKIPPED: [&str; 4] = ["phones", "emails", "website", "inn"];
const PHONES: usize = 0;
const EMAILS: usize = 1;
const WEBSITE: usize = 2;
const INN: usize = 3;

impl Log {
    fn join(&mut self, other: Self) {
        self.phones.extend(other.phones);
        self.emails.extend(other.emails);
        self.fields.extend(other.fields);
        for (into, from) in self.skipped.iter_mut().zip(other.skipped) {
            into.extend(from);
        }
    }
    fn from_json(text: &str) -> Self {
        let mut v: Value = serde_json::from_str(text).unwrap_or_default();
        let take = |v: &mut Value| match v.take() {
            Value::Array(a) => a,
            _ => vec![],
        };
        Self {
            phones: take(&mut v["phones"]),
            emails: take(&mut v["emails"]),
            fields: take(&mut v["fields"]),
            skipped: SKIPPED.map(|k| take(&mut v["skipped"][k])),
        }
    }
    fn json(self) -> Value {
        let skipped: Map<String, Value> = SKIPPED
            .into_iter()
            .map(str::to_owned)
            .zip(self.skipped.into_iter().map(Value::Array))
            .collect();
        json!({"phones": self.phones, "emails": self.emails, "fields": self.fields, "skipped": skipped})
    }
}

struct Touched {
    reason: Option<&'static str>,
    added: Log,
}

// Запись источника, готовая лечь в базу.
struct Draft {
    src: String,
    keys: Keys,
    // Колонки новой записи, кроме почт.
    columns: Vec<(&'static str, String)>,
    emails: Vec<String>,
    // Номера и колонка, куда их ставят в первую очередь.
    phones: Vec<(String, Option<&'static str>)>,
    own: Vec<(usize, String)>,
    // Ссылки: дописываются, если у карточки пусто.
    links: Vec<(&'static str, Option<i64>)>,
    name: String,
    tags: String,
    created: Option<String>,
}

// Свои поля и встроенные по коду.
type Values = (Vec<(usize, String)>, HashMap<String, String>);
type Set = Vec<(&'static str, Value)>;

struct Cards<'c, 'a> {
    ctx: &'c Ctx<'a>,
    index: KeyIndex<'a>,
    // Свои поля по порядку: Draft::own ссылается на них номером.
    fields: Vec<(&'c Field, bool)>,
    at: HashMap<&'c str, usize>,
    touched: IndexMap<(Kind, i64), Touched>,
}

impl<'c, 'a> Cards<'c, 'a> {
    // Свои поля записи и встроенные по коду.
    fn values(&self, item: &Value) -> R<Values> {
        let mut own = vec![];
        let mut builtin = HashMap::new();
        for f in list(&item["custom_fields_values"]) {
            if let Some(&at) = self.at.get(js(&f["field_id"]).as_str()) {
                let value = cut(&field_value(f, self.fields[at].0.kind)?, 2000);
                if !value.is_empty() {
                    own.push((at, value));
                }
            } else if truthy(&f["field_code"]) {
                builtin.insert(js(&f["field_code"]), field_value(f, "text")?);
            }
        }
        Ok((own, builtin))
    }

    // Держит ли база один из ключей за другой записью: проверка триггера с его же
    // исключением «общий офис». У ИНН исключения нет.
    fn taken(&self, kind: Kind, row: &Value, keys: &[String], office: bool) -> R<bool> {
        if keys.is_empty() {
            return Ok(false);
        }
        let company = if office && kind == Kind::Contact {
            bind(&row["company_id"])
        } else {
            Sql::Null
        };
        Ok(self
            .ctx
            .db
            .prepare_cached(
                "SELECT 1 FROM entity_keys k WHERE k.kind=?1 AND k.key IN (SELECT value FROM json_each(?2)) AND k.entity_id<>?3
                   AND NOT (?4 IS NOT NULL AND k.company_id=?4 AND k.person<>?5) LIMIT 1",
            )?
            .exists((
                kind.name(),
                json!(keys).to_string(),
                bind(&row["id"]),
                company,
                person(&js(&row["name"])),
            ))?)
    }

    // record — склейка: разное значение остаётся у карточки, пришедшее уходит в отчёт.
    fn fill_custom(
        &self,
        kind: Kind,
        row: &Value,
        draft: &Draft,
        log: &mut Log,
        record: bool,
    ) -> R<()> {
        let id = bind(&row["id"]);
        for (at, value) in &draft.own {
            let (field, is_inn) = self.fields[*at];
            let have: String = self
                .ctx
                .db
                .prepare_cached(
                    "SELECT value FROM custom_field_values WHERE field_id=? AND entity_id=?",
                )?
                .query_row((field.id, &id), |r| r.get::<_, Option<String>>(0))
                .optional()?
                .flatten()
                .unwrap_or_default();
            if trim(&have).is_empty() {
                let number = if is_inn { inn(value) } else { String::new() };
                if !number.is_empty() && self.taken(kind, row, &[format!("inn:{number}")], false)? {
                    log.skipped[INN].push(json!(value));
                } else {
                    self.ctx.db.prepare_cached(
                        "INSERT INTO custom_field_values (field_id,entity_id,value) VALUES (?,?,?)
                           ON CONFLICT(field_id,entity_id) DO UPDATE SET value=excluded.value WHERE trim(custom_field_values.value)=''",
                    )?.execute((field.id, &id, value))?;
                }
            } else if record && trim(&have) != trim(value) {
                log.fields.push(json!({"fieldId": field.id, "name": field.name, "value": value, "srcId": draft.src}));
            }
        }
        Ok(())
    }

    fn merge_emails(
        &self,
        kind: Kind,
        row: &Value,
        draft: &Draft,
        set: &mut Set,
        log: &mut Log,
    ) -> R<Vec<String>> {
        let all = ["email", "email2", "email3"].map(|c| js(&row[c])).join(",");
        let mut have: HashSet<_> = email_keys(&all).into_iter().collect();
        let mut fresh = vec![];
        for email in &draft.emails {
            let keys = email_keys(email);
            if keys.iter().all(|k| have.contains(k)) {
                continue;
            }
            if self.taken(kind, row, &keys, true)? {
                log.skipped[EMAILS].push(json!(email));
                continue;
            }
            have.extend(keys);
            fresh.push(email.clone());
        }
        if !fresh.is_empty() {
            let next = append_emails(row, &fresh);
            for (col, value) in ["email", "email2", "email3"].into_iter().zip(next) {
                if value != js(&row[col]) {
                    set.push((col, value.into()));
                }
            }
        }
        Ok(fresh)
    }

    // Номера, которых у карточки нет: в своё поле, в другое пустое, иначе через «, » в последнее.
    fn merge_phones(
        &self,
        kind: Kind,
        row: &Value,
        draft: &Draft,
        set: &mut Set,
        log: &mut Log,
    ) -> R<()> {
        let cols: &[&'static str] = if kind == Kind::Contact {
            &["phone", "work_phone"]
        } else {
            &["phone"]
        };
        let mut cur: Vec<String> = cols.iter().map(|c| js(&row[*c])).collect();
        let mut have: HashSet<_> = cur.iter().flat_map(|s| phone_keys(s)).collect();
        for (value, slot) in &draft.phones {
            if value.is_empty() {
                continue;
            }
            let keys = phone_keys(value);
            let known = if keys.is_empty() {
                cur.iter().any(|s| s.contains(value.as_str()))
            } else {
                keys.iter().all(|k| have.contains(k))
            };
            if known {
                continue;
            }
            if self.taken(kind, row, &keys, true)? {
                log.skipped[PHONES].push(json!(value));
                continue;
            }
            have.extend(keys);
            let own = slot.and_then(|s| cols.iter().position(|c| *c == s));
            let empty = own
                .into_iter()
                .chain(0..cols.len())
                .find(|i| trim(&cur[*i]).is_empty());
            match empty {
                Some(i) => cur[i] = value.clone(),
                None => {
                    let last = cur.last_mut().expect("у карточки есть телефон");
                    *last = format!("{last}, {value}");
                }
            }
            log.phones.push(json!(value));
        }
        for (col, value) in cols.iter().zip(cur) {
            if value != js(&row[*col]) {
                set.push((col, value.into()));
            }
        }
        Ok(())
    }

    fn site_taken(&self, kind: Kind, row: &Value, col: &str, value: &str) -> R<bool> {
        Ok(col == "website" && self.taken(kind, row, &site_keys(value), true)?)
    }

    // Уже перенесённая запись: только пустые колонки, значениями новой записи.
    fn fill_empty(
        &self,
        kind: Kind,
        row: &Value,
        draft: &Draft,
        set: &mut Set,
        log: &mut Log,
    ) -> R<()> {
        for (col, value) in &draft.columns {
            if !blank(&row[*col]) || trim(value).is_empty() {
                continue;
            }
            if self.site_taken(kind, row, col, value)? {
                log.skipped[WEBSITE].push(json!(value));
            } else if matches!(*col, "phone" | "work_phone") {
                let mut free = vec![];
                for part in value.split(", ") {
                    if self.taken(kind, row, &phone_keys(part), true)? {
                        log.skipped[PHONES].push(json!(part));
                    } else {
                        free.push(part);
                    }
                }
                if !free.is_empty() {
                    set.push((col, free.join(", ").into()));
                }
            } else {
                set.push((col, json!(value)));
            }
        }
        if ["email", "email2", "email3"]
            .iter()
            .all(|c| js(&row[*c]).is_empty())
        {
            self.merge_emails(kind, row, draft, set, log)?;
        }
        Ok(())
    }

    fn merge(&self, kind: Kind, row: &Value, draft: &Draft, set: &mut Set, log: &mut Log) -> R<()> {
        for (col, value) in &draft.columns {
            if matches!(*col, "phone" | "work_phone")
                || !blank(&row[*col])
                || trim(value).is_empty()
            {
                continue;
            }
            if self.site_taken(kind, row, col, value)? {
                log.skipped[WEBSITE].push(json!(value));
            } else {
                set.push((col, json!(value)));
            }
        }
        self.merge_phones(kind, row, draft, set, log)?;
        let fresh = self.merge_emails(kind, row, draft, set, log)?;
        log.emails.extend(fresh.into_iter().map(Value::from));
        Ok(())
    }

    fn update(&self, kind: Kind, row: &Value, set: &Set) -> R<()> {
        if set.is_empty() {
            return Ok(());
        }
        let cols: Vec<_> = set.iter().map(|(c, _)| format!("{c}=?")).collect();
        let sql = format!("UPDATE {} SET {} WHERE id=?", kind.table(), cols.join(","));
        let args = set.iter().map(|(_, v)| bind(v)).chain([bind(&row["id"])]);
        self.ctx
            .db
            .prepare_cached(&sql)?
            .execute(params_from_iter(args))?;
        Ok(())
    }

    fn insert(&self, kind: Kind, draft: &Draft) -> R<i64> {
        let mails = append_emails(&Value::Null, &draft.emails);
        let mut cols = vec!["name", "tags", "email", "email2", "email3"];
        let mut args: Vec<Sql> = [draft.name.clone(), draft.tags.clone()]
            .into_iter()
            .chain(mails)
            .map(Sql::Text)
            .collect();
        for (col, value) in &draft.columns {
            cols.push(col);
            args.push(Sql::Text(value.clone()));
        }
        for (col, id) in &draft.links {
            cols.push(col);
            args.push(id.map_or(Sql::Null, Sql::Integer));
        }
        args.push(draft.created.clone().map_or(Sql::Null, Sql::Text));
        self.ctx
            .db
            .prepare_cached(&format!(
                "INSERT INTO {} ({},created_at) VALUES ({}COALESCE(?,CURRENT_TIMESTAMP))",
                kind.table(),
                cols.join(","),
                "?,".repeat(cols.len())
            ))?
            .execute(params_from_iter(args))?;
        let id = self.ctx.db.last_insert_rowid();
        for (at, value) in &draft.own {
            self.ctx
                .db
                .prepare_cached("INSERT OR REPLACE INTO custom_field_values (field_id,entity_id,value) VALUES (?,?,?)")?
                .execute((self.fields[*at].0.id, id, value))?;
        }
        Ok(id)
    }

    fn note(&mut self, kind: Kind, id: i64, reason: Option<&'static str>, log: Log) {
        self.touched
            .entry((kind, id))
            .or_insert_with(|| Touched {
                reason,
                added: Log::default(),
            })
            .added
            .join(log);
    }

    fn merged_before(&self, kind: Kind, id: i64) -> R<Option<(i64, Option<String>, String)>> {
        Ok(self.ctx.db.prepare_cached(
            "SELECT rowid,reason,added_json FROM migration_merges WHERE job_id=? AND kind=? AND crm_id=? LIMIT 1",
        )?.query_row((self.ctx.job, kind.name(), id), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?)
    }

    // Пустые ссылки карточки: ответственный и компания.
    fn links(&mut self, kind: Kind, row: &mut Value, draft: &Draft) -> Set {
        let mut set = vec![];
        for (col, id) in &draft.links {
            let Some(id) = id.filter(|_| row[*col].is_null()) else {
                continue;
            };
            if kind == Kind::Contact && *col == "company_id" {
                self.index.company_filled(js_id(row));
            }
            row[*col] = id.into();
            set.push((*col, id.into()));
        }
        set
    }

    // Одна запись источника: карта → склейка → новая.
    fn place(&mut self, kind: Kind, draft: Draft) -> R<i64> {
        let db = self.ctx.db;
        let mapped = match map_get(db, kind.name(), &draft.src)? {
            Some(id) => live_row(db, kind.table(), id)?,
            None => None,
        };
        if let Some(mut row) = mapped {
            let id = js_id(&row);
            let mut set = self.links(kind, &mut row, &draft);
            let mut log = Log::default();
            self.fill_empty(kind, &row, &draft, &mut set, &mut log)?;
            self.update(kind, &row, &set)?;
            self.fill_custom(kind, &row, &draft, &mut log, false)?;
            // Пропущенное у уже перенесённой — в её запись склейки, если она есть.
            if log.skipped.iter().any(|l| !l.is_empty())
                && (self.touched.contains_key(&(kind, id))
                    || self.merged_before(kind, id)?.is_some())
            {
                let skipped = Log {
                    skipped: log.skipped,
                    ..Log::default()
                };
                self.note(kind, id, None, skipped);
            }
            self.index.add(kind, id, holder(draft.keys, &row));
            return Ok(id);
        }
        let hit = self.index.find(kind, &draft.keys)?;
        if let Some(hit) = hit
            && let Some(mut row) = live_row(db, kind.table(), hit.id)?
        {
            let mut set = self.links(kind, &mut row, &draft);
            let mut log = Log::default();
            self.merge(kind, &row, &draft, &mut set, &mut log)?;
            self.update(kind, &row, &set)?;
            self.fill_custom(kind, &row, &draft, &mut log, true)?;
            map_set(
                db,
                self.ctx.job,
                kind.name(),
                &draft.src,
                hit.id,
                Some(hit.reason),
            )?;
            self.note(kind, hit.id, Some(hit.reason), log);
            self.index.add(kind, hit.id, holder(draft.keys, &row));
            return Ok(hit.id);
        }
        let id = self.insert(kind, &draft)?;
        map_set(db, self.ctx.job, kind.name(), &draft.src, id, None)?;
        self.index.add(kind, id, draft.keys);
        Ok(id)
    }

    // Одна строка склейки на карточку в задании: записи копятся между воронками.
    fn merges(&mut self) -> R<Vec<Value>> {
        let mut out = vec![];
        for ((kind, id), t) in std::mem::take(&mut self.touched) {
            let db = self.ctx.db;
            let src: Vec<String> = db
                .prepare_cached(MERGE_SRC)?
                .query_map((kind.name(), id, self.ctx.job), |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let old = self.merged_before(kind, id)?;
            let mut added = old
                .as_ref()
                .map(|(_, _, json)| Log::from_json(json))
                .unwrap_or_default();
            added.join(t.added);
            let added = added.json();
            let reason = match &old {
                Some((_, Some(reason), _)) => Some(reason.clone()),
                _ => t.reason.map(str::to_owned),
            };
            let src_text = json!(src).to_string();
            let added_text = crate::response::stringify(&added);
            if let Some((row, ..)) = old {
                db.execute(
                    "UPDATE migration_merges SET src_ids_json=?,added_json=? WHERE rowid=?",
                    (src_text, added_text, row),
                )?;
            } else {
                db.execute(
                    "INSERT INTO migration_merges (job_id,kind,crm_id,src_ids_json,reason,added_json) VALUES (?,?,?,?,?,?)",
                    (self.ctx.job, kind.name(), id, src_text, &reason, added_text),
                )?;
            }
            out.push(json!({"kind": kind.name(), "crmId": id, "srcIds": src, "reason": reason, "added": added}));
        }
        Ok(out)
    }
}

fn js_id(row: &Value) -> i64 {
    row["id"].as_i64().expect("номер записи CRM")
}

// Ключи источника от имени карточки, к которой он приписан.
fn holder(keys: Keys, row: &Value) -> Keys {
    Keys {
        keys: keys.keys,
        company: row["company_id"].as_i64(),
        person: person(&js(&row["name"])),
    }
}

fn clipped(raw: &[String], f: impl Fn(&str) -> String) -> Vec<String> {
    raw.iter().map(|s| f(s)).filter(|s| !s.is_empty()).collect()
}

pub(super) fn load(ctx: &Ctx<'_>) -> R<People> {
    let custom = ctx.export.read("custom_fields")?;
    let users = ctx.users()?;
    let fields = ctx.fields(&custom)?;
    let owner_of = |src: &Value| {
        users
            .get(&js(src))
            .copied()
            .flatten()
            .filter(|_| !src.is_null())
            .or(ctx.owner)
    };
    let mut cards = Cards {
        ctx,
        index: KeyIndex::new(ctx.db),
        fields: vec![],
        at: HashMap::new(),
        touched: IndexMap::new(),
    };
    for (src, field) in &fields {
        cards.at.insert(src, cards.fields.len());
        cards.fields.push((field, inn_field(&field.name)));
    }

    let mut companies = HashMap::new();
    let names = field_names(&custom, "companies");
    ctx.export.each("companies", |c| {
        let (own, mut builtin) = cards.values(&c)?;
        let mut column = |code: &str, n| cut(&builtin.remove(code).unwrap_or_default(), n);
        let columns = vec![
            ("phone", column("PHONE", 255)),
            ("website", column("WEB", 255)),
            ("address", column("ADDRESS", 1000)),
        ];
        let Source {
            info,
            phones,
            emails,
        } = keys::company(&c, &names);
        let src = js(&c["id"]);
        let id = cards.place(
            Kind::Company,
            Draft {
                src: src.clone(),
                keys: info,
                columns,
                emails: clipped(&emails, |e| cut(trim(e), 254)),
                phones: phones
                    .iter()
                    .map(|p| (trim(p).to_owned(), Some("phone")))
                    .collect(),
                own,
                links: vec![("owner_id", owner_of(&c["responsible_user_id"]))],
                name: cut(&or(first(&[&c["name"]]), || "Без названия".into()), 255),
                tags: tags(&c),
                created: time(&c["created_at"])?,
            },
        )?;
        companies.insert(src, id);
        Ok(())
    })?;

    let mut contacts = HashMap::new();
    let names = field_names(&custom, "contacts");
    ctx.export.each("contacts", |c| {
        let (own, mut builtin) = cards.values(&c)?;
        let company = match company_src(&c) {
            None => None,
            Some(src) => match companies.get(&src) {
                Some(id) => Some(*id),
                // Компания из прежнего переноса: в этой выгрузке её может не быть.
                None => match map_get(ctx.db, "company", &src)? {
                    Some(id) if alive(ctx.db, "company", id)? => Some(id),
                    _ => None,
                },
            },
        };
        let found = Phones::of_contact(&c, &names);
        let Source { info, emails, .. } = keys::contact(&c, &names, &found, company);
        let columns = vec![
            ("phone", found.phone.clone()),
            ("work_phone", found.work_line()),
            (
                "position",
                cut(&builtin.remove("POSITION").unwrap_or_default(), 255),
            ),
        ];
        let phones = [
            (found.phone, Some("phone")),
            (found.work, Some("work_phone")),
        ]
        .into_iter()
        .chain(found.extra.into_iter().map(|p| (p, None)))
        .collect();
        let src = js(&c["id"]);
        let id = cards.place(
            Kind::Contact,
            Draft {
                src: src.clone(),
                keys: info,
                columns,
                emails: clipped(&emails, mail),
                phones,
                own,
                links: vec![
                    ("company_id", company),
                    ("owner_id", owner_of(&c["responsible_user_id"])),
                ],
                name: keys::contact_name(&c["name"]),
                tags: tags(&c),
                created: time(&c["created_at"])?,
            },
        )?;
        contacts.insert(src, id);
        Ok(())
    })?;
    let merges = cards.merges()?;
    Ok(People {
        users,
        fields,
        companies,
        contacts,
        merges,
    })
}

// Название своего поля для сверки.
pub(super) fn title(f: &Value, names: &HashMap<String, String>) -> String {
    let own = first(&[&f["field_name"]]);
    if own.is_empty() {
        or(field_name(f, names), || format!("#{}", js(&f["field_id"])))
    } else {
        own
    }
}

#[test]
fn emails_like_node() {
    for (args, expected) in crate::node_answers::of("appendEmails") {
        let fresh: Vec<String> = serde_json::from_value(args[1].clone()).unwrap();
        let [email, email2, email3] = append_emails(&args[0], &fresh);
        assert_eq!(
            serde_json::json!({"email":email,"email2":email2,"email3":email3}),
            expected
        );
    }
}

// Без индекса план шёл по первичному ключу (kind=?) и перебирал все записи вида на каждую склеенную карточку:
// 10 000 склеек на 150 000 контактов — около 19 минут на боевом ядре.
#[test]
fn merged_sources_go_by_index() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    crate::schema::prepare(&db).unwrap();
    let plan: Vec<String> = db
        .prepare(&format!("EXPLAIN QUERY PLAN {MERGE_SRC}"))
        .unwrap()
        .query_map(rusqlite::params!["contact", 1, 1], |r| r.get(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        plan[0].starts_with("SEARCH migration_map USING")
            && plan[0].contains("idx_migration_map_crm (kind=? AND crm_id=? AND job_id=?)"),
        "{plan:?}"
    );
}
