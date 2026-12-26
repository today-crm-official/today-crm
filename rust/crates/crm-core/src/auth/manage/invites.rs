use super::*;
use chrono::Datelike;
const DEAD: &str = "Приглашение не действует";
fn enabled() -> bool {
    std::env::var("TODAY_CRM_GUESTS")
        .or_else(|_| std::env::var("OPENCRM_GUESTS"))
        .as_deref()
        == Ok("1")
}
pub(super) fn access_text(term: Option<i64>) -> String {
    let Some(date) = term.and_then(|t| chrono::DateTime::from_timestamp(t + 10800, 0)) else {
        return "без срока".into();
    };
    let month = [
        "января",
        "февраля",
        "марта",
        "апреля",
        "мая",
        "июня",
        "июля",
        "августа",
        "сентября",
        "октября",
        "ноября",
        "декабря",
    ][date.month0() as usize];
    format!("до {} {month}", date.day())
}
fn label(note: &str) -> &str {
    if note.is_empty() {
        "Приглашение"
    } else {
        note
    }
}
impl Request<'_> {
    pub(super) fn revoke_invites(&self, user: i64, actor: i64) -> Result<()> {
        let now = ms() / 1000;
        let sql = "SELECT id,note FROM invites WHERE created_by=? AND accepted_at IS NULL
                 AND revoked_at IS NULL AND expires_at>?";
        let rows = self
            .db
            .prepare(sql)?
            .query_map((user, now), |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>>>()?;
        for (id, note) in rows {
            self.db
                .execute("UPDATE invites SET revoked_at=? WHERE id=?", (now, id))?;
            self.event(
                "invite",
                id,
                label(&note),
                actor,
                "приглашение отозвано: автор отключён",
            )?;
        }
        Ok(())
    }
    pub(super) fn invite(&self, p: &Policy<'_>, id: Option<i64>) -> Result<JsonResponse> {
        if !enabled() {
            return Ok(error(404, "Не найдено"));
        }
        if let Some(id) = id {
            let row = self
                .db
                .query_row(
                    "SELECT note,pipeline_ids_json FROM invites WHERE id=?",
                    [id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?;
            let missing = || error(404, "Приглашение не найдено");
            let Some((note, raw)) = row else {
                return Ok(missing());
            };
            let pipes = serde_json::from_str::<Vec<i64>>(&raw)
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            if !p.see_invite(&pipes) {
                return Ok(missing());
            }
            let now = ms() / 1000;
            let sql = "UPDATE invites SET revoked_at=? WHERE id=? AND accepted_at IS NULL
                     AND revoked_at IS NULL AND expires_at>?";
            if self.db.execute(sql, (now, id, now))? == 0 {
                return Ok(error(409, "Приглашение уже не действует"));
            }
            self.event("invite", id, label(&note), p.me(), "приглашение отозвано")?;
            return Ok(ok(json!({"ok":true})));
        }
        let b = self.body;
        let Some(role) = self
            .saved(int(&b["role_id"]).unwrap_or_default())?
            .filter(|r| r.role.guest())
        else {
            return Ok(error(400, "Выберите гостевую роль"));
        };
        if b["pipeline_ids"].as_array().is_none_or(Vec::is_empty) {
            return Ok(error(400, GUEST_PIPES));
        }
        let Some(ids) = ids(&b["pipeline_ids"]) else {
            return Ok(error(400, PIPES));
        };
        if !p.may_invite_guest(&role.role, &ids) {
            return Ok(forbidden());
        }
        let raw = json!(ids).to_string();
        let sql = "SELECT name FROM pipelines WHERE id IN (SELECT value FROM json_each(?))
                 ORDER BY id";
        let names = self
            .db
            .prepare(sql)?
            .query_map([&raw], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>>>()?;
        if names.len() != ids.len() {
            return Ok(error(400, PIPES));
        }
        let now = ms() / 1000;
        let access = &b["access"];
        let Ok(until) = access_until(access, now, false) else {
            return Ok(error(400, "Проверьте срок доступа"));
        };
        let note = text(&b["note"]);
        if (!b["note"].is_null() && !b["note"].is_string()) || len(note) > 120 {
            return Ok(error(400, "Для кого приглашение — до 120 знаков"));
        }
        let expires = (now + 7 * 86400).min(until.unwrap_or(i64::MAX));
        let sql = "SELECT COUNT(*)>=100 FROM invites WHERE accepted_at IS NULL
                 AND revoked_at IS NULL AND expires_at>?";
        if self.db.query_row(sql, [now], |r| r.get(0))? {
            return Ok(error(400, "Не больше 100 действующих приглашений"));
        }
        let token = keys::token()?;
        let sql = "INSERT INTO invites(token_hash,role_id,pipeline_ids_json,access_json,
                                       note,created_by,created_at,expires_at)
                 VALUES(?,?,?,?,?,?,?,?)";
        self.db.execute(
            sql,
            params![
                hash(&token),
                role.role.id,
                raw,
                crate::response::stringify(access),
                note,
                p.me(),
                now,
                expires
            ],
        )?;
        let id = self.db.last_insert_rowid();
        let who = if note.is_empty() {
            String::new()
        } else {
            format!(" для «{note}»")
        };
        let term = if let Some(days) = access["days"].as_f64() {
            format!("срок {days} дней")
        } else if until.is_some() {
            format!("срок {}", access_text(until))
        } else {
            access_text(None)
        };
        self.event(
            "invite",
            id,
            label(note),
            p.me(),
            &format!(
                "приглашение{who}: роль «{}», воронки «{}», {term}",
                role.name,
                names.join("», «")
            ),
        )?;
        Ok(JsonResponse::new(
            201,
            json!({"id":id,"token":token,"path":format!("/invite/{token}"),"expires_at":expires})
                .to_string(),
        ))
    }
    fn invite_failure(&self, key: &str, status: u16, msg: &str) -> JsonResponse {
        if self.password.is_some() {
            self.attempts.fail(key, ms());
            log::failure(self.ip, "invite");
        }
        error(status, msg)
    }
    pub(crate) fn visit(&self, token: &str, accept: bool) -> password::Step {
        if !enabled() {
            return Ok(error(404, "Не найдено"));
        }
        let row = self.live_invite(token)?;
        let Some(row) = row else {
            let key = format!("invite:{}", self.ip);
            return Ok(self
                .blocked(&key, false)
                .unwrap_or_else(|| self.invite_failure(&key, 404, DEAD)));
        };
        let number = |key: &str| row[key].as_i64().ok_or(rusqlite::Error::InvalidQuery);
        let id = number("id")?;
        let key = format!("invite-id:{id}");
        if let Some(r) = self.blocked(&key, false) {
            return Ok(r);
        }
        let role = self
            .saved(number("role_id")?)?
            .ok_or(rusqlite::Error::InvalidQuery)?;
        let raw = row["pipeline_ids_json"]
            .as_str()
            .ok_or(rusqlite::Error::InvalidQuery)?;
        let pipes = self
            .db
            .prepare(
                "SELECT id FROM pipelines WHERE id IN (SELECT value FROM json_each(?)) ORDER BY id",
            )?
            .query_map([raw], |r| r.get::<_, i64>(0))?
            .collect::<Result<Vec<_>>>()?;
        let author = user::read(
            self.db,
            user::Credential::Employee(number("created_by")?),
            ms(),
        )?;
        let may = if let Some(u) = author {
            let principal = Principal::Employee {
                user: Box::new(u),
                via: None,
                key_id: None,
            };
            Policy::load(self.db, &principal)?.is_some_and(|p| {
                p.can(SETTINGS_USERS)
                    && (pipes.is_empty() || p.may_invite_guest(&role.role, &pipes))
            })
        } else {
            false
        };
        if !may {
            return Ok(self.invite_failure(&key, 404, DEAD));
        }
        if !accept {
            // До принятия ссылки гость не должен узнать имена автора, роли или воронок.
            let name = self
                .db
                .query_row("SELECT value FROM app_settings WHERE key='name'", [], |r| {
                    r.get::<_, Option<String>>(0)
                })
                .optional()?
                .flatten()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "today CRM".into());
            return Ok(ok(json!({"account":name})));
        }
        let b = self.body;
        let (name, email, password) = (
            text(&b["name"]),
            text(&b["email"]),
            b["password"].as_str().unwrap_or(""),
        );
        if !valid(name, 120)
            || !valid(email, 254)
            || !email.contains('@')
            || !(10..=1024).contains(&len(password))
        {
            return Ok(error(400, BAD_DATA));
        }
        let mail = email.to_lowercase();
        let digest = self.encoded()?;
        let now = ms() / 1000;
        // Проверяем отказы до первой записи под тем же IMMEDIATE: занятая почта
        // оставляет приглашение действующим, даже если воронки уже удалили.
        if !self
            .db
            .prepare("SELECT 1 FROM invites WHERE id=? AND expires_at>?")?
            .exists((id, now))?
        {
            return Ok(error(404, DEAD));
        }
        if self.email_taken(&mail, None)? {
            return Ok(self.invite_failure(&key, 409, DUPLICATE));
        }
        if pipes.is_empty() {
            return Ok(error(404, DEAD));
        }
        let access = serde_json::from_str(row["access_json"].as_str().unwrap_or(""))
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let until = access_until(&access, now, true).map_err(|_| rusqlite::Error::InvalidQuery)?;
        self.db.execute(
            "INSERT INTO users(name,email,password_hash,role_id,access_until) VALUES(?,?,?,?,?)",
            params![name, mail, digest, role.role.id, until],
        )?;
        let uid = self.db.last_insert_rowid();
        let sql = "INSERT INTO user_pipelines(user_id,pipeline_id) SELECT ?,id FROM pipelines
                 WHERE id IN (SELECT value FROM json_each(?))";
        self.db.execute(sql, (uid, raw))?;
        self.db.execute(
            "UPDATE invites SET user_id=?,accepted_at=? WHERE id=?",
            (uid, now, id),
        )?;
        self.journal(
            uid,
            name,
            uid,
            &format!(
                "принял приглашение от «{}»",
                row["author_name"].as_str().unwrap_or("—")
            ),
        )?;
        Ok(self.sign_in(uid, 201)?)
    }
}

impl Request<'_> {
    pub(super) fn live_invite(&self, token: &str) -> Result<Option<Value>> {
        if !enabled() {
            return Ok(None);
        }
        Ok(
            if token.len() == 43
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                let sql = "SELECT i.id,i.pipeline_ids_json,i.access_json,i.role_id,
                              i.created_by,a.name author_name
                     FROM invites i LEFT JOIN users a ON a.id=i.created_by WHERE i.token_hash=?
                     AND i.accepted_at IS NULL AND i.revoked_at IS NULL
                     AND i.expires_at>unixepoch() AND i.role_id IN (SELECT id FROM roles
                     WHERE kind='guest')";
                self.db.query_row(sql, [hash(token)], object).optional()?
            } else {
                None
            },
        )
    }
}
