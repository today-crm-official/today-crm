use super::*;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Edit {
    Save,
    Reset,
    Enable,
    Disable,
    Revoke,
}
impl Edit {
    pub(super) fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "password" => Self::Reset,
            "enable" => Self::Enable,
            "disable" => Self::Disable,
            "revoke-keys" => Self::Revoke,
            _ => return None,
        })
    }
}
const LAST: &str = "Нельзя убрать последнего администратора";
const TERM: &str = "Срок доступа задаётся только гостю";
const BAD: &str = "Проверьте данные сотрудника";
const ROLE: &str = "Выберите роль сотрудника";

impl Request<'_> {
    fn group(&self, id: Option<i64>) -> Result<String> {
        match id {
            None => Ok("без отдела".into()),
            Some(id) => Ok(format!(
                "«{}»",
                self.db
                    .query_row("SELECT name FROM user_groups WHERE id=?", [id], |r| r
                        .get::<_, String>(0))
                    .optional()?
                    .unwrap_or_else(|| "undefined".into())
            )),
        }
    }
    fn assigned(&self, id: i64) -> Result<Vec<i64>> {
        self.db
            .prepare("SELECT pipeline_id FROM user_pipelines WHERE user_id=? ORDER BY pipeline_id")?
            .query_map([id], |r| r.get(0))?
            .collect()
    }
    fn view(&self, p: &Policy<'_>, id: i64, status: u16) -> Result<JsonResponse> {
        let mut row = self.db.query_row(
            "SELECT id,name,email,group_id,role_id,disabled_at,access_until FROM users WHERE id=?",
            [id],
            object,
        )?;
        let all = self.assigned(id)?;
        let shown = all
            .iter()
            .filter(|n| p.pipelines().is_none_or(|ids| ids.contains(n)))
            .collect::<Vec<_>>();
        row["pipeline_ids"] = json!(shown);
        if shown.len() != all.len() {
            row["pipelines_hidden"] = true.into()
        }
        Ok(JsonResponse::new(status, row.to_string()))
    }
    fn replace_pipes(&self, id: i64, name: &str, actor: i64, new: &[i64]) -> Result<()> {
        let old = self.assigned(id)?;
        if new == old {
            return Ok(());
        }
        let mut changes = vec![];
        for (from, to, sign) in [(new, old.as_slice(), "+"), (&old[..], new, "−")] {
            for n in from.iter().filter(|n| to.binary_search(n).is_err()) {
                let pipe = self
                    .db
                    .query_row("SELECT name FROM pipelines WHERE id=?", [n], |r| {
                        r.get::<_, String>(0)
                    })
                    .optional()?
                    .unwrap_or_else(|| format!("№{n}"));
                changes.push(format!("{sign} {pipe}"));
            }
        }
        self.db
            .execute("DELETE FROM user_pipelines WHERE user_id=?", [id])?;
        self.db.execute(
            "INSERT INTO user_pipelines(user_id,pipeline_id) SELECT ?,value FROM json_each(?)",
            (id, json!(new).to_string()),
        )?;
        self.journal(id, name, actor, &format!("воронки: {}", changes.join(", ")))
    }
    fn last(&self, old: &Value) -> Result<bool> {
        if old["kind"] != "owner" || old["active"] != 1 {
            return Ok(false);
        }
        let sql = "SELECT COUNT(*)<=1 FROM users u JOIN roles r ON r.id=u.role_id
                 WHERE r.kind='owner' AND u.disabled_at IS NULL
                 AND (u.access_until IS NULL OR u.access_until>unixepoch())";
        self.db.query_row(sql, [], |row| row.get(0))
    }
    fn revoke(&self, id: i64) -> Result<usize> {
        let sql = "UPDATE api_keys SET revoked_at=CURRENT_TIMESTAMP
                 WHERE user_id=? AND revoked_at IS NULL";
        self.db.execute(sql, [id])
    }
    pub(super) fn user(&self, p: &Policy<'_>, id: Option<i64>, op: Edit) -> password::Step {
        let b = self.body;
        if op == Edit::Save
            && [
                "role",
                "deal_access",
                "task_access",
                "contact_access",
                "company_access",
                "permissions",
            ]
            .iter()
            .any(|k| b.get(*k).is_some())
        {
            return Ok(error(400, "Права задаёт роль"));
        }
        let Some(id) = id else {
            return self.save(p, None, &Value::Null);
        };
        let sql = "SELECT u.name,u.email,u.group_id,u.role_id,u.disabled_at,u.access_until,
                        r.kind,r.name role_name,u.disabled_at IS NULL
                 AND (u.access_until IS NULL OR u.access_until>unixepoch()) active
                 FROM users u LEFT JOIN roles r ON r.id=u.role_id WHERE u.id=?";
        let Some(old) = self.db.query_row(sql, [id], object).optional()? else {
            return Ok(error(404, "Сотрудник не найден"));
        };
        if !p.may_manage_user(id)? {
            return Ok(forbidden());
        }
        let name = old["name"].as_str().unwrap_or("");
        let journal = |msg: &str| self.journal(id, name, p.me(), msg);
        match op {
            Edit::Save => return self.save(p, Some(id), &old),
            Edit::Reset => {
                if !b["password"]
                    .as_str()
                    .is_some_and(|v| (10..=1024).contains(&len(v)))
                {
                    return Ok(error(400, "Пароль — от 10 знаков"));
                }
                let keep = id == p.me();
                self.replace_password(id, keep, self.encoded()?)?;
                journal(if keep {
                    "пароль изменён, другие входы завершены"
                } else {
                    "пароль задан администратором, входы завершены"
                })?;
                return Ok(ok(json!({"ok":true})));
            }
            Edit::Disable => {
                if self.last(&old)? {
                    return Ok(error(409, LAST));
                }
                if old["disabled_at"].is_null() {
                    self.db
                        .execute("UPDATE users SET disabled_at=unixepoch() WHERE id=?", [id])?;
                    journal("вход отключён")?;
                }
                self.db
                    .execute("DELETE FROM sessions WHERE user_id=?", [id])?;
                self.revoke(id)?;
                self.revoke_invites(id, p.me())?;
            }
            Edit::Enable => {
                if !old["disabled_at"].is_null() {
                    self.db
                        .execute("UPDATE users SET disabled_at=NULL WHERE id=?", [id])?;
                    journal("вход включён")?;
                }
            }
            Edit::Revoke => {
                let revoked = self.revoke(id)?;
                if revoked != 0 {
                    journal(&format!("личные ключи отозваны: {revoked}"))?
                }
                return Ok(ok(json!({"revoked":revoked})));
            }
        }
        Ok(self.view(p, id, 200)?)
    }
    fn save(&self, p: &Policy<'_>, id: Option<i64>, old: &Value) -> password::Step {
        let b = self.body;
        let pick = |k: &str| b.get(k).unwrap_or(&old[k]);
        let name = text(pick("name"));
        let mail = text(pick("email")).to_lowercase();
        let password = b["password"].as_str().unwrap_or("");
        let group = int(pick("group_id"));
        if !valid(name, 120)
            || !valid(text(pick("email")), 254)
            || !mail.contains('@')
            || (id.is_none() && len(password) < 10)
            || (group.is_some()
                && !self
                    .db
                    .prepare("SELECT 1 FROM user_groups WHERE id=?")?
                    .exists([group])?)
        {
            return Ok(error(400, BAD));
        }
        if id.is_some() && !p.may_place_in_group(group) {
            return Ok(forbidden());
        }
        let role_id = int(&b["role_id"]);
        let guest = old["kind"] == "guest";
        let role =
            if id.is_none() || (b.get("role_id").is_some() && role_id != old["role_id"].as_i64()) {
                let Some(target) = self.saved(role_id.unwrap_or_default())? else {
                    return Ok(error(400, ROLE));
                };
                if id.is_none() && target.role.guest() {
                    return Ok(error(400, "Гостя приглашают по ссылке"));
                }
                if guest != target.role.guest() {
                    return Ok(error(400, GUEST_CHANGE));
                }
                if target.role.scope_conflict() {
                    return Ok(error(400, CONFLICT));
                }
                if id.is_none() && b.get("access_until").is_some() {
                    return Ok(error(400, TERM));
                }
                if !p.may_assign_role(&target.role) || !p.may_place_in_group(group) {
                    return Ok(forbidden());
                }
                if !target.role.owner() && self.last(old)? {
                    return Ok(error(409, LAST));
                }
                Some(target)
            } else {
                None
            };
        let until = if let Some(term) = b.get("access_until") {
            if !guest {
                return Ok(error(400, TERM));
            }
            match access_until(term, ms() / 1000, false) {
                Ok(term) => Some(term),
                Err(msg) => return Ok(error(400, msg)),
            }
        } else {
            None
        };
        let pipes = if let Some(raw) = b.get("pipeline_ids") {
            let Some(ids) = ids(raw) else {
                return Ok(error(400, PIPES));
            };
            if !p.may_assign_pipelines(&ids) {
                return Ok(forbidden());
            }
            if self.db.query_row(
                "SELECT COUNT(*) FROM pipelines WHERE id IN (SELECT value FROM json_each(?))",
                [json!(ids).to_string()],
                |r| r.get::<_, i64>(0),
            )? != ids.len() as i64
            {
                return Ok(error(400, PIPES));
            }
            if guest && ids.is_empty() {
                return Ok(error(400, GUEST_PIPES));
            }
            Some(ids)
        } else {
            None
        };
        // В Node уникальность почты проверяет INSERT после scrypt.
        let digest = if id.is_none() {
            Some(self.encoded()?)
        } else {
            None
        };
        if self.email_taken(&mail, id)? {
            return Ok(error(409, DUPLICATE));
        }
        let (id, status) = if let Some(id) = id {
            self.db.execute(
                "UPDATE users SET name=?,email=?,group_id=? WHERE id=?",
                params![name, mail, group, id],
            )?;
            if let Some(target) = role {
                self.db.execute(
                    "UPDATE users SET role_id=? WHERE id=?",
                    (target.role.id, id),
                )?;
                self.journal(
                    id,
                    name,
                    p.me(),
                    &format!(
                        "роль «{}» → «{}»",
                        old["role_name"].as_str().unwrap_or("—"),
                        target.name
                    ),
                )?;
            }
            let before = old["group_id"].as_i64();
            if before != group {
                self.journal(
                    id,
                    name,
                    p.me(),
                    &format!("отдел {} → {}", self.group(before)?, self.group(group)?),
                )?
            }
            (id, 200)
        } else {
            let target = role.ok_or(rusqlite::Error::InvalidQuery)?;
            self.db.execute(
                "INSERT INTO users(name,email,password_hash,group_id,role_id) VALUES(?,?,?,?,?)",
                params![
                    name,
                    mail,
                    digest.ok_or(rusqlite::Error::InvalidQuery)?,
                    group,
                    target.role.id
                ],
            )?;
            let id = self.db.last_insert_rowid();
            let suffix = if group.is_some() {
                format!(", отдел {}", self.group(group)?)
            } else {
                String::new()
            };
            self.journal(
                id,
                name,
                p.me(),
                &format!("добавлен в CRM с ролью «{}»{suffix}", target.name),
            )?;
            (id, 201)
        };
        if let Some(ids) = pipes {
            self.replace_pipes(id, name, p.me(), &ids)?
        }
        if let Some(term) = until
            && term != old["access_until"].as_i64()
        {
            self.db
                .execute("UPDATE users SET access_until=? WHERE id=?", (term, id))?;
            self.journal(
                id,
                name,
                p.me(),
                &format!("доступ: {}", invites::access_text(term)),
            )?;
        }
        Ok(self.view(p, id, status)?)
    }
}
