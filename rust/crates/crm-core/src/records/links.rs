use super::*;

const CHILDREN: [&str; 3] = ["entity_notes", "entity_activity", "attachments"];
fn rows(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
impl Write<'_> {
    pub(super) fn move_links(&self, k: Entity, target: i64, ids: &str) -> Result<Value> {
        let mut moved = json!({});
        let column = if k == Contact {
            "contact_id"
        } else {
            "company_id"
        };
        // Имена таблиц и столбцов задаёт только этот модуль. Порядок ключей
        // важен для совместимого snapshot_json, порядок UPDATE — для истории.
        let transfer = |out: &mut Value, table: &str, key: &str| -> Result<()> {
            let cols = if table == "channel_peers" {
                "integration_id,channel,peer"
            } else {
                "id"
            };
            let filter = if key == "entity_id" {
                "entity_type=?2 AND "
            } else {
                ""
            };
            let condition = format!("{filter}{key} IN (SELECT value FROM json_each(?1))");
            let mut select = self.db.prepare(&format!(
                "SELECT {cols},{key} AS 'from' FROM {table} WHERE {condition}"
            ))?;
            let found = if key == "entity_id" {
                select.query_map((ids, k.kind()), object)?
            } else {
                select.query_map([ids], object)?
            }
            .collect::<Result<Vec<_>>>()?;
            if !found.is_empty() {
                let sql = format!("UPDATE {table} SET {key}=?3 WHERE {condition}");
                self.db.execute(&sql, (ids, k.kind(), target))?;
            }
            out[table] = Value::Array(found);
            Ok(())
        };
        transfer(&mut moved, "deals", column)?;
        if k == Contact {
            let sql = "SELECT deal_id,contact_id AS 'from' FROM deal_contacts
                     WHERE contact_id IN (SELECT value FROM json_each(?))";
            let links = self
                .db
                .prepare(sql)?
                .query_map([ids], object)?
                .collect::<Result<Vec<_>>>()?;
            let mut added = Vec::new();
            let mut add = self
                .db
                .prepare("INSERT OR IGNORE INTO deal_contacts(deal_id,contact_id) VALUES(?,?)")?;
            for link in &links {
                let deal = num(&link["deal_id"]);
                if add.execute((deal, target))? > 0 {
                    added.push(deal)
                }
            }
            if !links.is_empty() {
                self.db.execute("DELETE FROM deal_contacts WHERE contact_id IN (SELECT value FROM json_each(?))",[ids])?;
            }
            moved["deal_links"] = Value::Array(links);
            moved["deal_links_added"] = json!(added);
        }
        transfer(&mut moved, "tasks", column)?;
        if k == Contact {
            for table in ["channel_peers", "deal_communications", "inbox_leads"] {
                transfer(&mut moved, table, column)?
            }
        } else {
            transfer(&mut moved, "contacts", column)?
        }
        for table in CHILDREN {
            transfer(&mut moved, table, "entity_id")?
        }
        Ok(moved)
    }

    pub(super) fn restore_links(&self, k: Entity, target: i64, moved: &Value) -> Result<usize> {
        let column = if k == Contact {
            "contact_id"
        } else {
            "company_id"
        };
        // После объединения связь могли переназначить вручную.
        let back = |table: &str, key: &str| -> Result<usize> {
            let mut stmt = self.db.prepare(&format!(
                "UPDATE {table} SET {key}=? WHERE id=? AND {key}=?"
            ))?;
            let mut n = 0;
            for row in rows(&moved[table]) {
                n += stmt.execute((num(&row["from"]), num(&row["id"]), target))?;
            }
            Ok(n)
        };
        let mut n = back("deals", column)? + back("tasks", column)?;
        if k == Company {
            n += back("contacts", column)?
        }
        for table in CHILDREN {
            n += back(table, "entity_id")?
        }
        if k == Contact {
            let mut link = self
                .db
                .prepare("INSERT OR IGNORE INTO deal_contacts(deal_id,contact_id) VALUES(?,?)")?;
            for row in rows(&moved["deal_links"]) {
                link.execute((num(&row["deal_id"]), num(&row["from"])))?;
            }
            let sql = "DELETE FROM deal_contacts WHERE deal_id=? AND contact_id=?
                     AND deal_id NOT IN (SELECT id FROM deals WHERE contact_id=?)";
            let mut unlink = self.db.prepare(sql)?;
            for id in rows(&moved["deal_links_added"]) {
                unlink.execute((num(id), target, target))?;
            }
            n += back("deal_communications", column)? + back("inbox_leads", column)?;
            let sql = "UPDATE channel_peers SET contact_id=? WHERE integration_id=?
                     AND channel=? AND peer=? AND contact_id=?";
            let mut peer = self.db.prepare(sql)?;
            for row in rows(&moved["channel_peers"]) {
                n += peer.execute(params![
                    num(&row["from"]),
                    num(&row["integration_id"]),
                    text(&row["channel"]),
                    text(&row["peer"]),
                    target
                ])?;
            }
        }
        Ok(n)
    }
}
