use super::*;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const ENABLED: &str =
    "u.disabled_at IS NULL AND (u.access_until IS NULL OR u.access_until>unixepoch())
    AND NOT EXISTS(SELECT 1 FROM roles ng_r WHERE ng_r.id=u.role_id AND ng_r.kind='guest')";

pub(super) fn valid(id: i64) -> bool {
    (1..=9_007_199_254_740_991).contains(&id)
}
impl Policy<'_> {
    pub fn role_within(&self, role: &Role) -> bool {
        self.role.owner()
            || (role.rights.iter().all(|&r| self.can(r))
                && role.deals <= self.role.deals
                && (!role.all_pipelines || self.role.all_pipelines))
    }
    pub fn may_change_role(&self, role: &Role) -> bool {
        !role.owner() && (self.role.owner() || (role.id != self.role.id && self.role_within(role)))
    }
    pub fn may_assign_role(&self, role: &Role) -> bool {
        self.role.owner() || (!role.owner() && self.role_within(role))
    }
    pub fn may_assign_pipelines(&self, ids: &[i64]) -> bool {
        self.pipelines()
            .is_none_or(|mine| ids.iter().all(|id| mine.contains(id)))
    }
    pub fn may_invite_guest(&self, role: &Role, ids: &[i64]) -> bool {
        role.guest()
            && self.may_assign_role(role)
            && !ids.is_empty()
            && self.may_assign_pipelines(ids)
    }
    pub fn see_invite(&self, ids: &[i64]) -> bool {
        self.can(SETTINGS_USERS) && self.may_assign_pipelines(ids)
    }
    pub fn may_place_in_group(&self, id: Option<i64>) -> bool {
        self.scope == Scope::All || id == self.group
    }
    pub fn pipelines_within(&self, id: i64) -> Result<bool> {
        let Some(pipes) = self.pipelines() else {
            return Ok(true);
        };
        let sql = "SELECT NOT EXISTS(SELECT 1 FROM user_pipelines
                   WHERE user_id=? AND pipeline_id NOT IN (SELECT value FROM json_each(?)))";
        self.db
            .prepare_cached(sql)?
            .query_row((id, json!(pipes).to_string()), |r| r.get(0))
    }
    pub fn may_manage_user(&self, id: i64) -> Result<bool> {
        let sql =
            "SELECT u.group_id,coalesce(r.id,0),coalesce(r.kind,''),coalesce(r.rights_json,'[]'),
                   coalesce(r.deal_scope,'own'),coalesce(r.pipeline_scope,'assigned')
                   FROM users u LEFT JOIN roles r ON r.id=u.role_id WHERE u.id=?";
        let target = self
            .db
            .prepare_cached(sql)?
            .query_row([id], |r| {
                let role = Role::from_row(
                    r.get(1)?,
                    &r.get::<_, String>(2)?,
                    &r.get::<_, String>(3)?,
                    &r.get::<_, String>(4)?,
                    &r.get::<_, String>(5)?,
                );
                Ok((r.get(0)?, role))
            })
            .optional()?;
        let Some((group, role)) = target else {
            return Ok(false);
        };
        Ok(self.role.owner()
            || (id != self.me
                && self.may_assign_role(&role)
                && self.may_place_in_group(group)
                && self.pipelines_within(id)?))
    }
    pub fn may_move_role_holders(&self, id: i64) -> Result<bool> {
        if self.role.owner() {
            return Ok(true);
        }
        let mut stmt = self
            .db
            .prepare_cached("SELECT id,group_id FROM users WHERE role_id=?")?;
        let mut users = stmt.query([id])?;
        while let Some(row) = users.next()? {
            if !self.may_place_in_group(row.get(1)?) || !self.pipelines_within(row.get(0)?)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    pub fn see_access_journal(&self) -> bool {
        self.can(SETTINGS_USERS) || self.can(SETTINGS_ROLES)
    }
    pub fn may_read_access_history(&self, kind: &str, id: i64) -> Result<bool> {
        Ok(match kind {
            "role" => self.can(SETTINGS_ROLES),
            "user" => self.can(SETTINGS_USERS) && self.may_manage_user(id)?,
            _ => false,
        })
    }
    // Отключённый сотрудник может остаться в карточке. Гость не может быть ответственным.
    pub(crate) fn entity_owner_exists(&self, id: i64, keep: Option<i64>) -> Result<bool> {
        if Some(id) != keep {
            return self.active_user(id);
        }
        self.db
            .prepare_cached(
                "SELECT 1 FROM users u WHERE u.id=? AND NOT EXISTS(SELECT 1 FROM roles r WHERE
                r.id=u.role_id AND r.kind='guest')",
            )?
            .exists([id])
    }
    pub fn active_user(&self, id: i64) -> Result<bool> {
        Ok(valid(id)
            && self
                .db
                .prepare_cached(&format!(
                    "SELECT EXISTS(SELECT 1 FROM users u WHERE u.id=? AND {ENABLED})"
                ))?
                .query_row([id], |r| r.get::<_, bool>(0))?)
    }
    pub fn may_view_person(&self, id: i64) -> bool {
        valid(id) && self.people().is_none_or(|p| p.contains(&id))
    }
    pub fn may_assign_owner(&self, id: i64) -> Result<bool> {
        Ok(self.may_view_person(id) && self.active_user(id)?)
    }
    pub fn may_clear_owner(&self) -> bool {
        self.scope == Scope::All
    }
    // Полный охват пропускает даже отключённого. Маршрут проверяет active_user отдельно до политики.
    pub fn may_assign_task(&self, id: i64) -> Result<bool> {
        Ok(self.scope == Scope::All || id == self.me || self.may_assign_owner(id)?)
    }
    pub fn may_reschedule_task(&self, owner: Option<i64>) -> bool {
        self.role.owner() || owner == Some(self.me)
    }
    pub fn may_own_entity(&self, id: i64) -> Result<bool> {
        if self.can(SECTION_BASE) {
            self.active_user(id)
        } else {
            Ok(valid(id) && id == self.me)
        }
    }
    pub fn may_place_entity_owner(
        &self,
        id: Option<i64>,
        old: Option<Option<i64>>,
    ) -> Result<bool> {
        if Some(id) == old {
            return Ok(true);
        }
        match id {
            Some(id) => self.may_own_entity(id),
            None => Ok(self.can(SECTION_BASE)),
        }
    }

    pub(crate) fn via(&self) -> Option<&'static str> {
        match self.source {
            Source::Mcp => Some("mcp"),
            Source::Personal => Some("api"),
            Source::Integration | Source::Browser => None,
        }
    }
    pub fn import_grant(&self) -> Result<Option<Value>> {
        if self.role.guest() || !self.can(DEALS_IMPORT) {
            return Ok(None);
        }
        // Node ограничивает исходную выборку до фильтрации, затем каждый список отдельно.
        let mut stmt = self.db.prepare_cached(&format!(
            "SELECT u.id,u.email FROM users u WHERE {ENABLED} ORDER BY u.id LIMIT 501"
        ))?;
        let mut users = stmt.query([])?;
        let mut owners = Vec::new();
        let mut entities = Vec::new();
        while let Some(r) = users.next()? {
            let id = r.get(0)?;
            if self.may_view_person(id) && owners.len() < 500 {
                owners.push(json!({"id":id,"email":r.get::<_,String>(1)?.to_lowercase()}))
            }
            if (self.can(SECTION_BASE) || id == self.me) && entities.len() < 500 {
                entities.push(id)
            }
        }
        let mut api = vec![];
        let mut hidden = vec![];
        let mut fields = self
            .db
            .prepare_cached("SELECT id,entity_type,api_only FROM custom_fields")?;
        let mut rows = fields.query([])?;
        while let Some(r) = rows.next()? {
            let id = r.get::<_, i64>(0)?;
            if self.personal_key() && r.get::<_, i64>(2)? == 1 {
                api.push(id)
            }
            if r.get::<_, String>(1)? != "deal" && self.hidden.contains(&id) {
                hidden.push(id)
            }
        }
        Ok(Some(json!({
            "userId": self.me, "via": self.via(),
            "dealsImport": true,
            "contactsImport": self.can(CONTACTS_IMPORT),
            "dealsEdit": self.can(DEALS_EDIT),
            "contactsEdit": self.can(CONTACTS_EDIT),
            "contactsCreate": self.can(CONTACTS_CREATE),
            "pipelinesAdmin": self.can(SETTINGS_PIPELINES),
            "contactDetails": self.can(SEE_CONTACT_DETAILS),
            "vis": {
                "me": self.me, "deals": self.scope,
                "team": json!(self.team).to_string(),
                "pipes": self.pipelines().map(|p|json!(p).to_string()),
                "base": self.can(SECTION_BASE),
                "see": {
                    "contactDetails": self.can(SEE_CONTACT_DETAILS),
                    "files": self.can(SEE_FILES),
                    "notes": self.can(SEE_NOTES)
                },
                "hiddenFields": self.hidden, "guest": false
            },
            "pipelineIds": self.pipes, "assignableOwners": owners,
            "entityOwners": entities, "apiOnlyFields": api, "hiddenFields": hidden
        })))
    }

    pub fn copy_grant(
        &self,
        owner: Option<i64>,
        sources: &[Option<i64>],
        loss_reason: &str,
    ) -> Result<Value> {
        let mut owners = BTreeMap::new();
        if owner.is_none() {
            for &id in sources {
                let key = id.map_or_else(|| "null".to_owned(), |n| n.to_string());
                if owners.contains_key(&key) {
                    continue;
                }
                let keep = match id {
                    Some(id) => self.may_assign_owner(id)?,
                    None => self.may_clear_owner(),
                };
                owners.insert(key, if keep { id } else { Some(self.me) });
            }
        }
        let ids = self
            .db
            .prepare_cached(
                "SELECT id FROM custom_fields WHERE entity_type='deal' AND (NOT ? OR NOT api_only)",
            )?
            .query_map([self.personal_key()], |r| r.get::<_, i64>(0))?
            .collect::<Result<Vec<_>>>()?;
        Ok(
            json!({"actor":self.me,"via":self.via(),"ownerId":owner,"owners":owners,"fallbackOwner":self.me,"fieldIds":ids,"lossReason":loss_reason}),
        )
    }
    pub fn copy_hidden_owners(
        &self,
        ids: &[i64],
        source: i64,
        assign: bool,
    ) -> Result<Vec<(i64, String)>> {
        self.db.prepare_cached("SELECT u.id,u.name FROM users u JOIN roles r ON r.id=u.role_id
         WHERE u.id IN (SELECT value FROM json_each(?)) AND u.disabled_at IS NULL AND r.kind<>'owner'
         AND (r.kind='guest' OR r.pipeline_scope<>'all') AND NOT (? AND EXISTS
         (SELECT 1 FROM user_pipelines up WHERE up.user_id=u.id AND up.pipeline_id=?)) ORDER BY u.name COLLATE NOCASE")?
         .query_map(params![json!(ids).to_string(),assign,source],|r|Ok((r.get(0)?,r.get(1)?)))?.collect()
    }
}
