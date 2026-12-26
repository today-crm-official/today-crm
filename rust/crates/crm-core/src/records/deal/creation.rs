use super::*;
use regex::Regex;
use std::sync::LazyLock;

// placedPhone: городской номер по маске — в «Рабочий», прочий — в «Мобильный».
pub(in crate::records) fn placed_phone(raw: &Value) -> (String, String) {
    static LANDLINE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\+7 \([348][0-9]{2}\) [0-9]{3}-[0-9]{2}-[0-9]{2}( доб\. [0-9]{1,6})?$")
            .unwrap()
    });
    let formatted = values::phone(raw);
    if LANDLINE.is_match(&formatted) {
        (String::new(), formatted)
    } else {
        (formatted, String::new())
    }
}

fn created(body: Value) -> JsonResponse {
    JsonResponse::new(201, stringify(body))
}
enum Duplicate {
    Create(Option<i64>),
    Link(i64),
    Conflict(JsonResponse),
}

impl Write<'_> {
    fn check_contact(&self, draft: &Value) -> Result<Duplicate> {
        let Some(hit) = self.hits(Contact, draft, &[], None)?.into_iter().next() else {
            return Ok(Duplicate::Create(None));
        };
        if self.body["link_duplicate"] == true {
            return Ok(Duplicate::Link(hit.0));
        }
        if self.can_force(true) {
            return Ok(Duplicate::Create(Some(hit.0)));
        }
        Ok(Duplicate::Conflict(self.conflict(Contact, &hit)?))
    }
    fn linked_contact(&self, contact: i64, deal: i64) -> Result<()> {
        self.event(
            Contact,
            contact,
            &format!("Привязан к сделке #{deal}: тот же телефон, почта или ИНН"),
        )
    }
    fn insert_person(
        &self,
        d: &Value,
        company: Option<i64>,
        owner: i64,
        forced: Option<i64>,
        msg: &str,
    ) -> Result<i64> {
        self.db.execute("INSERT INTO contacts(name,first_name,last_name,company_id,owner_id,phone,work_phone,email,position,duplicate_ok)
            VALUES(?,?,?,?,?,?,?,?,?,?)",params![
            text(&d["name"]),text(&d["first_name"]),text(&d["last_name"]),company,owner,
            text(&d["phone"]),text(&d["work_phone"]),text(&d["email"]),text(&d["position"]),forced.is_some()
        ])?;
        let id = self.db.last_insert_rowid();
        self.entity_creation(Contact, id, owner, msg)?;
        if let Some(other) = forced {
            self.event(
                Contact,
                id,
                &format!("Оставлен дублем #{other} по решению администратора"),
            )?;
        }
        Ok(id)
    }
    fn entity_creation(&self, k: Entity, id: i64, owner: i64, msg: &str) -> Result<()> {
        self.db.execute("INSERT INTO entity_activity(entity_type,entity_id,user_id,event,via) VALUES(?,?,?,?,?)",(k.kind(),id,owner,msg,self.p.via()))?;
        Ok(())
    }

    pub(in crate::records) fn quick_deal(&self) -> Result<JsonResponse> {
        let b = self.body;
        if b.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        let stage = int(&b["stage_id"]).unwrap_or_default();
        let Some(target) = self.stage(stage)? else {
            return Ok(error(400, "Этап не найден"));
        };
        let mut contact = int(&b["contact_id"]);
        let mut company = int(&b["company_id"]);
        let owner = int(&b["owner_id"]).unwrap_or(self.p.me());
        let name = value(&b["contact_name"], 255);
        let raw = value(&b["contact_phone"], 80);
        let email = values::mail(&b["contact_email"], false);
        let title = value(&b["company_name"], 255);
        let address = value(&b["company_address"], 500);
        let make = !name.is_empty() || !raw.is_empty() || email.as_deref() != Some("");
        let bad = || error(400, "Проверьте данные быстрого добавления");
        let Some(money) = price(&b["price"]) else {
            return Ok(bad());
        };
        if target["kind"] != "active"
            || (!address.is_empty() && title.is_empty())
            || (contact.is_some() && make)
            || (company.is_some() && !title.is_empty())
            || !self.link_visible(Record::Contact, contact)?
            || !self.link_visible(Record::Company, company)?
            || !self.p.active_user(owner)?
        {
            return Ok(bad());
        }
        let Some(email) = email else {
            return Ok(error(400, "Проверьте почту"));
        };
        if !self.p.may_assign_owner(owner)? {
            return Ok(self.owner_denied());
        }
        if !self.p.can(CONTACTS_CREATE) {
            if make {
                return Ok(error(403, "Нет прав на создание контакта"));
            }
            if !title.is_empty() {
                return Ok(error(403, "Нет прав на создание компании"));
            }
        }
        if (make || !title.is_empty()) && !self.p.may_own_entity(owner)? {
            return Ok(error(403, "Можно назначать только себе"));
        }
        let (phone, work) = placed_phone(&b["contact_phone"]);
        let (phone, work) = (phone.as_str(), work.as_str());
        let extra = if b["link_duplicate"] == true {
            value(&b["contact_work_phone"], 80)
        } else {
            String::new()
        };
        let check_work = [work, extra.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        let dup = if make {
            self.check_contact(&json!({"name":name,"phone":phone,"work_phone":check_work,"email":email,"company_id":company}))?
        } else {
            Duplicate::Create(None)
        };
        if let Duplicate::Conflict(e) = dup {
            return Ok(e);
        }
        if !title.is_empty() {
            self.db.execute(
                "INSERT INTO companies(name,owner_id,address) VALUES(?,?,?)",
                (&title, owner, &address),
            )?;
            let n = self.db.last_insert_rowid();
            self.entity_creation(
                Company,
                n,
                owner,
                "Компания создана при быстром добавлении сделки",
            )?;
            company = Some(n);
        }
        if let Duplicate::Link(id) = dup {
            contact = Some(id);
        } else if make && let Duplicate::Create(forced) = dup {
            let (full, first, last) = if name.is_empty() {
                let fallback = if !email.is_empty() { &email } else { &raw };
                (fallback.clone(), fallback.clone(), String::new())
            } else {
                values::person(&json!({"name":name}), &Value::Null)
            };
            let person = json!({"name":full,"first_name":first,"last_name":last,"phone":phone,"work_phone":work,"email":email});
            contact = Some(self.insert_person(
                &person,
                company,
                owner,
                forced,
                "Контакт создан при быстром добавлении сделки",
            )?);
        }
        let id = self.insert_deal(stage, owner, contact, company, money, "")?;
        self.deal_event_as(id, owner, "Сделка создана")?;
        let result = if let Duplicate::Link(c) = dup {
            self.deal_event(
                id,
                "Контакт с тем же телефоном или почтой уже был в базе: сделка заведена с ним",
            )?;
            self.linked_contact(c, id)?;
            let enriched = self.enrich_contact(c, &raw, &extra, &email)?;
            json!({"id":id,"contact_id":c,"linked":true,"enriched":enriched})
        } else {
            json!({"id":id})
        };
        self.enter(id, stage, owner)?;
        Ok(created(result))
    }

    pub(in crate::records) fn duplicate_deal(&self, source: i64) -> Result<JsonResponse> {
        let old = self.deal_row(source)?;
        let Some(stage)=self.db.query_row(
            "SELECT id FROM stages WHERE pipeline_id=(SELECT pipeline_id FROM stages WHERE id=?) AND kind='active' ORDER BY sort_order,id LIMIT 1",
            [num(&old["stage_id"])],|r|r.get::<_,i64>(0)).optional()? else{return Ok(error(409,"В воронке нет активного этапа"));};
        // Главный идёт первым, а если он скрыт, копия берёт самый ранний из доступных.
        let mut stmt=self.db.prepare_cached(&format!("SELECT c.id FROM deal_contacts dc JOIN contacts c ON c.id=dc.contact_id
            AND c.deleted_at IS NULL AND {} WHERE dc.deal_id=@id ORDER BY (c.id=@main) DESC,dc.created_at,c.id",self.p.row_sql(Record::Contact,"c")))?;
        self.p.bind(&mut stmt)?;
        for (key, n) in [("@id", source), ("@main", num(&old["contact_id"]))] {
            let index = stmt
                .parameter_index(key)?
                .ok_or(rusqlite::Error::InvalidQuery)?;
            stmt.raw_bind_parameter(index, n)?;
        }
        let contacts = stmt
            .raw_query()
            .mapped(|r| r.get::<_, i64>(0))
            .collect::<Result<Vec<_>>>()?;
        let company = old["company_id"].as_i64();
        let company = if self.link_visible(Record::Company, company)? {
            company
        } else {
            None
        };
        let owner = num(&old["owner_id"]);
        let owner = if self.p.may_assign_owner(owner)? {
            owner
        } else {
            self.p.me()
        };
        let suffix = " (копия)";
        let name = truncate(text(&old["name"]), 255 - suffix.encode_utf16().count()) + suffix;
        self.db.execute("INSERT INTO deals(name,stage_id,company_id,contact_id,owner_id,price,source,tags,description)
            VALUES(?,?,?,?,?,?,?,?,?)",params![name,stage,company,contacts.first(),owner,num(&old["price"]),text(&old["source"]),text(&old["tags"]),text(&old["description"])])?;
        let id = self.db.last_insert_rowid();
        for n in contacts {
            self.db
                .prepare_cached("INSERT INTO deal_contacts(deal_id,contact_id) VALUES(?,?)")?
                .execute((id, n))?;
        }
        self.db.execute("INSERT INTO custom_field_values(field_id,entity_id,value)
            SELECT v.field_id,?,v.value FROM custom_field_values v JOIN custom_fields f ON f.id=v.field_id AND f.entity_type='deal' WHERE v.entity_id=?",(id,source))?;
        self.deal_event(id, &format!("Сделка создана как копия #{source}"))?;
        self.enter(id, stage, self.p.me())?;
        Ok(created(json!({"id":id})))
    }
    pub(in crate::records) fn new_contact(&self, id: i64) -> Result<JsonResponse> {
        let b = self.body;
        if b.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        let old = self.deal_row(id)?;
        let mut company = old["company_id"].as_i64();
        if !self.link_visible(Record::Company, company)? {
            company = None;
        }
        let mut new_company = String::new();
        if b.get("company_id").is_some() || b.get("company_name").is_some() {
            company = int(&b["company_id"]);
            if !self.link_visible(Record::Company, company)? {
                return Ok(error(400, "Компания не найдена"));
            }
            let name = value(&b["company_name"], 255);
            if company.is_none() && !name.is_empty() {
                let found = self.existing_company(&name)?.and_then(|v| v["id"].as_i64());
                if found.is_some() && self.link_visible(Record::Company, found)? {
                    company = found;
                } else {
                    new_company = name;
                }
            }
        }
        let mut custom = Vec::new();
        if let Some(fields) = b["custom"].as_object() {
            for (key, raw) in fields {
                let Some(f) = positive(key) else {
                    continue;
                };
                let v = text(raw).trim_matches(space);
                if v.is_empty() {
                    continue;
                }
                let Some(field) = self
                    .db
                    .prepare_cached(
                        "SELECT * FROM custom_fields WHERE id=? AND entity_type='contact'",
                    )?
                    .query_row([f], object)
                    .optional()?
                else {
                    continue;
                };
                if num(&field["api_only"]) != 0 {
                    return Ok(error(403, "Это поле заполняется только через API"));
                }
                if v.encode_utf16().count() > 1000 {
                    return Ok(error(400, "Значение слишком длинное"));
                }
                if let Some(msg) = fields::validate(&field, v) {
                    return Ok(error(400, &format!("{}: {msg}", text(&field["name"]))));
                }
                custom.push((f, v));
            }
        }
        let phone = truncate(&values::phone(&b["phone"]), 80);
        let work = truncate(&values::phone(&b["work_phone"]), 80);
        let Some(email) = values::mail(&b["email"], false) else {
            return Ok(error(400, "Проверьте почту"));
        };
        let position = value(&b["position"], 255);
        let title = if let Some(c) = company {
            self.db
                .query_row("SELECT name FROM companies WHERE id=?", [c], |r| {
                    r.get::<_, String>(0)
                })?
        } else {
            new_company.clone()
        };
        let (mut name, mut first, last) = values::person(b, &Value::Null);
        if name.is_empty() {
            let fallback = [&phone, &work, &email, &title, &position]
                .into_iter()
                .map(String::as_str)
                .chain(custom.iter().map(|(_, v)| *v))
                .map(|s| s.trim_matches(space))
                .find(|s| !s.is_empty());
            let Some(s) = fallback else {
                return Ok(error(400, "Заполните хотя бы одно поле контакта"));
            };
            name = truncate(s, 255);
            first = name.clone();
        }
        let person = json!({"name":name,"first_name":first,"last_name":last,"phone":phone,"work_phone":work,"email":email,"position":position,"company_id":company});
        let forced = match self.check_contact(&person)? {
            Duplicate::Conflict(e) => return Ok(e),
            Duplicate::Link(c) => {
                if self
                    .db
                    .prepare_cached("SELECT 1 FROM deal_contacts WHERE deal_id=? AND contact_id=?")?
                    .exists((id, c))?
                {
                    return Ok(error(409, "Контакт уже связан со сделкой"));
                }
                self.attach(id, c)?;
                self.deal_event(
                    id,
                    "Добавлен найденный контакт с тем же телефоном или почтой",
                )?;
                self.linked_contact(c, id)?;
                let enriched = self.enrich_contact(c, &phone, &work, &email)?;
                return Ok(created(
                    json!({"id":c,"deal_id":id,"linked":true,"enriched":enriched}),
                ));
            }
            Duplicate::Create(forced) => forced,
        };
        // Если совпал только ИНН, Node откатывает вставку контакта через триггер базы.
        // Проверяем под тем же IMMEDIATE до создания компании и возвращаем текст триггера.
        for &(f, v) in &custom {
            if self
                .db
                .prepare_cached(
                    "SELECT 1 FROM custom_fields f CROSS JOIN entity_keys k
                ON k.kind='contact' AND k.key='inn:'||dup_inn(?1)
                WHERE f.id=?2 AND dup_inn_field(f.name)=1 AND dup_inn(?1)<>'' LIMIT 1",
                )?
                .exists((v, f))?
            {
                return Ok(error(409, "Компания с таким ИНН уже есть"));
            }
        }
        let me = self.p.me();
        if !new_company.is_empty() {
            self.db.execute(
                "INSERT INTO companies(name,owner_id) VALUES(?,?)",
                (&new_company, me),
            )?;
            let n = self.db.last_insert_rowid();
            self.event(Company, n, "Компания создана")?;
            company = Some(n);
        }
        let contact = self.insert_person(&person, company, me, forced, "Контакт создан")?;
        for (f, v) in custom {
            self.db
                .prepare_cached(
                    "INSERT INTO custom_field_values(field_id,entity_id,value) VALUES(?,?,?)",
                )?
                .execute((f, contact, v))?;
        }
        if let Some(n) = company
            && old["company_id"] != n
            && (old["company_id"].is_null() || b["attach_company"] == true)
        {
            self.db.execute(
                "UPDATE deals SET company_id=?,updated_at=CURRENT_TIMESTAMP WHERE id=?",
                (n, id),
            )?;
            self.deal_event(id, &format!("Компания сделки: {title}"))?;
        }
        self.attach(id, contact)?;
        self.deal_event(id, &format!("Контакт добавлен: {name}"))?;
        Ok(created(json!({"id":contact,"deal_id":id})))
    }
}

impl Write<'_> {
    // После привязки контакт мог стать видимым. Чужой телефон или почта не должны
    // сорвать всю сделку, поэтому каждое дополнение проверяется отдельно.
    fn enrich_contact(&self, id: i64, phone: &str, work: &str, email: &str) -> Result<bool> {
        if self.body["enrich"] != true {
            return Ok(false);
        }
        self.adopt_contact(id, phone, work, email)
    }

    pub(in crate::records) fn adopt_contact(
        &self,
        id: i64,
        phone: &str,
        work: &str,
        email: &str,
    ) -> Result<bool> {
        let draft = json!({"phone":phone,"work_phone":work,"email":email});
        self.adopt(Contact, id, &draft)
    }

    // Дописывает в найденную запись
    // только то, что сотруднику можно видеть и править.
    pub(in crate::records) fn adopt(&self, k: Entity, id: i64, draft: &Value) -> Result<bool> {
        use crate::sql::duplicates::{emails, phone as phone_key};
        if !self.p.can(CONTACTS_EDIT)
            || !self.p.can(SEE_CONTACT_DETAILS)
            || !self.p.visible(k.record(), id, Trash::Live)?
        {
            return Ok(false);
        }
        let mut row = self.row(k, id)?;
        // Значение, занятое третьей записью, не дописывается: база отменила бы всю запись.
        let taken = |field: &str, value: &str| -> Result<bool> {
            let mut v = json!({"name":row["name"],"company_id":row["company_id"]});
            v[field] = json!(value);
            Ok(!self.hits(k, &v, &[], Some(id))?.is_empty())
        };
        let mut phones = ["phone", "work_phone"].map(|f| text(&row[f]).to_owned());
        let keys = |s: &str| {
            s.split([',', ';', '/', '\n'])
                .filter_map(phone_key)
                .collect::<Vec<_>>()
        };
        let mut have = phones.iter().flat_map(|s| keys(s)).collect::<HashSet<_>>();
        let mut changed = indexmap::IndexSet::new();
        // Второго телефона у компании нет: номер идёт в «Телефон» через запятую.
        let slots = if k == Contact { 2 } else { 1 };
        for s in ["phone", "work_phone"].map(|f| text(&draft[f])) {
            let parts = keys(s);
            if parts.iter().all(|key| have.contains(key)) || taken("phone", s)? {
                continue;
            }
            have.extend(parts);
            let slot = phones[..slots]
                .iter()
                .position(String::is_empty)
                .unwrap_or(0);
            if !phones[slot].is_empty() {
                phones[slot].push_str(", ");
            }
            phones[slot].push_str(s);
            changed.insert(slot);
        }
        let mut mails = ["email", "email2", "email3"].map(|f| text(&row[f]).to_owned());
        let mut known = mails
            .iter()
            .flat_map(|s| emails(s))
            .map(str::to_lowercase)
            .collect::<HashSet<_>>();
        let mut overflow = Vec::new();
        let fresh = ["email", "email2", "email3"]
            .map(|f| text(&draft[f]).to_lowercase())
            .join(",");
        for address in emails(&fresh) {
            if known.contains(address) || taken("email", address)? {
                continue;
            }
            let slot = mails.iter().position(String::is_empty).unwrap_or(2);
            let next = if mails[slot].is_empty() {
                address.to_owned()
            } else {
                format!("{}, {address}", mails[slot])
            };
            if slot == 2 && next.encode_utf16().count() > 500 {
                overflow.push(address);
                continue;
            }
            known.insert(address.to_owned());
            mails[slot] = next;
            changed.insert(slot + 2);
        }
        if !overflow.is_empty() {
            self.db.execute(
                "INSERT INTO entity_notes(entity_type,entity_id,user_id,body) VALUES(?,?,?,?)",
                (
                    k.kind(),
                    id,
                    self.p.me(),
                    format!("Другая почта: {}", overflow.join(", ")),
                ),
            )?;
        }
        let site = text(&draft["website"]);
        if k == Company
            && !site.is_empty()
            && text(&row["website"]).is_empty()
            && !taken("website", site)?
        {
            changed.insert(5);
        }
        let mut fields = Vec::new();
        let mut titles = Vec::new();
        for i in changed {
            let (name, title, s, limit) = match i {
                0 => ("phone", "телефон", phones[0].as_str(), 254),
                1 => ("work_phone", "рабочий телефон", phones[1].as_str(), 254),
                2 => ("email", "почта", mails[0].as_str(), 254),
                3 => ("email2", "почта 2", mails[1].as_str(), 254),
                4 => ("email3", "почта 3", mails[2].as_str(), 500),
                _ => ("website", "сайт", site, 255),
            };
            if s.encode_utf16().count() > limit {
                continue;
            }
            fields.push(name);
            titles.push(title);
            row[name] = json!(s);
        }
        if fields.is_empty() {
            return Ok(!overflow.is_empty());
        }
        self.update(k, id, &fields, &row)?;
        self.event(k, id, &format!("Дописано: {}", titles.join(", ")))?;
        Ok(true)
    }
}
