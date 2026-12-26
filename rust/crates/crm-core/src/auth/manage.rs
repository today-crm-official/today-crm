//! Изменения доступа выполняются целиком на соединении писателя.
use super::{Attempts, JsonResponse, Principal, hash, user};
use crate::{
    access::{Policy, Role, access_until, catalog::*, route::Declaration},
    error, object, ok,
    records::values::int,
    response::forbidden,
    space,
};
use http::HeaderMap;
use rusqlite::{Connection, OptionalExtension, Result, params};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

mod invites;
mod keys;
mod log;
pub(crate) mod password;
mod roles;
mod users;

pub(crate) enum Action {
    Setup,
    Login,
    Logout,
    Password,
    Key(Option<i64>),
    User(Option<i64>, users::Edit),
    Role(roles::Edit),
    Invite(Option<i64>),
    Accept(String),
}
pub(crate) struct Request<'a> {
    pub db: &'a Connection,
    pub headers: &'a HeaderMap,
    pub ip: &'a str,
    pub body: &'a Value,
    // None только на предварительном проходе: читатель не пишет журнал
    // и не меняет попытки. Для GET приглашения проход сразу окончательный.
    pub password: Option<&'a password::Prepared>,
    pub attempts: &'a Attempts,
}

fn ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
fn len(s: &str) -> usize {
    s.encode_utf16().count()
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("").trim_matches(space)
}
fn valid(s: &str, max: usize) -> bool {
    !s.is_empty() && len(s) <= max
}
pub(crate) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| rusqlite::Error::InvalidQuery)?;
    Ok(bytes)
}
pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut output = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(output, "{b:02x}").unwrap();
    }
    output
}
// Общий ключ API.
pub(crate) fn key_token() -> Result<String> {
    Ok(format!("tcrm_{}", keys::token()?))
}
const BAD_DATA: &str = "Укажите имя, email и пароль от 10 символов";
pub(crate) const BROWSER: &str = "Это действие — только из браузера";
impl Action {
    pub fn parse(method: &str, path: &str, query: &str) -> Option<(Declaration, Self)> {
        use Action::*;
        let open = || Declaration::open("вход");
        let parts = path.split('/').collect::<Vec<_>>();
        let users = Declaration::need(&[SETTINGS_USERS]);
        let roles = Declaration::need(&[SETTINGS_ROLES]);
        let id = crate::routes::id;
        match (method, parts.as_slice()) {
            ("POST", ["users"]) => return Some((users, User(None, users::Edit::Save))),
            ("PATCH", ["users", n]) => return Some((users, User(Some(id(n)?), users::Edit::Save))),
            ("POST", ["users", n, op]) => {
                return Some((users, User(Some(id(n)?), users::Edit::parse(op)?)));
            }
            ("POST", ["roles"]) => return Some((roles, Role(roles::Edit::Create))),
            ("PATCH", ["roles", n]) => return Some((roles, Role(roles::Edit::Update(id(n)?)))),
            ("DELETE", ["roles", n]) => {
                let q = crate::query::Query::parse(query);
                let target = q
                    .contains("move_to")
                    .then(|| crate::query::positive(q.single("move_to")).unwrap_or_default());
                return Some((roles, Role(roles::Edit::Remove(id(n)?, target))));
            }
            ("POST", ["invites"]) => return Some((users, Invite(None))),
            ("DELETE", ["invites", n]) => return Some((users, Invite(Some(id(n)?)))),
            ("POST", ["invite", token]) if !token.is_empty() => {
                return Some((
                    Declaration::open("приглашение гостя"),
                    Accept((*token).into()),
                ));
            }
            _ => (),
        }
        Some(match (method, path) {
            ("POST", "setup") => (open(), Setup),
            ("POST", "login") => (open(), Login),
            ("POST", "logout") => (Declaration::personal(), Logout),
            ("POST", "me/password") => (Declaration::personal(), Password),
            ("POST", "me/keys") => (
                Declaration::need_any(&[
                    crate::access::catalog::API_MCP,
                    crate::access::catalog::API_PERSONAL,
                ]),
                Key(None),
            ),
            ("DELETE", _) if path.starts_with("me/keys/") && !path[8..].contains('/') => (
                Declaration::signed_in(),
                Key(Some(crate::routes::id(&path[8..])?)),
            ),
            _ => return None,
        })
    }

    pub fn run(
        &self,
        r: Request<'_>,
        principal: &Principal,
        policy: Option<&Policy<'_>>,
    ) -> password::Step {
        match self {
            Self::Setup => return r.setup(),
            Self::Login => return r.login(),
            Self::Accept(token) => return r.visit(token, true),
            _ => {}
        }
        let Principal::Employee { user, .. } = principal else {
            return Err(rusqlite::Error::InvalidQuery.into());
        };
        let p = policy.ok_or(rusqlite::Error::InvalidQuery)?;
        match self {
            Self::User(id, edit) => r.user(p, *id, *edit),
            Self::Role(edit) => Ok(r.role(p, *edit)?),
            Self::Invite(id) => Ok(r.invite(p, *id)?),
            Self::Key(id) => Ok(r.key(p, &user.name, *id)?),
            Self::Logout => {
                super::end_session(r.db, &r.session_hash())?;
                Ok(super::signed_out())
            }
            Self::Password if p.personal_key() => Ok(error(403, BROWSER)),
            Self::Password => r.change_password(user),
            _ => unreachable!(),
        }
    }
}
impl Request<'_> {
    fn session_hash(&self) -> String {
        super::session_digest(self.headers).unwrap_or_default()
    }
    fn blocked(&self, key: &str, login: bool) -> Option<JsonResponse> {
        // Двадцатая ошибка уже учтена. Сама она ещё даёт обычный
        // отказ. При смене хеша новый снимок снова проверит предел.
        if self.password.is_some_and(password::Prepared::failed) {
            return None;
        }
        let now = ms();
        let until = self.attempts.blocked(key, now);
        if until == 0 {
            return None;
        }
        let mut r = error(
            429,
            if login {
                "Слишком много попыток входа. Повторите позже"
            } else {
                "Слишком много попыток. Повторите позже"
            },
        );
        r.headers
            .insert("retry-after", ((until - now + 999) / 1000).to_string());
        Some(r)
    }
    fn sign_in(&self, id: i64, status: u16) -> Result<JsonResponse> {
        let now = ms();
        let mut u = user::read(self.db, user::Credential::Employee(id), now)?
            .ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        if u.ping_days == 0 {
            u.ping_days = 3;
        }
        let token = hex(&random::<32>()?);
        self.db.execute(
            "INSERT INTO sessions(token_hash,user_id,expires_at) VALUES(?,?,?)",
            params![hash(&token), id, now + 2_592_000_000],
        )?;
        let mut r = crate::me::session(self.db, Box::new(u))?;
        r.status = status;
        let secure = if std::env::var("NODE_ENV").as_deref() == Ok("production")
            && std::env::var("COOKIE_SECURE").as_deref() == Ok("1")
        {
            "; Secure"
        } else {
            ""
        };
        r.cookies.push(format!(
            "today_session={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age=2592000{secure}"
        ));
        Ok(r)
    }
    fn setup(&self) -> password::Step {
        if self.db.prepare("SELECT 1 FROM users LIMIT 1")?.exists([])? {
            if self.password.is_some() {
                log::failure(self.ip, "setup");
            }
            return Ok(error(409, "Аккаунт уже создан"));
        }
        if self.body.is_null() {
            return Ok(error(500, "Ошибка сервера"));
        }
        let (name, email, password) = (
            text(&self.body["name"]),
            text(&self.body["email"]),
            self.body["password"].as_str().unwrap_or(""),
        );
        if !valid(name, 120) || !valid(email, 254) || !email.contains('@') || len(password) < 10 {
            if self.password.is_some() {
                log::failure(self.ip, "setup");
            }
            return Ok(error(400, BAD_DATA));
        }
        let owner: i64 = self
            .db
            .query_row("SELECT id FROM roles WHERE kind='owner'", [], |r| r.get(0))?;
        self.db.execute(
            "INSERT INTO users(name,email,password_hash,role_id) VALUES(?,?,?,?)",
            params![name, email.to_lowercase(), self.encoded()?, owner],
        )?;
        Ok(self.sign_in(self.db.last_insert_rowid(), 200)?)
    }
    fn login_mail(&self) -> String {
        String::from_utf16_lossy(
            &text(&self.body["email"])
                .encode_utf16()
                .take(254)
                .collect::<Vec<_>>(),
        )
        .to_lowercase()
    }
    fn login(&self) -> password::Step {
        let mail = self.login_mail();
        let key = hash(&mail);
        if let Some(r) = self.blocked(&key, true) {
            return Ok(r);
        }
        let sql = "SELECT u.id,u.password_hash,u.disabled_at IS NULL
                 AND (u.access_until IS NULL OR u.access_until>?) AND r.kind IS NOT NULL
                 FROM users u LEFT JOIN roles r ON r.id=u.role_id WHERE u.email=?";
        let row = self
            .db
            .query_row(sql, params![ms() / 1000, mail], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            })
            .optional()?;
        // Как в Node, отсутствие почты и неверный тип пароля обходят scrypt,
        // отключение и срок проверяются только после сравнения пароля.
        if let Some((id, stored, active)) = row
            && self.verified(stored, false, &key)?
            && active
        {
            self.attempts.clear(&key);
            return Ok(self.sign_in(id, 200)?);
        }
        // Для неизвестной почты и верного пароля отключённого
        // сотрудника ошибки сравнения не было.
        if self.password.is_some_and(|p| !p.failed()) {
            self.attempts.fail(&key, ms());
            log::failure(self.ip, "login");
        }
        Ok(error(401, "Неверный email или пароль"))
    }
    fn change_password(&self, u: &super::User) -> password::Step {
        let key = hash(&u.email);
        if let Some(r) = self.blocked(&key, false) {
            return Ok(r);
        }
        let stored: String =
            self.db
                .query_row("SELECT password_hash FROM users WHERE id=?", [u.id], |r| {
                    r.get(0)
                })?;
        if !self.verified(stored, true, &key)? {
            return Ok(error(400, "Старый пароль не подходит"));
        }
        let Some(next) = self.body["next"]
            .as_str()
            .filter(|v| (10..=1024).contains(&len(v)))
        else {
            return Ok(error(400, "Новый пароль — от 10 знаков"));
        };
        if self.body["current"] == next {
            return Ok(error(400, "Новый пароль совпадает со старым"));
        }
        let digest = self.encoded()?;
        self.attempts.clear(&key);
        self.replace_password(u.id, true, digest)?;
        Ok(ok(json!({"ok":true})))
    }
    fn replace_password(&self, id: i64, keep: bool, digest: &str) -> Result<()> {
        self.db.execute(
            "UPDATE users SET password_hash=? WHERE id=?",
            params![digest, id],
        )?;
        self.db.execute(
            "DELETE FROM sessions WHERE user_id=? AND (NOT ? OR token_hash<>?)",
            params![id, keep, self.session_hash()],
        )?;
        Ok(())
    }
}
const GUEST_CHANGE: &str = "Гостя нельзя перевести в сотрудники и обратно";
pub(crate) const CONFLICT: &str = "Это право требует видимости всех сделок и воронок";
const PIPES: &str = "Проверьте воронки";
const GUEST_PIPES: &str = "Выберите воронки гостя";
const DUPLICATE: &str = "Email уже используется";
fn ids(input: &Value) -> Option<Vec<i64>> {
    let mut ids = input
        .as_array()?
        .iter()
        .map(|v| {
            v.as_f64()
                .filter(|n| n.fract() == 0. && *n > 0. && *n < 9_007_199_254_740_992.)
                .map(|n| n as i64)
        })
        .collect::<Option<Vec<_>>>()?;
    ids.sort_unstable();
    ids.dedup();
    Some(ids)
}
impl Request<'_> {
    fn event(&self, kind: &str, id: i64, name: &str, actor: i64, message: &str) -> Result<()> {
        let sql = "INSERT INTO access_activity(target_type,target_id,target_name,user_id,event)
                 VALUES(?,?,?,?,?)";
        self.db
            .execute(sql, params![kind, id, name, actor, message])?;
        Ok(())
    }
    fn journal(&self, id: i64, name: &str, actor: i64, message: &str) -> Result<()> {
        self.event("user", id, name, actor, &format!("{name}: {message}"))
    }
    fn email_taken(&self, mail: &str, id: Option<i64>) -> Result<bool> {
        self.db
            .prepare("SELECT 1 FROM users WHERE email=? AND id IS NOT ?")?
            .exists((mail, id))
    }
}
