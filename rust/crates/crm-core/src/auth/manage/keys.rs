use super::*;
use crate::{
    access::catalog::{API_MCP, API_PERSONAL},
    response::forbidden,
};
use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};

pub(super) fn token() -> Result<String> {
    Ok(BASE64_URL_SAFE_NO_PAD.encode(random::<32>()?))
}

impl Request<'_> {
    pub(super) fn key(&self, p: &Policy<'_>, name: &str, id: Option<i64>) -> Result<JsonResponse> {
        let journal = |event: String| {
            let sql =
                "INSERT INTO access_activity(target_type,target_id,target_name,user_id,event,via)
                     VALUES('user',?,?,?,?,?)";
            self.db.execute(
                sql,
                params![p.me(), name, p.me(), format!("{name}: {event}"), p.via()],
            )
        };
        if let Some(id) = id {
            let sql = "SELECT kind,name FROM api_keys WHERE id=? AND user_id=?
                     AND revoked_at IS NULL";
            let Some((kind, label)) = self
                .db
                .query_row(sql, (id, p.me()), |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .optional()?
            else {
                return Ok(error(404, "Ключ не найден"));
            };
            self.db.execute(
                "UPDATE api_keys SET revoked_at=CURRENT_TIMESTAMP WHERE id=?",
                [id],
            )?;
            let api = if kind == "mcp" { "MCP" } else { "API" };
            journal(format!("ключ {api} «{label}» отозван"))?;
            return Ok(ok(json!({"ok":true})));
        }
        if p.personal_key() {
            return Ok(error(403, BROWSER));
        }
        if self.body.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        let name = text(&self.body["name"]);
        let kind = text(&self.body["kind"]);
        let bad = || error(400, "Проверьте название ключа");
        if !valid(name, 120) || self.body["kind"] != kind {
            return Ok(bad());
        }
        let (right, api) = match kind {
            "mcp" => (API_MCP, "MCP"),
            "personal" => (API_PERSONAL, "API"),
            _ => return Ok(bad()),
        };
        if !p.can(right) {
            return Ok(forbidden());
        }
        if self.db.query_row(
            "SELECT COUNT(*)>=5 FROM api_keys WHERE user_id=? AND revoked_at IS NULL",
            [p.me()],
            |r| r.get(0),
        )? {
            return Ok(error(400, "Не больше 5 действующих ключей"));
        }
        let token = format!("tcrm_{}", token()?);
        let prefix = &token[..13];
        let sql = "INSERT INTO api_keys(name,token_hash,prefix,scopes_json,user_id,kind)
                 VALUES(?,?,?,'[]',?,?)";
        self.db
            .execute(sql, params![name, hash(&token), prefix, p.me(), kind])?;
        let id = self.db.last_insert_rowid();
        journal(format!("ключ {api} «{name}» выпущен"))?;
        Ok(JsonResponse::new(
            201,
            json!({"id":id,"kind":kind,"name":name,"prefix":prefix,"token":token}).to_string(),
        ))
    }
}
