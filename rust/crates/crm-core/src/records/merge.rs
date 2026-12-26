use super::*;
use std::collections::BTreeMap;

fn integer(v: &Value) -> Option<i64> {
    v.as_f64().filter(|x| x.fract() == 0.).map(|x| x as i64)
}
fn selection(b: &Value) -> Option<(Entity, i64, Vec<i64>)> {
    let k = Entity::parse(b["kind"].as_str()?)?;
    let target = integer(&b["target_id"])?;
    let sources = b["source_ids"].as_array()?;
    if !(1..=10).contains(&sources.len()) {
        return None;
    }
    let mut ids = Vec::new();
    for raw in sources {
        let id = integer(raw)?;
        if id <= 0 || target == id || ids.contains(&id) {
            return None;
        }
        ids.push(id)
    }
    Some((k, target, ids))
}
impl Write<'_> {
    // «Это разные записи»: пары группы больше не показываются.
    pub(super) fn dismiss(&self) -> Result<JsonResponse> {
        let b = self.body;
        if b.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        let kind = b["kind"].as_str().and_then(Entity::parse);
        // idList(ids, 20): от 1 до 20 разных целых больше нуля.
        let ids = b["ids"].as_array().and_then(|list| {
            let mut ids = Vec::new();
            for raw in list {
                let id = integer(raw).filter(|id| *id > 0)?;
                if ids.contains(&id) {
                    return None;
                }
                ids.push(id);
            }
            (1..=20).contains(&ids.len()).then_some(ids)
        });
        let (Some(k), Some(mut ids)) = (kind, ids) else {
            return Ok(error(400, "Проверьте записи"));
        };
        for &n in &ids {
            if !self.p.visible(k.record(), n, Trash::Live)? {
                return Ok(error(404, "Одна из записей не найдена"));
            }
        }
        ids.sort_unstable();
        let name = b["kind"].as_str().unwrap_or_default();
        for (i, &a) in ids.iter().enumerate() {
            for &b in &ids[i + 1..] {
                self.db
                    .prepare_cached(
                        "INSERT OR IGNORE INTO duplicate_dismissals (kind,a_id,b_id,user_id) VALUES (?,?,?,?)",
                    )?
                    .execute(params![name, a, b, self.p.me()])?;
            }
        }
        Ok(ok(json!({"ok":true})))
    }
}

struct Merge {
    k: Entity,
    id: i64,
    sources: Vec<i64>,
    target: Value,
    saved: Value,
    fields: Vec<i64>,
    custom: BTreeMap<i64, String>,
}
impl Write<'_> {
    pub(super) fn merge(&self) -> Result<JsonResponse> {
        let b = self.body;
        if b.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        let Some((k, id, sources)) = selection(b) else {
            return Ok(error(
                400,
                "Выберите главную запись и от 1 до 10 записей, которые к ней присоединить",
            ));
        };
        if !self.p.can(CONTACTS_DELETE) {
            return Ok(error(
                403,
                "Объединять может сотрудник с правом изменять и удалять записи",
            ));
        }
        let all: Vec<_> = std::iter::once(id).chain(sources.iter().copied()).collect();
        for &n in &all {
            if !self.p.visible(k.record(), n, Trash::Live)? {
                return Ok(error(404, "Одна из записей не найдена"));
            }
        }
        let target = self.row(k, id)?;
        if b.get("values") == Some(&Value::Null) {
            return Ok(error(500, "Ошибка сервера"));
        }
        let mut saved = json!({});
        for &f in k.fields() {
            let v = &b["values"][f];
            let invalid = || error(400, "Проверьте значения полей");
            if matches!(f, "owner_id" | "company_id") {
                let owner = values::int(v);
                if owner.is_none()
                    && !v.is_null()
                    && v != ""
                    && v != false
                    && v.as_f64() != Some(0.)
                {
                    return Ok(invalid());
                }
                saved[f] = json!(owner);
            } else {
                if !v.is_null() && !v.is_string() {
                    return Ok(invalid());
                }
                let s = text(v).trim_matches(space);
                if s.encode_utf16().count() > cards::limit(f) {
                    return Ok(error(400, "Слишком длинное значение"));
                }
                saved[f] = s.into();
            }
        }
        if saved["name"] == "" {
            return Ok(error(400, "Укажите название"));
        }
        let owner = saved["owner_id"].as_i64();
        let keep = target["owner_id"].as_i64();
        if let Some(n) = owner
            && !self.p.entity_owner_exists(n, keep)?
        {
            return Ok(error(400, "Ответственный не найден"));
        }
        if !self.p.may_place_entity_owner(owner, Some(keep))? {
            return Ok(error(403, "Можно назначать только себе"));
        }
        if let Some(n) = saved["company_id"].as_i64() {
            if !self.p.visible(Record::Company, n, Trash::Live)? {
                return Ok(error(400, "Компания не найдена"));
            }
        } else if let Some(n) = target["company_id"].as_i64()
            && !self.p.visible(Record::Company, n, Trash::Live)?
        {
            saved["company_id"] = n.into()
        }
        let invalid = || error(400, "Проверьте дополнительные поля");
        if let Some(c) = b.get("custom")
            && !c.is_object()
        {
            return Ok(if c.is_null() {
                error(500, "Ошибка сервера")
            } else {
                invalid()
            });
        }
        let definitions = self
            .db
            .prepare("SELECT *,dup_inn_field(name) AS inn FROM custom_fields WHERE entity_type=?")?
            .query_map([k.kind()], object)?
            .collect::<Result<Vec<_>>>()?;
        let mut custom = BTreeMap::new();
        if let Some(map) = b["custom"].as_object() {
            for (key, v) in map {
                let Some(f) = definitions
                    .iter()
                    .find(|f| num(&f["id"]).to_string() == *key)
                else {
                    return Ok(invalid());
                };
                let Some(s) = v.as_str().filter(|s| s.encode_utf16().count() <= 1000) else {
                    return Ok(invalid());
                };
                let field = num(&f["id"]);
                let s = s.trim_matches(space);
                // Старое значение разрешено переносить, даже если изменились правила поля.
                let sql = "SELECT 1 FROM custom_field_values WHERE field_id=? AND value=?
                         AND entity_id IN (SELECT value FROM json_each(?))";
                let stored = self.db.prepare(sql)?.exists((field, s, stringify(&all)))?;
                if !stored && let Some(msg) = fields::validate(f, s) {
                    return Ok(error(400, msg));
                }
                custom.insert(field, s.to_owned());
            }
        }
        let mut inns = Vec::new();
        let mut fields = Vec::new();
        for f in definitions {
            let field = num(&f["id"]);
            fields.push(field);
            if f["inn"].as_f64() == Some(1.) {
                inns.push(match custom.get(&field) {
                    Some(s) => s.clone(),
                    None => self.previous(field, id)?,
                })
            }
        }
        let mut was = HashSet::new();
        for &n in &all {
            was.extend(self.hits(k, &self.row(k, n)?, &self.inns(k, n)?, None)?)
        }
        if let Some(h) = self
            .hits(k, &saved, &inns, None)?
            .iter()
            .find(|h| !all.contains(&h.0) && !was.contains(*h))
        {
            return self.conflict(k, h);
        }
        self.combine(Merge {
            k,
            id,
            sources,
            target,
            saved,
            fields,
            custom,
        })
    }

    fn retry(&self, k: Entity, id: i64, write: impl Fn() -> Result<()>) -> Result<()> {
        match write() {
            Err(e) if duplicates::duplicate(&e) => {
                self.force(k, id)?;
                self.actor.allowing(true, write)
            }
            result => result,
        }
    }

    fn combine(&self, m: Merge) -> Result<JsonResponse> {
        let Merge {
            k,
            id,
            sources,
            target,
            saved,
            fields,
            custom,
        } = m;
        let ids = stringify(&sources);
        let names = self
            .db
            .prepare(&format!(
                "SELECT name FROM {} WHERE id IN (SELECT value FROM json_each(?))",
                k.table()
            ))?
            .query_map([&ids], |r| Ok(format!("«{}»", r.get::<_, String>(0)?)))?
            .collect::<Result<Vec<_>>>()?
            .join(", ");
        let sql = "SELECT field_id,value FROM custom_field_values WHERE entity_id=?
                 AND field_id IN (SELECT value FROM json_each(?))";
        let previous = self
            .db
            .prepare(sql)?
            .query_map((id, stringify(&fields)), object)?
            .collect::<Result<Vec<_>>>()?;
        let moved = self.move_links(k, id, &ids)?;
        // Освобождаем телефон и ИНН до переноса значений в главную карточку.
        let sql = format!(
            "UPDATE {} SET deleted_at=CURRENT_TIMESTAMP,merged_into=?
                         WHERE id IN (SELECT value FROM json_each(?))",
            k.table()
        );
        self.db.execute(&sql, (id, &ids))?;
        self.retry(k, id, || {
            self.update(k, id, k.fields(), &saved)?;
            for (&f, v) in &custom {
                if v.is_empty() {
                    self.db.execute(
                        "DELETE FROM custom_field_values WHERE field_id=? AND entity_id=?",
                        (f, id),
                    )?;
                } else {
                    self.upsert(f, id, v)?
                }
            }
            Ok(())
        })?;
        self.event(k, id, &format!("Объединено с {names}"))?;
        let snapshot = stringify(
            json!({"target":target,"targetCustom":previous,"fieldIds":fields,"moved":moved}),
        );
        let label = format!("«{}» ← {names}", text(&saved["name"]));
        self.db.execute(
            "INSERT INTO entity_merges(kind,target_id,source_ids_json,label,snapshot_json,user_id)
                VALUES(?,?,?,?,?,?)",
            params![k.kind(), id, ids, label, snapshot, self.p.me()],
        )?;
        let merge = self.db.last_insert_rowid();
        let title = match (k, self.lang) {
            (Contact, "en") => "Contacts merged",
            (Company, "en") => "Companies merged",
            (Contact, "sr") => "Kontakti spojeni",
            (Company, "sr") => "Kompanije spojene",
            (Contact, _) => "Контакты объединены",
            (Company, _) => "Компании объединены",
        };
        let undo = self.token(
            &format!("{title}: {}", sources.len() + 1),
            json!([{"custom":"merge","payload":{"id":merge}}]),
        )?;
        Ok(ok(json!({"ok":true,"id":merge,"target_id":id,"undo":undo})))
    }

    pub(super) fn unmerge(&self, merge: i64, action: Option<(&str, &str)>) -> Result<JsonResponse> {
        let sql = "SELECT * FROM entity_merges WHERE id=?
                 AND (? OR created_at>=datetime('now','-30 days'))";
        let row = self
            .db
            .query_row(sql, (merge, action.is_some()), object)
            .optional()?;
        let missing = || {
            if action.is_some() {
                forbidden()
            } else {
                error(404, "Объединение не найдено или старше 30 дней")
            }
        };
        let Some(row) = row else { return Ok(missing()) };
        let k = Entity::parse(text(&row["kind"])).ok_or(rusqlite::Error::InvalidQuery)?;
        let id = num(&row["target_id"]);
        if !self.p.visible(k.record(), id, Trash::Include)? {
            return Ok(missing());
        }
        if action.is_none() && !row["undone_at"].is_null() {
            return Ok(error(410, "Объединение уже отменено"));
        }
        if !self.p.can(CONTACTS_EDIT) || !self.p.can(CONTACTS_DELETE) {
            return Ok(forbidden());
        }
        if !self.p.visible(k.record(), id, Trash::Live)? {
            return Ok(if action.is_some() {
                forbidden()
            } else {
                error(404, "Главная запись не найдена")
            });
        }
        if let Some((token, label)) = action
            && !row["undone_at"].is_null()
        {
            return self.used(token, label, 0, 1);
        }
        let snapshot = crate::json::stored(text(&row["snapshot_json"]))?;
        let sources = crate::json::stored(text(&row["source_ids_json"]))?;
        let restored = self.restore_links(k, id, &snapshot["moved"])?;
        self.retry(k, id, || {
            self.update(k, id, k.fields(), &snapshot["target"])?;
            let remove = "DELETE FROM custom_field_values WHERE entity_id=?
                        AND field_id IN (SELECT value FROM json_each(?))";
            self.db
                .execute(remove, (id, stringify(&snapshot["fieldIds"])))?;
            let sql = "INSERT INTO custom_field_values(field_id,entity_id,value) VALUES(?,?,?)";
            let mut insert = self.db.prepare(sql)?;
            for field in snapshot["targetCustom"]
                .as_array()
                .ok_or(rusqlite::Error::InvalidQuery)?
            {
                insert.execute((num(&field["field_id"]), id, text(&field["value"])))?;
            }
            Ok(())
        })?;
        let sql = format!(
            "UPDATE {} SET deleted_at=NULL,merged_into=NULL
                         WHERE merged_into=? AND id=?",
            k.table()
        );
        for source in sources.as_array().ok_or(rusqlite::Error::InvalidQuery)? {
            let n = num(source);
            self.retry(k, n, || {
                self.db.execute(&sql, (id, n))?;
                Ok(())
            })?;
        }
        self.db.execute(
            "UPDATE entity_merges SET undone_at=CURRENT_TIMESTAMP,undone_by=? WHERE id=?",
            (self.p.me(), merge),
        )?;
        self.event(k, id, "Объединение отменено")?;
        match action {
            Some((token, label)) => self.used(token, label, 1, 0),
            None => Ok(ok(
                json!({"ok":true,"restored":restored,"source_ids":sources}),
            )),
        }
    }
}
