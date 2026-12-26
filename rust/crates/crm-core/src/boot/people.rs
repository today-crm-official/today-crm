use super::*;
use crate::access::Role;

impl Context<'_> {
    pub(super) fn users(&self) -> Result<JsonResponse> {
        if self.p.role().guest() {
            let people = self.p.guest_users_sql();
            let sql = format!(
                "SELECT u.id,u.name FROM users u WHERE u.id IN ({people})
                               ORDER BY u.name COLLATE NOCASE"
            );
            let rows = self.rows(&sql, &[])?;
            return Ok(ok(self.p.present_all(Kind::User, rows)?));
        }
        let mut rows = self.rows(
            "SELECT u.id,u.name,u.email,u.group_id,g.name group_name,u.role_id,
                    r.name role_name,r.kind role_kind,u.disabled_at,u.access_until
             FROM users u LEFT JOIN user_groups g ON g.id=u.group_id
             LEFT JOIN roles r ON r.id=u.role_id ORDER BY u.name COLLATE NOCASE",
            &[],
        )?;
        if self.p.can(SETTINGS_USERS) {
            let mut assignments = HashMap::<i64, Vec<i64>>::new();
            let mut stmt = self.db.prepare_cached(
                "SELECT user_id,pipeline_id FROM user_pipelines ORDER BY user_id,pipeline_id",
            )?;
            let mut ids = stmt.query([])?;
            while let Some(row) = ids.next()? {
                assignments
                    .entry(row.get(0)?)
                    .or_default()
                    .push(row.get(1)?);
            }
            for row in &mut rows {
                let mut ids = assignments
                    .remove(&row["id"].as_i64().ok_or(rusqlite::Error::InvalidQuery)?)
                    .unwrap_or_default();
                let total = ids.len();
                if let Some(visible) = self.p.pipelines() {
                    ids.retain(|id| visible.contains(id));
                }
                let hidden = ids.len() < total;
                row["pipeline_ids"] = ids.into();
                if hidden {
                    row["pipelines_hidden"] = true.into();
                }
            }
        }
        Ok(ok(rows))
    }

    pub(super) fn user_groups(&self) -> Result<JsonResponse> {
        if self.p.role().guest() {
            return Ok(ok(json!([])));
        }
        let sql = "SELECT g.id,g.name,COUNT(u.id) members FROM user_groups g
                   LEFT JOIN users u ON u.group_id=g.id GROUP BY g.id
                   ORDER BY g.name COLLATE NOCASE,g.id";
        Ok(ok(self.rows(sql, &[])?))
    }

    pub(super) fn roles(&self) -> Result<JsonResponse> {
        let sql = "SELECT r.id,r.name,r.kind,r.builtin,r.rights_json,r.deal_scope,r.pipeline_scope,
                     (SELECT COUNT(*) FROM users u WHERE u.role_id=r.id AND u.disabled_at IS NULL
                      AND (u.access_until IS NULL OR u.access_until>unixepoch()))
                   FROM roles r ORDER BY CASE r.kind WHEN 'owner' THEN 0 ELSE 1 END,
                     r.builtin IS NULL,r.name COLLATE NOCASE,r.id";
        let mut stmt = self.db.prepare_cached(sql)?;
        let roles = stmt
            .query_map([], |r| {
                let text = |i: usize| r.get::<_, String>(i);
                let role = Role::from_row(r.get(0)?, &text(2)?, &text(4)?, &text(5)?, &text(6)?);
                let pipes = if role.all_pipelines {
                    "all"
                } else {
                    "assigned"
                };
                Ok(json!({
                    "id": role.id, "name": text(1)?, "kind": role.kind,
                    "builtin": r.get::<_, Option<String>>(3)?, "rights": role.rights(),
                    "deal_scope": role.deals, "pipeline_scope": pipes, "users": r.get::<_, i64>(7)?
                }))
            })?
            .collect::<Result<Vec<_>>>()?;
        Ok(ok(roles))
    }
}
