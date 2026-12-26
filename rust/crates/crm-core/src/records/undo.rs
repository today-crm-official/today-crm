use super::*;
const CREATED: [&str; 4] = [
    "tasks",
    "stage_trigger_runs",
    "deal_stage_history",
    "deal_field_history",
];
const HISTORY: [&str; 2] = ["deal_stage_history", "deal_field_history"];

pub(super) fn supported(changes: &Value) -> bool {
    let Some(list) = changes.as_array() else {
        return false;
    };
    if changes[0]["custom"] == "merge" {
        return true;
    }
    !list.is_empty()
        && list.iter().all(|c| {
            let table = text(&c["table"]);
            if c["created"].is_array() {
                CREATED.contains(&table)
            } else {
                matches!(
                    table,
                    "deals" | "contacts" | "companies" | "tasks" | "custom_field_values"
                )
            }
        })
}

// Границы безопасны только внутри IMMEDIATE, где между чтениями нет чужой записи.
fn last(db: &Connection, table: &str) -> Result<i64> {
    db.prepare_cached(&format!("SELECT COALESCE(MAX(rowid),0) FROM {table}"))?
        .query_row([], |r| r.get(0))
}

pub(super) struct Snapshot {
    before: Vec<Value>,
    fields: Vec<(i64, i64, Option<String>)>,
    start: Vec<i64>,
}
impl Write<'_> {
    fn watched_deal(&self, id: i64) -> Result<Option<Value>> {
        let mut row=self.db.prepare_cached("SELECT id,stage_id,loss_reason,owner_id,tags,board_position,deleted_at FROM deals WHERE id=?")?
            .query_row([id],object).optional()?;
        // В JSON Node у целой позиции нет десятичной точки, даже если SQLite вернула REAL.
        if let Some(ref mut d) = row
            && let Some(n) = d["board_position"].as_f64()
            && n.fract() == 0.0
            && n.abs() < 9_007_199_254_740_992.0
        {
            d["board_position"] = json!(n as i64);
        }
        Ok(row)
    }
    pub(super) fn watch_deal(&self, id: i64) -> Result<Snapshot> {
        self.watch_deals(&[id], None)
    }
    fn field_snapshot(&self, field: i64, id: i64) -> Result<Option<String>> {
        self.db
            .prepare_cached(
                "SELECT value FROM custom_field_values WHERE field_id=? AND entity_id=?",
            )?
            .query_row((field, id), |r| r.get(0))
            .optional()
    }
    pub(super) fn watch_deals(&self, ids: &[i64], field: Option<i64>) -> Result<Snapshot> {
        let mut before = Vec::with_capacity(ids.len());
        let mut fields = Vec::new();
        for &id in ids {
            before.push(
                self.watched_deal(id)?
                    .ok_or(rusqlite::Error::QueryReturnedNoRows)?,
            );
            if let Some(f) = field {
                fields.push((f, id, self.field_snapshot(f, id)?));
            }
        }
        Ok(Snapshot {
            before,
            fields,
            start: CREATED
                .iter()
                .map(|t| last(self.db, t))
                .collect::<Result<_>>()?,
        })
    }
    pub(super) fn finish_deal(&self, snap: Snapshot, label: &str) -> Result<Value> {
        let mut changes = Vec::new();
        for before in snap.before {
            let id = num(&before["id"]);
            let after = self
                .watched_deal(id)?
                .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            if after != before {
                changes.push(json!({"table":"deals","id":id,"before":before,"after":after}));
            }
        }
        for (f, id, before) in snap.fields {
            let after = self.field_snapshot(f, id)?;
            if before != after {
                let row = |v: String| json!({"value":v});
                changes.push(json!({"table":"custom_field_values","fieldId":f,"entityId":id,"before":before.map(row),"after":after.map(row)}));
            }
        }
        for (table, start) in CREATED.into_iter().zip(snap.start) {
            let ids = self
                .db
                .prepare_cached(&format!("SELECT rowid FROM {table} WHERE rowid>?"))?
                .query_map([start], |r| r.get::<_, i64>(0))?
                .collect::<Result<Vec<_>>>()?;
            if !ids.is_empty() {
                changes.push(json!({"table":table,"created":ids}));
            }
        }
        if changes.iter().all(|c| HISTORY.contains(&text(&c["table"]))) {
            return Ok(Value::Null);
        }
        self.snapshot(label, Value::Array(changes))
    }
}
impl Write<'_> {
    pub(super) fn token(&self, label: &str, changes: Value) -> Result<Value> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| rusqlite::Error::InvalidQuery)?;
        let token = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        self.db.execute(
            "INSERT INTO undo_actions(token,user_id,label,changes_json) VALUES(?,?,?,?)",
            (&token, self.p.me(), label, stringify(changes)),
        )?;
        Ok(json!({"token":token,"label":label}))
    }

    pub(super) fn snapshot(&self, label: &str, changes: Value) -> Result<Value> {
        self.db.execute(
            "DELETE FROM undo_actions WHERE created_at < datetime('now','-1 day')",
            [],
        )?;
        self.token(label, changes)
    }

    pub(super) fn watched(&self, k: Entity, id: i64) -> Result<Option<Value>> {
        self.db
            .query_row(
                &format!(
                    "SELECT id,owner_id,tags,deleted_at FROM {} WHERE id=?",
                    k.table()
                ),
                [id],
                object,
            )
            .optional()
    }

    pub(super) fn delete(&self, k: Entity, id: i64) -> Result<JsonResponse> {
        if self.p.decide(k.record(), id, Action::Delete)? != Decision::Allowed {
            return Ok(error(404, "Запись не найдена"));
        }
        let before = self.watched(k, id)?;
        self.db.execute(
            &format!(
                "UPDATE {} SET deleted_at=CURRENT_TIMESTAMP WHERE id=? AND deleted_at IS NULL",
                k.table()
            ),
            [id],
        )?;
        self.event(k, id, "Запись перемещена в корзину")?;
        let after = self.watched(k, id)?;
        let label = match (k, self.lang) {
            (Contact, "en") => "1 contact deleted",
            (Company, "en") => "1 company deleted",
            (Contact, "sr") => "Obrisan 1 kontakt",
            (Company, "sr") => "Obrisana 1 kompanija",
            (Contact, _) => "Удалён 1 контакт",
            (Company, _) => "Удалена 1 компания",
        };
        let undo = self.snapshot(
            label,
            json!([{"table":k.table(),"id":id,"before":before,"after":after}]),
        )?;
        Ok(ok(json!({"ok":true,"undo":undo})))
    }

    pub(super) fn restore(&self, k: Entity, id: i64) -> Result<JsonResponse> {
        if self.p.decide(k.record(), id, Action::Restore)? != Decision::Allowed {
            return Ok(error(404, "Запись не найдена в корзине"));
        }
        let sql = format!(
            "UPDATE {} SET deleted_at=NULL WHERE id=?
                         AND deleted_at IS NOT NULL AND merged_into IS NULL",
            k.table()
        );
        if let Err(e) = self.db.execute(&sql, [id]) {
            if !duplicates::duplicate(&e) {
                return Err(e);
            }
            let mut inns = self.inns(k, id)?;
            inns.truncate(1);
            let hits = self.hits(k, &self.row(k, id)?, &inns, Some(id))?;
            return match hits.first() {
                Some(hit) => self.conflict(k, hit),
                None => Ok(error(409, duplicates::message(k))),
            };
        }
        self.event(k, id, "Запись восстановлена из корзины")?;
        Ok(done())
    }

    fn allowed(&self, c: &Value) -> Result<bool> {
        if c["table"] == "deals" {
            let id = num(&c["id"]);
            if self.watched_deal(id)?.is_none() {
                return Ok(true);
            }
            let right = match (
                c["before"]["deleted_at"].is_null(),
                c["after"]["deleted_at"].is_null(),
            ) {
                (true, false) => DEALS_CREATE,
                (false, true) => DEALS_DELETE,
                _ => DEALS_EDIT,
            };
            return Ok(self.p.can(right) && self.p.visible(Record::Deal, id, Trash::Include)?);
        }
        if c["table"] == "tasks" {
            let id = num(&c["id"]);
            if self.watched_task(id)?.is_none() {
                return Ok(true);
            }
            let right = match (
                c["before"]["deleted_at"].is_null(),
                c["after"]["deleted_at"].is_null(),
            ) {
                (true, false) => TASKS_CREATE,
                (false, true) => TASKS_DELETE,
                _ => TASKS_EDIT,
            };
            return Ok(self.p.can(right) && self.p.see_tasks(&[id])?);
        }
        if let Some(k) = Entity::from_table(text(&c["table"])) {
            let id = num(&c["id"]);
            if self.watched(k, id)?.is_none() {
                return Ok(true);
            }
            let right = match (
                c["before"]["deleted_at"].is_null(),
                c["after"]["deleted_at"].is_null(),
            ) {
                (true, false) => CONTACTS_CREATE,
                (false, true) => CONTACTS_DELETE,
                _ => CONTACTS_EDIT,
            };
            return Ok(self.p.can(right) && self.p.visible(k.record(), id, Trash::Include)?);
        }
        let kind: Option<String> = self
            .db
            .query_row(
                "SELECT entity_type FROM custom_fields WHERE id=?",
                [num(&c["fieldId"])],
                |r| r.get(0),
            )
            .optional()?;
        if kind.as_deref() == Some("deal") {
            return Ok(self.p.can(DEALS_EDIT)
                && self
                    .p
                    .visible(Record::Deal, num(&c["entityId"]), Trash::Include)?);
        }
        let Some(k) = kind.as_deref().and_then(Entity::parse) else {
            return Ok(false);
        };
        Ok(self.p.can(CONTACTS_EDIT)
            && self
                .p
                .visible(k.record(), num(&c["entityId"]), Trash::Include)?)
    }

    fn revert(&self, c: &Value) -> Result<bool> {
        let before = &c["before"];
        if c["table"] == "deals" {
            let id = num(&c["id"]);
            if self.watched_deal(id)?.as_ref() != Some(&c["after"]) {
                return Ok(false);
            }
            self.db.prepare_cached("UPDATE deals SET stage_id=?,loss_reason=?,owner_id=?,tags=?,board_position=?,deleted_at=?,updated_at=CURRENT_TIMESTAMP WHERE id=?")?
                .execute(params![num(&before["stage_id"]),text(&before["loss_reason"]),before["owner_id"].as_i64(),text(&before["tags"]),before["board_position"].as_f64(),before["deleted_at"].as_str(),id])?;
            return Ok(true);
        }
        if c["table"] == "tasks" {
            let id = num(&c["id"]);
            if self.watched_task(id)?.as_ref() != Some(&c["after"]) {
                return Ok(false);
            }
            // Заголовок и связи могли поменяться независимо. Снимок Node их не содержит.
            self.db.prepare_cached(
                "UPDATE tasks SET completed_at=?,completion_result=?,owner_id=?,task_type=?,
                 important=?,due_at=?,duration_minutes=?,all_day=?,deleted_at=?,deleted_by=? WHERE id=?",
            )?.execute(params![
                before["completed_at"].as_str(),
                text(&before["completion_result"]),
                before["owner_id"].as_i64(),
                text(&before["task_type"]),
                num(&before["important"]),
                before["due_at"].as_str(),
                num(&before["duration_minutes"]),
                num(&before["all_day"]),
                before["deleted_at"].as_str(),
                before["deleted_by"].as_i64(),
                id
            ])?;
            return Ok(true);
        }
        let result = if let Some(k) = Entity::from_table(text(&c["table"])) {
            let id = num(&c["id"]);
            if self.watched(k, id)?.as_ref() != Some(&c["after"]) {
                return Ok(false);
            }
            self.db.execute(
                &format!(
                    "UPDATE {} SET owner_id=?,tags=?,deleted_at=? WHERE id=?",
                    k.table()
                ),
                (
                    before["owner_id"].as_i64(),
                    text(&before["tags"]),
                    before["deleted_at"].as_str(),
                    id,
                ),
            )
        } else {
            let ids = (num(&c["fieldId"]), num(&c["entityId"]));
            let current: Option<String> = self
                .db
                .query_row(
                    "SELECT value FROM custom_field_values WHERE field_id=? AND entity_id=?",
                    ids,
                    |r| r.get(0),
                )
                .optional()?;
            if current.as_deref() != c["after"]["value"].as_str() {
                return Ok(false);
            }
            if let Some(v) = before["value"].as_str() {
                self.db.execute(
                    "INSERT INTO custom_field_values(field_id,entity_id,value) VALUES(?,?,?) ON
                CONFLICT(field_id,entity_id) DO UPDATE SET value=excluded.value",
                    (ids.0, ids.1, v),
                )
            } else {
                self.db.execute(
                    "DELETE FROM custom_field_values WHERE field_id=? AND entity_id=?",
                    ids,
                )
            }
        };
        match result {
            Ok(_) => Ok(true),
            Err(e) if duplicates::duplicate(&e) => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub(super) fn undo(&self, token: &str) -> Result<JsonResponse> {
        if token.len() != 32
            || !token
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            return Ok(error(400, "Неверная отметка действия"));
        }
        let sql = "SELECT label,changes_json FROM undo_actions WHERE token=? AND user_id=?
                 AND used_at IS NULL AND created_at>=datetime('now','-15 minutes')";
        let row = self
            .db
            .query_row(sql, (token, self.p.me()), object)
            .optional()?;
        let Some(row) = row else {
            return Ok(error(
                410,
                "Отменить уже нельзя: прошло больше 15 минут или действие уже отменено",
            ));
        };
        let changes = crate::json::stored(text(&row["changes_json"]))?;
        if !supported(&changes) {
            return Ok(forbidden());
        }
        let label = text(&row["label"]);
        if changes[0]["custom"] == "merge" {
            return self.unmerge(num(&changes[0]["payload"]["id"]), Some((token, label)));
        }
        let list = changes.as_array().unwrap();
        let rows = || list.iter().filter(|c| !c["created"].is_array());
        for change in rows() {
            if !self.allowed(change)? {
                return Ok(forbidden());
            }
        }
        // Задачи правил отменяются вместе со сделкой. Отдельное право нужно только чистой постановке.
        if rows().next().is_none() {
            for c in list.iter().filter(|c| c["table"] == "tasks") {
                if !self.p.can(TASKS_DELETE)
                    || !self.p.see_tasks(
                        &c["created"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(num)
                            .collect::<Vec<_>>(),
                    )?
                {
                    return Ok(forbidden());
                }
            }
        }
        let mut restored = 0;
        let mut deals = indexmap::IndexSet::<i64>::new();
        let mut skipped = 0;
        let mut keep = Vec::new();
        let history = HISTORY
            .iter()
            .map(|t| last(self.db, t))
            .collect::<Result<Vec<_>>>()?;
        for change in rows().rev() {
            if self.revert(change)? {
                if change["table"] == "deals" {
                    deals.insert(num(&change["id"]));
                }
                if change["table"] == "tasks"
                    && let Some(deal) = self
                        .db
                        .prepare_cached("SELECT deal_id FROM tasks WHERE id=?")?
                        .query_row([num(&change["id"])], |r| r.get::<_, Option<i64>>(0))?
                {
                    deals.insert(deal);
                }
                restored += 1;
                if let Some(k) = Entity::from_table(text(&change["table"])) {
                    self.event(k, num(&change["id"]), &format!("Отменено: {label}"))?;
                }
            } else {
                if change["table"] == "deals" {
                    keep.push(num(&change["id"]));
                }
                skipped += 1
            }
        }
        for (table, start) in HISTORY.into_iter().zip(history) {
            self.db
                .prepare_cached(&format!("DELETE FROM {table} WHERE id>?"))?
                .execute([start])?;
        }
        let keep = stringify(keep);
        for c in list.iter().filter(|c| c["created"].is_array()) {
            let table = text(&c["table"]);
            let ids = stringify(&c["created"]);
            let filter = "rowid IN (SELECT value FROM json_each(?)) AND (deal_id IS NULL OR deal_id NOT IN (SELECT value FROM json_each(?)))";
            if table == "tasks" {
                let mut stmt = self.db.prepare_cached(&format!(
                    "SELECT DISTINCT deal_id FROM tasks WHERE deal_id IS NOT NULL AND {filter}"
                ))?;
                for deal in stmt.query_map((&ids, &keep), |r| r.get::<_, i64>(0))? {
                    deals.insert(deal?);
                }
            }
            // Имя проверено по закрытому списку CREATED до первой записи.
            self.db
                .prepare_cached(&format!("DELETE FROM {table} WHERE {filter}"))?
                .execute((&ids, &keep))?;
        }
        for deal in deals {
            self.deal_event(deal, &format!("Отменено: {label}"))?;
        }
        self.used(token, label, restored, skipped)
    }

    pub(super) fn used(
        &self,
        token: &str,
        label: &str,
        restored: usize,
        skipped: usize,
    ) -> Result<JsonResponse> {
        self.db.execute(
            "UPDATE undo_actions SET used_at=CURRENT_TIMESTAMP WHERE token=?",
            [token],
        )?;
        Ok(ok(
            json!({"ok":true,"label":label,"restored":restored,"skipped":skipped}),
        ))
    }
}
