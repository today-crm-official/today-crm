use super::*;
use crate::{auth, space};
use http::Method;

#[derive(Debug)]
enum Gate {
    Need(Vec<Right>),
    Any(Vec<Right>),
    SignedIn,
    Personal,
    Open(String),
    ApiKey(String, Vec<Right>),
}
/// Без объявления конструктор маршрута не принимает обработчик.
#[derive(Debug)]
pub struct Declaration(Gate);

pub struct Declared<H> {
    declaration: Declaration,
    handler: H,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Denial {
    Forbidden,
    BrowserOnly,
    NotVisible,
}
impl Declaration {
    pub fn need(codes: &[Right]) -> Self {
        assert!(!codes.is_empty());
        Self(Gate::Need(codes.to_vec()))
    }
    pub fn need_any(codes: &[Right]) -> Self {
        assert!(!codes.is_empty());
        Self(Gate::Any(codes.to_vec()))
    }
    pub fn signed_in() -> Self {
        Self(Gate::SignedIn)
    }
    pub fn personal() -> Self {
        Self(Gate::Personal)
    }
    pub fn open(reason: &str) -> Self {
        assert!(!reason.trim_matches(space).is_empty());
        Self(Gate::Open(reason.into()))
    }
    /// Пустой список — явное keyRule без дополнительных прав.
    pub fn api_key(scope: &str, key_rule: &[Right]) -> Self {
        assert!(!scope.is_empty());
        Self(Gate::ApiKey(scope.into(), key_rule.to_vec()))
    }
    pub fn reason(&self) -> Option<&str> {
        if let Gate::Open(reason) = &self.0 {
            Some(reason)
        } else {
            None
        }
    }
    pub fn with_handler<H>(self, handler: H) -> Declared<H> {
        Declared {
            declaration: self,
            handler,
        }
    }
}
impl<H> Declared<H> {
    // До входа диспетчеру нужен только выбор исполнителя. Право на чтение
    // по-прежнему проверяет authorize в снимке того процесса, который читает.
    pub(crate) fn handler(&self) -> &H {
        &self.handler
    }

    #[cfg(test)]
    pub(crate) fn key_rights(&self) -> Option<&[Right]> {
        match &self.declaration.0 {
            Gate::ApiKey(_, rights) => Some(rights),
            _ => None,
        }
    }
    pub fn auth_route(&self) -> auth::Route<'_> {
        match &self.declaration.0 {
            Gate::Open(_) => auth::Route::Open,
            Gate::ApiKey(scope, _) => auth::Route::ApiKey(scope),
            Gate::Need(_) | Gate::Any(_) | Gate::SignedIn | Gate::Personal => auth::Route::SignedIn,
        }
    }
    /// Только после успешного authenticate с auth_route этого объявления.
    /// Для слоя /api/deals/:id передать номер сделки до проверки права.
    pub fn authorize(
        &self,
        method: &Method,
        p: Option<&Policy<'_>>,
        deal: Option<i64>,
    ) -> Result<std::result::Result<&H, Denial>> {
        let gate = &self.declaration.0;
        let denied = Err(Denial::Forbidden);
        let Some(p) = p else {
            return Ok(if matches!(gate, Gate::Open(_)) && deal.is_none() {
                Ok(&self.handler)
            } else {
                denied
            });
        };
        if let Some(id) = deal
            && !p.visible(Record::Deal, id, Trash::Live)?
        {
            return Ok(Err(Denial::NotVisible));
        }
        let write = !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
        let allowed = match gate {
            Gate::Open(_) => false,
            Gate::ApiKey(_, rights) => {
                p.source == Source::Integration
                    || (p.personal_key() && rights.iter().all(|&r| p.can(r)))
            }
            _ if p.source == Source::Integration => false,
            Gate::SignedIn => !write || !p.role.guest(),
            Gate::Personal => true,
            Gate::Need(codes) | Gate::Any(codes) => {
                let granted = if matches!(gate, Gate::Need(_)) {
                    codes.iter().all(|&r| p.can(r))
                } else {
                    codes.iter().any(|&r| p.can(r))
                };
                if granted && write && p.personal_key() && browser_only(codes) {
                    return Ok(Err(Denial::BrowserOnly));
                }
                granted
            }
        };
        Ok(if allowed { Ok(&self.handler) } else { denied })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, fs, path::Path};
    #[test]
    fn snapshot() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/access-declarations.json");
        // Сборка Docker копирует только crates. В репозитории сверяем также исходный снимок.
        let frozen = include_str!("../../fixtures/declarations.json");
        let raw = if path.try_exists().unwrap() {
            fs::read_to_string(path).unwrap()
        } else {
            frozen.to_owned()
        };
        let lines: Vec<String> = serde_json::from_str(&raw).unwrap();
        assert_eq!(lines, serde_json::from_str::<Vec<String>>(frozen).unwrap());
        let keys: BTreeMap<String, Vec<Right>> =
            serde_json::from_str(include_str!("../../fixtures/key-rules.json")).unwrap();
        for line in lines {
            let (path, rhs) = line.split_once(" → ").unwrap();
            let (mode, tail) = rhs.split_once(' ').unwrap_or((rhs, ""));
            let codes = || {
                tail.split_whitespace()
                    .map(|s| Right::parse(s).unwrap())
                    .collect::<Vec<_>>()
            };
            let d = match (mode, tail) {
                ("signed", "") => Declaration::signed_in(),
                ("signed", "личное") => Declaration::personal(),
                ("open", reason) => Declaration::open(reason),
                ("need", _) => Declaration::need(&codes()),
                ("any", _) => Declaration::need_any(&codes()),
                ("key", scope) => Declaration::api_key(scope, &keys[path]),
                _ => panic!("{line}"),
            };
            let route = d.with_handler(());
            assert_eq!(
                matches!(route.auth_route(), auth::Route::ApiKey(_)),
                mode == "key"
            );
        }
    }
    #[test]
    fn closed() {
        let db = Connection::open_in_memory().unwrap();
        let mut p = Policy {
            db: &db,
            role: Role::from_row(3, "guest", "[]", "all", "all"),
            me: 4,
            scope: Scope::All,
            group: None,
            source: Source::Browser,
            team: vec![],
            pipes: Some(vec![]),
            hidden: vec![],
        };
        let check = |p: &Policy<'_>, d: Declaration, method: Method| {
            d.with_handler(())
                .authorize(&method, Some(p), None)
                .unwrap()
                .copied()
        };
        assert_eq!(
            check(&p, Declaration::signed_in(), Method::POST),
            Err(Denial::Forbidden)
        );
        assert_eq!(check(&p, Declaration::personal(), Method::PATCH), Ok(()));
        assert_eq!(
            check(&p, Declaration::api_key("crm:read", &[]), Method::GET),
            Err(Denial::Forbidden)
        );
        p.source = Source::Mcp;
        p.role = Role::from_row(4, "owner", "", "", "");
        for &r in &[
            SETTINGS_USERS,
            SETTINGS_INTEGRATIONS,
            SETTINGS_MAINTENANCE,
            SETTINGS_ROLES,
        ] {
            assert_eq!(check(&p, Declaration::need(&[r]), Method::GET), Ok(()));
            assert_eq!(
                check(&p, Declaration::need_any(&[r, DEALS_EDIT]), Method::POST),
                Err(Denial::BrowserOnly)
            );
        }
        assert_eq!(
            check(&p, Declaration::need(&[SETTINGS_PIPELINES]), Method::POST),
            Ok(())
        );
    }
}
