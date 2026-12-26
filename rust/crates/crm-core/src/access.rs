//! Права действуют в пределах одного снимка вместе с результатом auth::authenticate.
pub mod catalog;

use crate::auth::{Principal, Via};
use catalog::*;
use regex::Regex;
use rusqlite::{Connection, Result};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Own,
    Group,
    All,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Browser,
    Personal,
    Mcp,
    Integration,
}

#[derive(Debug)]
pub struct Role {
    pub id: i64,
    pub kind: String,
    pub deals: Scope,
    pub all_pipelines: bool,
    rights: Vec<Right>,
}

impl Role {
    pub fn from_row(id: i64, kind: &str, json: &str, deals: &str, pipes: &str) -> Self {
        let codes = serde_json::from_str::<Vec<serde_json::Value>>(json).unwrap_or_default();
        Self::new(id, kind, deals, pipes, |r| {
            codes.iter().any(|c| c == r.code())
        })
    }
    fn new(id: i64, kind: &str, deals: &str, pipes: &str, has: impl Fn(Right) -> bool) -> Self {
        Self::build(id, kind, deals, pipes, |entry| {
            (kind != "guest" || entry.guest) && has(entry.code)
        })
    }

    // В roleInput Node проверяет границы и пишет журнал до фильтрации
    // гостевых прав. Эту роль нельзя использовать для авторизации.
    pub(crate) fn for_save(
        id: i64,
        kind: &str,
        codes: &[serde_json::Value],
        deals: &str,
        pipes: &str,
    ) -> Self {
        Self::build(id, kind, deals, pipes, |entry| {
            codes.iter().any(|c| c == entry.code.code())
        })
    }

    fn build(id: i64, kind: &str, deals: &str, pipes: &str, has: impl Fn(&Entry) -> bool) -> Self {
        let owner = kind == "owner";
        let guest = kind == "guest";
        let rights = RIGHTS
            .iter()
            .filter(|r| owner || has(r))
            .map(|r| r.code)
            .collect();
        Self {
            id,
            kind: kind.into(),
            rights,
            deals: if owner || guest || deals == "all" {
                Scope::All
            } else if deals == "group" {
                Scope::Group
            } else {
                Scope::Own
            },
            all_pipelines: owner || (!guest && pipes == "all"),
        }
    }
    pub fn rights(&self) -> &[Right] {
        &self.rights
    }
    pub fn guest(&self) -> bool {
        self.kind == "guest"
    }
    pub fn owner(&self) -> bool {
        self.kind == "owner"
    }
    pub fn scope_conflict(&self) -> bool {
        (!self.all_pipelines && self.rights.contains(&SETTINGS_PIPELINES))
            || ((!self.all_pipelines || self.deals != Scope::All)
                && self
                    .rights
                    .iter()
                    .any(|r| matches!(*r, SETTINGS_INTEGRATIONS | SETTINGS_MAINTENANCE)))
    }
    pub fn assignable(&self) -> bool {
        !self.guest() && !self.scope_conflict()
    }
    pub fn may_replace(&self, old: &Role) -> bool {
        old.guest() == self.guest() && (self.guest() || self.assignable())
    }
}

// Почему роль нельзя назначить сотруднику (roleAssignError). role — строка таблицы roles.
pub(crate) fn assign_error(role: &serde_json::Value) -> Option<&'static str> {
    let text = |k: &str| role[k].as_str().unwrap_or_default();
    let role = Role::from_row(
        role["id"].as_i64().unwrap_or_default(),
        text("kind"),
        text("rights_json"),
        text("deal_scope"),
        text("pipeline_scope"),
    );
    if role.guest() {
        Some("Гостя приглашают по ссылке")
    } else {
        role.scope_conflict()
            .then_some(crate::auth::manage::CONFLICT)
    }
}

pub struct Policy<'db> {
    db: &'db Connection,
    me: i64,
    group: Option<i64>,
    role: Role,
    source: Source,
    scope: Scope,
    team: Vec<i64>,
    pipes: Option<Vec<i64>>,
    hidden: Vec<i64>,
}

pub(crate) fn messenger(s: &str) -> bool {
    static FIELD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("telegram|телеграм|^tg$|whats ?app|ватсап|вотсап").unwrap());
    FIELD.is_match(&s.to_lowercase())
}

impl<'db> Policy<'db> {
    pub fn load(db: &'db Connection, actor: &Principal) -> Result<Option<Self>> {
        let (me, group, role, source, pipes) = match actor {
            Principal::Anonymous => return Ok(None),
            Principal::Integration { .. } => (
                0,
                None,
                Role::from_row(0, "owner", "", "", ""),
                Source::Integration,
                None,
            ),
            Principal::Employee { user, via, .. } => {
                let role = Role::new(
                    user.role_id,
                    &user.role_kind,
                    &user.deal_scope,
                    &user.pipeline_scope,
                    |r| user.rights.iter().any(|s| s == r.code()),
                );
                let pipes = if role.all_pipelines {
                    None
                } else {
                    Some(user.pipeline_ids.clone().unwrap_or_default())
                };
                (
                    user.id,
                    user.group_id,
                    role,
                    match via {
                        None => Source::Browser,
                        Some(Via::Api) => Source::Personal,
                        Some(Via::Mcp) => Source::Mcp,
                    },
                    pipes,
                )
            }
        };
        // Отсутствие отдела сужает видимость сделок, но не ранг роли при назначении другой роли.
        let scope = if group.is_none() && role.deals == Scope::Group {
            Scope::Own
        } else {
            role.deals
        };
        let team = if scope == Scope::Group {
            db.prepare_cached("SELECT id FROM users WHERE group_id=? ORDER BY id")?
                .query_map([group], |row| row.get(0))?
                .collect::<Result<_>>()?
        } else {
            vec![]
        };
        let mut hidden = vec![];
        if !role.rights.contains(&SEE_CONTACT_DETAILS) {
            let mut stmt=db.prepare_cached("SELECT id,name FROM custom_fields WHERE entity_type IN ('contact','company') ORDER BY id")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                if messenger(&row.get::<_, String>(1)?) {
                    hidden.push(row.get(0)?)
                }
            }
        }
        Ok(Some(Self {
            db,
            me,
            group,
            role,
            source,
            scope,
            team,
            pipes,
            hidden,
        }))
    }
    pub fn me(&self) -> i64 {
        self.me
    }
    pub fn role(&self) -> &Role {
        &self.role
    }
    pub fn source(&self) -> Source {
        self.source
    }
    pub fn scope(&self) -> Scope {
        self.scope
    }
    pub fn people(&self) -> Option<&[i64]> {
        match self.scope {
            Scope::All => None,
            Scope::Own => Some(std::slice::from_ref(&self.me)),
            Scope::Group => Some(&self.team),
        }
    }
    pub fn pipelines(&self) -> Option<&[i64]> {
        self.pipes.as_deref()
    }
    pub fn hidden_fields(&self) -> &[i64] {
        &self.hidden
    }
    pub fn can(&self, right: Right) -> bool {
        self.role.rights.contains(&right)
    }
    pub fn personal_key(&self) -> bool {
        matches!(self.source, Source::Personal | Source::Mcp)
    }
    pub fn browser_owner(&self) -> bool {
        self.role.owner() && self.source == Source::Browser
    }
    pub fn may_configure_telegram(&self, enabled: bool) -> bool {
        enabled && self.browser_owner() && self.can(SETTINGS_INTEGRATIONS)
    }
    pub fn may_write_field_api(&self, api_only: bool) -> bool {
        !api_only || !self.personal_key()
    }
    pub fn mcp_tool_allowed(&self, rights: &[Right], write: bool) -> bool {
        rights.iter().all(|&r| self.can(r)) && (!write || !browser_only(rights))
    }
}
pub fn browser_only(rights: &[Right]) -> bool {
    rights.iter().any(|r| {
        matches!(
            *r,
            SETTINGS_USERS | SETTINGS_ROLES | SETTINGS_INTEGRATIONS | SETTINGS_MAINTENANCE
        )
    })
}

/// Срок в Москве при создании приглашения. При принятии уже проверенная дата может быть сегодняшней.
pub fn access_until(
    body: &serde_json::Value,
    now: i64,
    accepting: bool,
) -> std::result::Result<Option<i64>, &'static str> {
    const INVALID: &str = "Проверьте срок доступа";
    if body.as_object().is_none_or(|fields| fields.len() != 1)
        || now.unsigned_abs() > 9_007_199_254_740_991
    {
        return Err(INVALID);
    }
    if body["forever"] == true {
        return Ok(None);
    }
    if let Some(days) = body["days"]
        .as_f64()
        .filter(|d| [7., 14., 30., 90.].contains(d))
    {
        return Ok(Some(now + days as i64 * 86400));
    }
    let raw = body["until"].as_str().ok_or(INVALID)?;
    let date = chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").map_err(|_| INVALID)?;
    let until = date.and_hms_opt(20, 59, 59).unwrap().and_utc().timestamp();
    if raw.len() != 10 || date.to_string() != raw || (!accepting && until - 86400 < now) {
        return Err(INVALID);
    }
    Ok(Some(until))
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn invited_term_like_node() {
        for (args, expected) in crate::node_answers::of("accessUntilOf") {
            let actual = access_until(&args[0], args[1].as_i64().unwrap(), false);
            match actual {
                Ok(until) => assert_eq!(json!(until), expected, "{args:?}"),
                Err(_) => assert!(expected["$undefined"] == 1, "{args:?}"),
            }
        }
    }
    #[test]
    fn term_of_guest() {
        let at = |text: &str| {
            chrono::DateTime::parse_from_rfc3339(text)
                .unwrap()
                .timestamp()
        };
        let now = at("2026-12-03T12:00:00Z");
        for days in [7, 14, 30, 90] {
            assert_eq!(
                access_until(&json!({"days":days}), now, false),
                Ok(Some(now + days * 86400))
            );
        }
        for date in ["2026-12-15", "2026-12-04"] {
            assert_eq!(
                access_until(&json!({"until":date}), now, false),
                Ok(Some(at(&format!("{date}T20:59:59Z"))))
            );
        }
        assert_eq!(access_until(&json!({"forever":true}), now, false), Ok(None));
        for bad in [
            json!({"days":15}),
            json!({"days":"14"}),
            json!({"days":0}),
            json!({"until":"2026-12-03"}),
            json!({"until":"2026-12-02"}),
            json!({"until":"2026-02-30"}),
            json!({"until":"15.12.2026"}),
            json!({"until":20261215}),
            json!({"forever":false}),
            json!({"days":14,"forever":true}),
            json!({}),
            json!([]),
            json!(null),
            json!("14"),
        ] {
            assert!(access_until(&bad, now, false).is_err(), "{bad}");
        }
        // По Москве уже 4-е, хотя по UTC ещё 3-е: «до 4-го» — сегодня.
        let night = at("2026-12-03T22:00:00Z");
        assert!(access_until(&json!({"until":"2026-12-04"}), night, false).is_err());
    }
    #[test]
    fn catalog_and_templates() {
        let expected: Vec<(String, bool)> =
            serde_json::from_str(include_str!("../fixtures/rights.json")).unwrap();
        assert_eq!(
            RIGHTS
                .iter()
                .map(|r| (r.code.code().to_owned(), r.guest))
                .collect::<Vec<_>>(),
            expected
        );
        assert!(Right::parse("deals.edti").is_err());
        assert_eq!(TEMPLATES.len(), 4);
        assert_eq!(TEMPLATES[0].rights.len(), RIGHTS.len());
        assert!(TEMPLATES[2].rights.contains(&REPORTS_JOURNAL));
        assert!(TEMPLATES[3].rights.is_empty());
    }
    #[test]
    fn corrupted_roles() {
        assert_eq!(
            Role::from_row(1, "owner", "{", "own", "assigned")
                .rights()
                .len(),
            34
        );
        let guest = Role::from_row(
            1,
            "guest",
            r#"["see.files","section.base","deals.edit","see.files",2]"#,
            "own",
            "all",
        );
        assert_eq!(guest.rights(), [SEE_FILES]);
        assert!(!guest.all_pipelines);
        assert!(!guest.assignable());
        let staff = Role::from_row(2, "staff", "{", "invalid", "?");
        assert!(staff.rights().is_empty());
        assert_eq!(staff.deals, Scope::Own);
        assert!(!staff.all_pipelines);
        assert!(!guest.may_replace(&staff));
        assert!(
            Role::from_row(3, "staff", r#"["settings.maintenance"]"#, "group", "all")
                .scope_conflict()
        );
    }
    #[test]
    fn expiry() {
        let today = json!({"until":"2026-03-01"});
        let now = chrono::NaiveDate::from_ymd_opt(2026, 3, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp();
        assert_eq!(access_until(&today, now, true), Ok(Some(now + 75599)));
        assert!(access_until(&today, now, false).is_err());
        assert_eq!(
            access_until(&today, now - 10801, false),
            Ok(Some(now + 75599))
        );
        assert!(access_until(&json!({"until":"2026-02-30"}), 0, false).is_err());
        assert!(access_until(&json!({"days":7,"forever":true}), 0, false).is_err());
        assert_eq!(
            access_until(&json!({"days":14}), 0, false),
            Ok(Some(1209600))
        );
    }
}
mod people;
mod scope;
pub use scope::{Record, ReportBounds, Trash};
mod actions;
pub use actions::{Action, Decision, Media};
pub mod present;
pub mod route;

#[cfg(test)]
mod boundaries;
