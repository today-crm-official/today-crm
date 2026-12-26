use super::*;
pub(crate) fn validate(f: &Value, v: &str) -> Option<&'static str> {
    if v.is_empty() {
        return None;
    }
    match text(&f["field_type"]) {
        "number" if !crate::query::number(v).is_some_and(f64::is_finite) => Some("Введите число"),
        "date"
            if v.len() != 10
                || chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").is_err()
                || !v.bytes().enumerate().all(|(i, b)| {
                    if matches!(i, 4 | 7) {
                        b == b'-'
                    } else {
                        b.is_ascii_digit()
                    }
                }) =>
        {
            Some("Введите дату")
        }
        "url"
            if !["http://", "https://"]
                .iter()
                .any(|s| v.get(..s.len()).is_some_and(|p| p.eq_ignore_ascii_case(s))) =>
        {
            Some("Нужен адрес с http:// или https://")
        }
        "select"
            if !crate::json::stored(text(&f["options_json"]))
                .ok()
                .and_then(|a| a.as_array().map(|list| list.iter().any(|item| item == v)))
                .unwrap_or(false) =>
        {
            Some("Выберите вариант из списка")
        }
        _ => None,
    }
}
impl Write<'_> {
    pub(super) fn upsert(&self, field: i64, id: i64, v: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO custom_field_values(field_id,entity_id,value) VALUES(?,?,?) ON
                CONFLICT(field_id,entity_id) DO UPDATE SET value=excluded.value",
            (field, id, v),
        )?;
        Ok(())
    }

    pub(super) fn previous(&self, field: i64, id: i64) -> Result<String> {
        Ok(self
            .db
            .query_row(
                "SELECT value FROM custom_field_values WHERE field_id=? AND entity_id=?",
                (field, id),
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default())
    }

    pub(super) fn field(&self, field: i64, id: i64) -> Result<JsonResponse> {
        let missing = || error(404, "Запись или поле не найдены");
        let Some(f) = self
            .db
            .query_row("SELECT * FROM custom_fields WHERE id=?", [field], object)
            .optional()?
        else {
            return Ok(missing());
        };
        let kind = Entity::parse(text(&f["entity_type"]));
        let (record, right) = match kind {
            Some(k) => (k.record(), CONTACTS_EDIT),
            None if f["entity_type"] == "deal" => (Record::Deal, DEALS_EDIT),
            None => return Ok(missing()),
        };
        if !self.p.visible(record, id, Trash::Live)? {
            return Ok(missing());
        }
        if !self.p.can(right) {
            return Ok(forbidden());
        }
        if num(&f["api_only"]) != 0 {
            return Ok(error(403, "Это поле заполняется только через API"));
        }
        if self.body.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        let Some(s) = self.body["value"]
            .as_str()
            .filter(|v| v.encode_utf16().count() <= 1000)
        else {
            return Ok(error(400, "Значение слишком длинное"));
        };
        let v = s.trim_matches(space);
        if let Some(msg) = validate(&f, v) {
            return Ok(error(400, msg));
        }
        let before = self.previous(field, id)?;
        let Some(k) = kind else {
            self.upsert(field, id, v)?;
            if before != v {
                self.deal_event(id, &format!("Поле «{}» изменено", text(&f["name"])))?;
            }
            return Ok(ok(json!({"ok":true,"value":v})));
        };
        let hidden = self.p.hidden_fields().contains(&field);
        if !self.p.may_write_field(field, Some(&before)) {
            return Ok(ok(json!({"ok":true,"value":""})));
        }
        let name = text(&f["name"]);
        let changed: bool = self.db.query_row(
            "SELECT dup_inn_field(?)=1 AND dup_inn(?)<>dup_inn(?)",
            (name, v, &before),
            |r| r.get(0),
        )?;
        let hit = if changed {
            self.hits(k, &Value::Null, &[v.to_owned()], Some(id))?
                .into_iter()
                .next()
        } else {
            None
        };
        if let Some(h) = &hit
            && !self.can_force(true)
        {
            return self.conflict(k, h);
        }
        self.actor.allowing(hit.is_some(), || -> Result<()> {
            if let Some((n, _)) = hit {
                self.force(k, id)?;
                self.event(
                    k,
                    id,
                    &format!("Оставлен дублем #{n} по решению администратора"),
                )?;
            }
            self.upsert(field, id, v)?;
            if before != v {
                self.event(
                    k,
                    id,
                    &format!(
                        "Поле «{name}»: {} → {}",
                        cards::shown(&before),
                        cards::shown(v)
                    ),
                )?
            }
            Ok(())
        })?;
        Ok(ok(json!({"ok":true,"value":if hidden{""}else{v}})))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_dates() {
        let field = json!({"field_type": "date"});
        for day in ["0050-03-01", "0001-01-01", "2024-02-29"] {
            assert_eq!(validate(&field, day), None, "{day}");
        }
        for day in ["2026-02-29", "2026-13-01", "2026-2-01", "вчера"] {
            assert_eq!(validate(&field, day), Some("Введите дату"), "{day}");
        }
    }
}
