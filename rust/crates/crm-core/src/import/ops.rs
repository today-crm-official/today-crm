//! Операции записи загрузки. Внутри открытой транзакции
//! (run.rs), решений о правах не принимает. У плана (virtual) подключение только на
//! чтение: всё, что применение записало бы, остаётся в слое памяти поверх базы, новые
//! записи получают временные отрицательные номера. Движки зовут одни и те же методы в
//! обоих режимах, поэтому числа плана и применения совпадают.
use super::{
    Fail, Grant, R, Row,
    sheet::{
        clean, clean_email, format_phone, is_empty, lower, merge_tags_strict, normalize,
        place_phone, slice, utf16,
    },
    stop,
};
use crate::records::values::js;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Clone, Debug)]
pub(crate) struct Field {
    pub id: i64,
    pub entity_type: String,
    pub name: String,
    pub field_type: String,
    pub options_json: Option<String>,
}

impl Field {
    fn value(&self) -> Value {
        json!({"field_type": self.field_type, "options_json": self.options_json})
    }
}

pub(crate) struct Checked {
    pub value: String,
    pub error: Option<String>,
}

pub(crate) struct Filled {
    pub filled: Vec<String>,
    pub kept: i64,
    pub taken: i64,
}

fn label(key: &str) -> &'static str {
    match key {
        "phone" => "телефон",
        "work_phone" => "рабочий телефон",
        "email" => "почта",
        "email2" => "почта 2",
        "email3" => "почта 3",
        _ => "должность",
    }
}

// Совпадение по телефону, почте, ИНН.
pub(crate) fn duplicate(
    db: &Connection,
    kind: &str,
    row: &Value,
    inns: &[String],
    except: Option<i64>,
) -> rusqlite::Result<Option<i64>> {
    Ok(
        crate::records::duplicates::find(db, kind, row, inns, except)?
            .first()
            .map(|h| h.0),
    )
}

pub(crate) struct Ops<'a> {
    db: &'a Connection,
    grant: &'a Grant,
    pub virtual_: bool,
    fields: Vec<Field>,
    temp: i64,
    contacts: HashMap<i64, Row>,
    deals: HashMap<i64, Row>,
    values: HashMap<(i64, i64), String>,
    stages: HashMap<i64, String>,
}

// Новая воронка: номер и этапы (номер, название, вид).
pub(crate) type Pipeline = (i64, Vec<(i64, String, String)>);

impl<'a> Ops<'a> {
    pub(crate) fn new(db: &'a Connection, grant: &'a Grant, virtual_: bool) -> R<Self> {
        let fields = db
            .prepare_cached(
                "SELECT id,entity_type,name,field_type,options_json FROM custom_fields ORDER BY id",
            )?
            .query_map([], |r| {
                Ok(Field {
                    id: r.get(0)?,
                    entity_type: r.get(1)?,
                    name: r.get(2)?,
                    field_type: r.get(3)?,
                    options_json: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            db,
            grant,
            virtual_,
            fields,
            temp: 0,
            contacts: HashMap::new(),
            deals: HashMap::new(),
            values: HashMap::new(),
            stages: HashMap::new(),
        })
    }

    fn next_temp(&mut self) -> i64 {
        self.temp -= 1;
        self.temp
    }

    // Своё поле по названию без учёта регистра; скрытых от роли полей для загрузки нет.
    pub(crate) fn field(&self, entity: &str, name: &str) -> R<Field> {
        let wanted = lower(&clean(name));
        let shown = self
            .fields
            .iter()
            .filter(|f| !self.grant.hidden_fields.contains(&f.id));
        if let Some(f) = shown
            .clone()
            .find(|f| f.entity_type == entity && lower(&f.name) == wanted)
        {
            return Ok(f.clone());
        }
        let names: Vec<&str> = shown
            .filter(|f| f.entity_type == entity)
            .map(|f| f.name.as_str())
            .collect();
        let kind = match entity {
            "deal" => "сделки",
            "contact" => "контакта",
            _ => "компании",
        };
        let list = if names.is_empty() {
            "нет своих полей".to_owned()
        } else {
            names.join(", ")
        };
        stop(format!("Своего поля «{name}» у {kind} нет. Есть: {list}"))
    }

    // Значение своего поля: normalize и проверка по типу, ошибка с названием поля.
    pub(crate) fn check_value(&self, field: &Field, raw: &str, name: &str) -> Checked {
        let text = clean(raw);
        if text.is_empty() {
            return Checked {
                value: String::new(),
                error: None,
            };
        }
        let value = normalize(&text, &field.field_type, name);
        if value.is_empty() {
            return Checked {
                value,
                error: Some(format!(
                    "Поле «{}»: введите дату как ДД.ММ.ГГГГ или ГГГГ-ММ-ДД",
                    field.name
                )),
            };
        }
        if utf16(&value) > 1000 {
            return Checked {
                value,
                error: Some(format!(
                    "Поле «{}»: значение длиннее 1000 знаков",
                    field.name
                )),
            };
        }
        let error = crate::records::fields::validate(&field.value(), &value)
            .map(|e| format!("Поле «{}»: {e}", field.name));
        Checked { value, error }
    }

    pub(crate) fn field_value(&self, field: i64, entity: i64) -> R<String> {
        if self.virtual_
            && let Some(v) = self.values.get(&(field, entity))
        {
            return Ok(clean(v));
        }
        if entity < 0 {
            return Ok(String::new());
        }
        let v: Option<Option<String>> = self
            .db
            .prepare_cached(
                "SELECT value FROM custom_field_values WHERE field_id=? AND entity_id=?",
            )?
            .query_row([field, entity], |r| r.get(0))
            .optional()?;
        Ok(clean(&v.flatten().unwrap_or_default()))
    }

    pub(crate) fn set_field(&mut self, field: i64, entity: i64, value: &str) -> R<()> {
        let text = slice(value, 2000);
        if self.virtual_ || entity < 0 {
            self.values.insert((field, entity), text);
        } else {
            self.db.prepare_cached("INSERT INTO custom_field_values (field_id,entity_id,value) VALUES (?,?,?) ON CONFLICT(field_id,entity_id) DO UPDATE SET value=excluded.value")?
                .execute(params![field, entity, text])?;
        }
        Ok(())
    }

    // Варианты списка своего поля: и в описании поля движка, и в общем списке.
    pub(crate) fn set_options(&mut self, field: &mut Field, options: &[String]) -> R<()> {
        let json = crate::response::stringify(options);
        field.options_json = Some(json.clone());
        if let Some(f) = self.fields.iter_mut().find(|f| f.id == field.id) {
            f.options_json = Some(json.clone());
        }
        if !self.virtual_ {
            self.db.execute(
                "UPDATE custom_fields SET options_json=? WHERE id=?",
                params![json, field.id],
            )?;
        }
        Ok(())
    }

    // Воронка с этапами (название, цвет, вид) → номер и этапы.
    pub(crate) fn create_pipeline(
        &mut self,
        name: &str,
        stages: &[(String, String, String)],
    ) -> R<Pipeline> {
        if self.virtual_ {
            let id = self.next_temp();
            let mut made = vec![];
            for (n, _, kind) in stages {
                let sid = self.next_temp();
                self.stages.insert(sid, n.clone());
                made.push((sid, n.clone(), kind.clone()));
            }
            return Ok((id, made));
        }
        self.db.execute(
            "INSERT INTO pipelines (name,sort_order) VALUES (?,(SELECT COUNT(*) FROM pipelines))",
            [name],
        )?;
        let pid = self.db.last_insert_rowid();
        let mut made = vec![];
        for (i, (n, color, kind)) in stages.iter().enumerate() {
            self.db.execute(
                "INSERT INTO stages (pipeline_id,name,color,sort_order,kind) VALUES (?,?,?,?,?)",
                params![pid, n, color, i as i64, kind],
            )?;
            made.push((self.db.last_insert_rowid(), n.clone(), kind.clone()));
        }
        Ok((pid, made))
    }

    // Новый рабочий этап сразу после этапа с порядком anchor, как POST /api/stages с position.
    pub(crate) fn add_stage_after(
        &mut self,
        pid: i64,
        name: &str,
        anchor: i64,
        color: &str,
    ) -> R<i64> {
        if self.virtual_ {
            let id = self.next_temp();
            self.stages.insert(id, name.to_owned());
            return Ok(id);
        }
        let order = anchor + 1;
        self.db.execute(
            "UPDATE stages SET sort_order=sort_order+1 WHERE pipeline_id=? AND sort_order>=?",
            params![pid, order],
        )?;
        self.db.execute(
            "INSERT INTO stages (pipeline_id,name,color,sort_order) VALUES (?,?,?,?)",
            params![pid, name, color, order],
        )?;
        Ok(self.db.last_insert_rowid())
    }

    pub(crate) fn insert_company(
        &mut self,
        name: &str,
        owner: i64,
        phone: &str,
        email: &str,
    ) -> R<i64> {
        if self.virtual_ {
            return Ok(self.next_temp());
        }
        self.db
            .prepare_cached("INSERT INTO companies (name,owner_id,phone,email) VALUES (?,?,?,?)")?
            .execute(params![name, owner, phone, email])?;
        Ok(self.db.last_insert_rowid())
    }

    pub(crate) fn insert_contact(
        &mut self,
        name: &str,
        company: Option<i64>,
        owner: i64,
    ) -> R<i64> {
        if self.virtual_ {
            let id = self.next_temp();
            let mut row = Row::new();
            for k in [
                "phone",
                "work_phone",
                "email",
                "email2",
                "email3",
                "position",
            ] {
                row.insert(k.into(), "".into());
            }
            row.insert("company_id".into(), json!(company));
            self.contacts.insert(id, row);
            return Ok(id);
        }
        // «Имя Фамилия» → имя и фамилия, как при браузерной загрузке CSV.
        let (full, first, last) =
            crate::records::values::person(&json!({"name": name}), &Value::Null);
        self.db
            .prepare_cached("INSERT INTO contacts (name,first_name,last_name,company_id,owner_id) VALUES (?,?,?,?,?)")?
            .execute(params![full, first, last, company, owner])?;
        Ok(self.db.last_insert_rowid())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_deal(
        &mut self,
        name: &str,
        stage: i64,
        company: Option<i64>,
        contact: Option<i64>,
        owner: i64,
        tags: &str,
        price: f64,
        loss: &str,
    ) -> R<i64> {
        if self.virtual_ {
            let id = self.next_temp();
            let row = json!({"name": name, "stage_id": stage, "contact_id": contact, "company_id": company, "owner_id": owner, "tags": tags});
            self.deals.insert(id, row.as_object().unwrap().clone());
            return Ok(id);
        }
        self.db
            .prepare_cached("INSERT INTO deals (name,stage_id,company_id,contact_id,owner_id,tags,price,loss_reason) VALUES (?,?,?,?,?,?,?,?)")?
            .execute(params![name, stage, company, contact, owner, tags, price as i64, loss])?;
        Ok(self.db.last_insert_rowid())
    }

    pub(crate) fn link_contact(&self, deal: i64, contact: i64) -> R<()> {
        if !self.virtual_ {
            self.db
                .prepare_cached(
                    "INSERT OR IGNORE INTO deal_contacts (deal_id,contact_id) VALUES (?,?)",
                )?
                .execute([deal, contact])?;
        }
        Ok(())
    }

    // Внешний номер новой сделки — в карту переезда.
    pub(crate) fn map_external(&self, deal: i64, external: &str) -> R<()> {
        if self.virtual_ {
            return Ok(());
        }
        let old: Option<i64> = self
            .db
            .query_row(
                "SELECT crm_id FROM migration_map WHERE kind='deal' AND src_id=?",
                [external],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(old) = old
            && old != deal
        {
            let alive: Option<Option<String>> = self
                .db
                .query_row("SELECT deleted_at FROM deals WHERE id=?", [old], |r| {
                    r.get(0)
                })
                .optional()?;
            if matches!(alive, Some(None)) {
                return Err(Fail::Crash(format!(
                    "Сделка с внешним номером «{external}» уже есть в CRM"
                )));
            }
        }
        self.db.execute(
            "INSERT INTO migration_map (kind,src_id,crm_id,job_id,merged,reason) VALUES ('deal',?,?,NULL,0,NULL)
             ON CONFLICT(kind,src_id) DO UPDATE SET crm_id=excluded.crm_id, job_id=excluded.job_id,
               merged=excluded.merged, reason=excluded.reason",
            params![external, deal],
        )?;
        Ok(())
    }

    pub(crate) fn insert_note(&self, deal: i64, body: &str) -> R<()> {
        if !self.virtual_ {
            self.db
                .prepare_cached("INSERT INTO notes (deal_id,user_id,body) VALUES (?,?,?)")?
                .execute(params![deal, self.grant.user_id, body])?;
        }
        Ok(())
    }

    // Телефоны и почта контакта сейчас (со слоем).
    pub(crate) fn contact_row(&mut self, id: i64) -> R<&mut Row> {
        if !self.contacts.contains_key(&id) {
            let row = load(
                self.db,
                "SELECT name,company_id,phone,work_phone,email,email2,email3,position FROM contacts WHERE id=?",
                id,
            )?;
            self.contacts.insert(id, row);
        }
        Ok(self.contacts.get_mut(&id).unwrap())
    }

    // Сделка сейчас: этап, контакт, компания, ответственный, теги (со слоем).
    pub(crate) fn deal_state(&mut self, id: i64) -> R<&mut Row> {
        if !self.deals.contains_key(&id) {
            let row = load(
                self.db,
                "SELECT name,stage_id,contact_id,company_id,owner_id,tags FROM deals WHERE id=?",
                id,
            )?;
            self.deals.insert(id, row);
        }
        Ok(self.deals.get_mut(&id).unwrap())
    }

    pub(crate) fn set_deal_contact(&mut self, deal: i64, contact: i64) -> R<()> {
        if !self.virtual_ {
            self.db.execute(
                "UPDATE deals SET contact_id=?,updated_at=CURRENT_TIMESTAMP WHERE id=?",
                [contact, deal],
            )?;
        }
        self.deal_state(deal)?
            .insert("contact_id".into(), contact.into());
        Ok(())
    }

    // Дописать только пустое; телефон или почта у другого контакта не дописываются.
    pub(crate) fn fill_contact(
        &mut self,
        contact: i64,
        values: &[(String, String)],
        skip: &[String],
    ) -> R<Filled> {
        let mut out = Filled {
            filled: vec![],
            kept: 0,
            taken: 0,
        };
        self.contact_row(contact)?;
        for (key0, raw) in values {
            let mut key = key0.clone();
            let mut value = clean(raw);
            if is_empty(&value, skip) {
                continue;
            }
            if let Some(name) = key.strip_prefix("field:") {
                let field = self.field("contact", name)?;
                let checked = self.check_value(&field, &value, name);
                if let Some(e) = checked.error {
                    return stop(e);
                }
                if checked.value.is_empty() {
                    continue;
                }
                if !self.field_value(field.id, contact)?.is_empty() {
                    out.kept += 1;
                    continue;
                }
                if crate::sql::duplicates::inn_field(&field.name)
                    && duplicate(
                        self.db,
                        "contact",
                        &json!({}),
                        std::slice::from_ref(&checked.value),
                        Some(contact),
                    )?
                    .is_some()
                {
                    out.taken += 1;
                    continue;
                }
                self.set_field(field.id, contact, &checked.value)?;
                out.filled.push(name.to_owned());
                continue;
            }
            match key.as_str() {
                "phone" => {
                    let (phone, work) = place_phone(&value);
                    if work.is_empty() {
                        value = phone
                    } else {
                        key = "work_phone".into();
                        value = work
                    }
                }
                "work_phone" => value = format_phone(&value),
                "email" | "email2" | "email3" => value = clean_email(&value),
                "position" => {}
                _ => return stop(format!("Неизвестное поле контакта «{key}»")),
            }
            if value.is_empty() {
                continue;
            }
            let row = self.contacts[&contact].clone();
            if !clean(&row.get(&key).map(js).unwrap_or_default()).is_empty() {
                out.kept += 1;
                continue;
            }
            if key != "position" {
                let mut draft = row.clone();
                draft.insert(key.clone(), value.clone().into());
                if duplicate(
                    self.db,
                    "contact",
                    &Value::Object(draft),
                    &[],
                    Some(contact),
                )?
                .is_some()
                {
                    out.taken += 1;
                    continue;
                }
            }
            let short = slice(&value, 255);
            if !self.virtual_ && contact > 0 {
                // key — из списка выше, не из таблицы.
                self.db.execute(
                    &format!("UPDATE contacts SET {key}=? WHERE id=?"),
                    params![short, contact],
                )?;
            }
            self.contacts
                .get_mut(&contact)
                .unwrap()
                .insert(key.clone(), short.into());
            out.filled.push(label(&key).to_owned());
        }
        Ok(out)
    }

    pub(crate) fn contact_log(&self, id: i64, text: &str) -> R<()> {
        self.entity_log("contact", id, text)
    }

    pub(crate) fn entity_log(&self, kind: &str, id: i64, text: &str) -> R<()> {
        if !self.virtual_ {
            self.db
                .prepare_cached("INSERT INTO entity_activity (entity_type,entity_id,user_id,event,via) VALUES (?,?,?,?,?)")?
                .execute(params![kind, id, self.grant.user_id, text, self.grant.via])?;
        }
        Ok(())
    }

    pub(crate) fn deal_log(&self, id: i64, text: &str) -> R<()> {
        if !self.virtual_ {
            self.db
                .prepare_cached(
                    "INSERT INTO activity (deal_id,user_id,event,via) VALUES (?,?,?,?)",
                )?
                .execute(params![id, self.grant.user_id, text, self.grant.via])?;
        }
        Ok(())
    }

    fn stage_name(&self, id: i64) -> R<String> {
        if let Some(n) = self.stages.get(&id) {
            return Ok(n.clone());
        }
        Ok(self
            .db
            .query_row("SELECT name FROM stages WHERE id=?", [id], |r| r.get(0))?)
    }

    // Сделка на другой этап: история этапов (триггер) и строка в ленте.
    pub(crate) fn move_deal(&mut self, deal: i64, stage: i64, loss: &str) -> R<()> {
        self.deal_state(deal)?
            .insert("stage_id".into(), stage.into());
        if self.virtual_ {
            return Ok(());
        }
        self.db
            .prepare_cached(
                "UPDATE deals SET stage_id=?,loss_reason=?,updated_at=CURRENT_TIMESTAMP WHERE id=?",
            )?
            .execute(params![stage, loss, deal])?;
        let name = self.stage_name(stage)?;
        self.deal_log(deal, &format!("Этап изменён: {name}"))
    }

    // Дописать теги; true, если что-то добавилось.
    pub(crate) fn add_tags(&mut self, deal: i64, tags: &[String]) -> R<bool> {
        let old = js(self.deal_state(deal)?.get("tags").unwrap_or(&Value::Null));
        let merged = merge_tags_strict(&old, tags)?;
        if merged == merge_tags_strict(&old, &[])? {
            return Ok(false);
        }
        self.deal_state(deal)?
            .insert("tags".into(), merged.clone().into());
        if !self.virtual_ {
            self.db
                .prepare_cached("UPDATE deals SET tags=?,updated_at=CURRENT_TIMESTAMP WHERE id=?")?
                .execute(params![merged, deal])?;
        }
        Ok(true)
    }
}

// Строка таблицы целиком как объект; нет строки — пустой объект ({...undefined}).
fn load(db: &Connection, sql: &str, id: i64) -> rusqlite::Result<Row> {
    let mut stmt = db.prepare_cached(sql)?;
    let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    stmt.query_row([id], |r| {
        let mut row = Row::new();
        for (i, n) in names.iter().enumerate() {
            let v = match r.get_ref(i)? {
                rusqlite::types::ValueRef::Null => Value::Null,
                rusqlite::types::ValueRef::Integer(n) => n.into(),
                rusqlite::types::ValueRef::Real(f) => json!(f),
                rusqlite::types::ValueRef::Text(t) => String::from_utf8_lossy(t).into(),
                rusqlite::types::ValueRef::Blob(_) => Value::Null,
            };
            row.insert(n.clone(), v);
        }
        Ok(row)
    })
    .optional()
    .map(Option::unwrap_or_default)
}
