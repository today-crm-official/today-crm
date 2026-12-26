//! Массовые действия с контактами и компаниями:
//! ответственный и теги, своё поле, перенос в корзину. Задачи — в bulk.rs.
use super::*;
use bulk::ids;
use values::int;

pub(crate) enum Mass {
    Edit,
    Field,
    Delete,
}

// pluralFor: у русского и сербского три формы, у английского две.
fn form(n: usize) -> usize {
    match (n % 10, n % 100) {
        (1, 11) | (2..=4, 12..=14) => 2,
        (1, _) => 0,
        (2..=4, _) => 1,
        _ => 2,
    }
}

// ofCount: «у 3 контактов».
fn of_count(n: usize, k: Entity, lang: &str) -> String {
    let f = form(n);
    match (lang, k) {
        ("en", Contact) => format!("for {n} {}", if n == 1 { "contact" } else { "contacts" }),
        ("en", Company) => format!("for {n} {}", if n == 1 { "company" } else { "companies" }),
        ("sr", Contact) => format!("za {n} {}", ["kontakt", "kontakta", "kontakata"][f]),
        ("sr", Company) => format!("za {n} {}", ["kompaniju", "kompanije", "kompanija"][f]),
        (_, Contact) => format!(
            "у {n} {}",
            if f == 0 {
                "контакта"
            } else {
                "контактов"
            }
        ),
        (_, Company) => format!(
            "у {n} {}",
            if f == 0 {
                "компании"
            } else {
                "компаний"
            }
        ),
    }
}

// counted(n, kind, 'deleted').
fn deleted(n: usize, k: Entity, lang: &str) -> String {
    let f = form(n);
    match (lang, k) {
        ("en", Contact) => format!(
            "{n} {} deleted",
            if n == 1 { "contact" } else { "contacts" }
        ),
        ("en", Company) => format!(
            "{n} {} deleted",
            if n == 1 { "company" } else { "companies" }
        ),
        ("sr", Contact) => format!(
            "{} {n} {}",
            ["Obrisan", "Obrisana", "Obrisano"][f],
            ["kontakt", "kontakta", "kontakata"][f]
        ),
        ("sr", Company) => format!(
            "{} {n} {}",
            ["Obrisana", "Obrisane", "Obrisano"][f],
            ["kompanija", "kompanije", "kompanija"][f]
        ),
        (_, Contact) => format!(
            "{} {n} {}",
            ["Удалён", "Удалены", "Удалено"][f],
            ["контакт", "контакта", "контактов"][f]
        ),
        (_, Company) => format!(
            "{} {n} {}",
            ["Удалена", "Удалены", "Удалено"][f],
            ["компания", "компании", "компаний"][f]
        ),
    }
}

impl Write<'_> {
    pub(super) fn mass(&self, action: &Mass) -> Result<JsonResponse> {
        // Без тела JSON обращение к req.body.kind в Node бросает исключение.
        if self.body.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        match action {
            Mass::Edit => self.mass_edit(),
            Mass::Field => self.mass_field(),
            Mass::Delete => self.mass_delete(),
        }
    }

    // visibleRows: живые и видимые; невидимая запись — как несуществующая.
    fn mass_rows(&self, k: Entity, ids: &[i64]) -> Result<Option<Vec<i64>>> {
        let rows = self.p.seen_ids(k.record(), ids)?;
        Ok((rows.len() == ids.len()).then_some(rows))
    }

    fn watched_rows(&self, k: Entity, rows: &[i64]) -> Result<Vec<Value>> {
        rows.iter()
            .map(|&id| {
                self.watched(k, id)?
                    .ok_or(rusqlite::Error::QueryReturnedNoRows)
            })
            .collect()
    }

    // finish: в отмену попадают только изменившиеся строки; нечего отменять — null.
    fn mass_undo(&self, k: Entity, before: Vec<Value>, label: &str) -> Result<Value> {
        let mut changes = Vec::new();
        for before in before {
            let id = num(&before["id"]);
            let after = self
                .watched(k, id)?
                .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            if after != before {
                changes.push(json!({"table":k.table(),"id":id,"before":before,"after":after}));
            }
        }
        if changes.is_empty() {
            return Ok(Value::Null);
        }
        self.snapshot(label, Value::Array(changes))
    }

    fn mass_edit(&self) -> Result<JsonResponse> {
        let b = self.body;
        let k = Entity::parse(text(&b["kind"]));
        let action = text(&b["action"]);
        let list = ids(b, 500, int);
        let (Some(k), true, Some(list)) = (k, matches!(action, "owner" | "tags"), list) else {
            return Ok(error(400, "Проверьте записи и действие"));
        };
        if !self.p.can(CONTACTS_EDIT) {
            return Ok(error(403, "Нет прав на это действие"));
        }
        let Some(rows) = self.mass_rows(k, &list)? else {
            return Ok(error(404, "Одна из записей не найдена"));
        };
        let before = self.watched_rows(k, &rows)?;
        let of = of_count(rows.len(), k, self.lang);
        let label = if action == "owner" {
            match self.lang {
                "en" => format!("Owner changed {of}"),
                "sr" => format!("Odgovorni promenjen {of}"),
                _ => format!("Ответственный изменён {of}"),
            }
        } else {
            match self.lang {
                "en" => format!("Tags changed {of}"),
                "sr" => format!("Oznake promenjene {of}"),
                _ => format!("Теги изменены {of}"),
            }
        };
        let table = k.table();
        if action == "owner" {
            let owner = match int(&b["owner_id"]) {
                Some(n) if self.p.active_user(n)? => n,
                _ => return Ok(error(400, "Ответственный не найден")),
            };
            if before.iter().any(|r| r["owner_id"].as_i64() != Some(owner))
                && !self.p.may_place_entity_owner(Some(owner), None)?
            {
                return Ok(error(403, "Можно назначать только себе"));
            }
            for row in &before {
                if row["owner_id"].as_i64() == Some(owner) {
                    continue;
                }
                let id = num(&row["id"]);
                self.db.execute(
                    &format!("UPDATE {table} SET owner_id=? WHERE id=?"),
                    (owner, id),
                )?;
                self.log(k, id, row, &json!({"owner_id": owner}))?;
            }
        } else {
            let next = match deal::merged_tags(&before, b) {
                Ok(next) => next,
                Err(e) => return Ok(e),
            };
            for (row, tags) in before.iter().zip(next) {
                if row["tags"].as_str() == Some(tags.as_str()) {
                    continue;
                }
                let id = num(&row["id"]);
                self.db.execute(
                    &format!("UPDATE {table} SET tags=? WHERE id=?"),
                    (&tags, id),
                )?;
                self.log(k, id, row, &json!({"tags": tags}))?;
            }
        }
        let n = rows.len();
        let undo = self.mass_undo(k, before, &label)?;
        Ok(ok(json!({"ok":true,"updated":n,"undo":undo})))
    }

    fn mass_field(&self) -> Result<JsonResponse> {
        let b = self.body;
        let field = match int(&b["field_id"]) {
            Some(f) => self
                .db
                .query_row("SELECT * FROM custom_fields WHERE id=?", [f], object)
                .optional()?,
            None => None,
        };
        if field.as_ref().is_some_and(|f| num(&f["api_only"]) != 0) {
            return Ok(error(403, "Это поле заполняется только через API"));
        }
        let k = Entity::parse(text(&b["kind"]));
        let fits = k
            .zip(field.as_ref())
            .is_some_and(|(k, f)| f["entity_type"] == k.kind());
        let list = ids(b, 500, int);
        let (true, Some(k), Some(field), Some(list)) = (fits, k, field, list) else {
            return Ok(error(400, "Проверьте записи и поле"));
        };
        let Some(raw) = b["value"]
            .as_str()
            .filter(|s| s.encode_utf16().count() <= 1000)
        else {
            return Ok(error(400, "Значение слишком длинное"));
        };
        let v = raw.trim_matches(space);
        if let Some(message) = fields::validate(&field, v) {
            return Ok(error(400, message));
        }
        let Some(rows) = self.mass_rows(k, &list)? else {
            return Ok(error(404, "Одна из записей не найдена"));
        };
        let f = num(&field["id"]);
        let name = text(&field["name"]);
        let read = |id: i64| -> Result<Option<String>> {
            self.db
                .prepare_cached(
                    "SELECT value FROM custom_field_values WHERE field_id=? AND entity_id=?",
                )?
                .query_row((f, id), |r| r.get(0))
                .optional()
        };
        // Защита от дублей (ИНН) отменяет всю пачку: Node откатывает транзакцию и отвечает 409.
        self.db.execute_batch("SAVEPOINT mass_field")?;
        let mut watched = Vec::with_capacity(rows.len());
        for &id in &rows {
            let before = read(id)?;
            match self.upsert(f, id, v) {
                Err(e) if duplicates::duplicate(&e) => {
                    self.db
                        .execute_batch("ROLLBACK TO mass_field; RELEASE mass_field")?;
                    return Ok(error(409, duplicates::answer(&e)));
                }
                result => result?,
            }
            let old = before.clone().unwrap_or_default();
            if old != v {
                self.event(
                    k,
                    id,
                    &format!(
                        "Поле «{name}»: {} → {}",
                        cards::shown(&old),
                        cards::shown(v)
                    ),
                )?;
            }
            watched.push((id, before));
        }
        self.db.execute_batch("RELEASE mass_field")?;
        let mut changes = Vec::new();
        for (id, before) in watched {
            let after = read(id)?;
            if before != after {
                let row = |v: String| json!({"value": v});
                changes.push(json!({"table":"custom_field_values","fieldId":f,"entityId":id,"before":before.map(row),"after":after.map(row)}));
            }
        }
        let of = of_count(rows.len(), k, self.lang);
        let label = match self.lang {
            "en" => format!("Field “{name}” changed {of}"),
            "sr" => format!("Polje „{name}“ promenjeno {of}"),
            _ => format!("Поле «{name}» изменено {of}"),
        };
        let undo = if changes.is_empty() {
            Value::Null
        } else {
            self.snapshot(&label, Value::Array(changes))?
        };
        Ok(ok(json!({"ok":true,"updated":rows.len(),"undo":undo})))
    }

    fn mass_delete(&self) -> Result<JsonResponse> {
        let b = self.body;
        let (Some(k), Some(list)) = (Entity::parse(text(&b["kind"])), ids(b, 500, int)) else {
            return Ok(error(400, "Выберите от 1 до 500 записей без повторов"));
        };
        let Some(rows) = self.mass_rows(k, &list)? else {
            return Ok(error(404, "Одна из записей не найдена"));
        };
        let before = self.watched_rows(k, &rows)?;
        for &id in &rows {
            self.db.execute(
                &format!(
                    "UPDATE {} SET deleted_at=CURRENT_TIMESTAMP WHERE id=? AND deleted_at IS NULL",
                    k.table()
                ),
                [id],
            )?;
            self.event(k, id, "Запись перемещена в корзину")?;
        }
        let n = rows.len();
        let undo = self.mass_undo(k, before, &deleted(n, k, self.lang))?;
        Ok(ok(json!({"ok":true,"deleted":n,"undo":undo})))
    }
}
