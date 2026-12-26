//! Чтение учётных данных для маршрутов /api/. Объявление права, видимость
//! записей и проверки источника запроса остаются обязанностью маршрута и middleware.
mod attempts;
pub use attempts::Attempts;
mod headers;
pub(crate) mod manage;
mod refusal;
mod user;

pub use headers::Rate;
pub use refusal::{JsonResponse, Later, Refusal, etag};
pub use user::User;

use http::{HeaderMap, header};
use refusal::refuse;
use rusqlite::{Connection, OptionalExtension, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use user::Credential;

const DEAD: &str = "Ключ не действует";
const SHARED: &str = "Этот ключ — для /api/v1 и /api/v4";
const REQUIRED: &str = "Нужен действующий ключ API";

#[derive(Clone, Copy)]
pub enum Route<'a> {
    Open,
    SignedIn,
    ApiKey(&'a str),
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Via {
    Api,
    Mcp,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Principal {
    Anonymous,
    Integration {
        key_id: i64,
    },
    Employee {
        user: Box<User>,
        via: Option<Via>,
        key_id: Option<i64>,
    },
}

pub struct Authentication {
    // Два Authorization отклоняются до лимита, поэтому у такого запроса нет корзины.
    pub rate: Option<Rate>,
    pub outcome: std::result::Result<Principal, Refusal>,
}

struct Key {
    id: i64,
    user_id: Option<i64>,
    kind: String,
    scopes: String,
}

pub(crate) fn hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}

fn lookup(db: &Connection, token: &str) -> Result<Option<Key>> {
    let sql = "SELECT id,user_id,kind,scopes_json FROM api_keys
               WHERE token_hash=? AND revoked_at IS NULL";
    db.prepare_cached(sql)?
        .query_row([hash(token)], |r| {
            Ok(Key {
                id: r.get(0)?,
                user_id: r.get(1)?,
                kind: r.get(2)?,
                scopes: r.get(3)?,
            })
        })
        .optional()
}

// Два заголовка отвергаются до проверки сайта. Неверный формат
// Bearer не занимает читателя даже для выбора корзины.
pub fn many_authorization(h: &HeaderMap) -> bool {
    h.get_all(header::AUTHORIZATION).iter().nth(1).is_some()
}

pub fn bearer_digest(h: &HeaderMap) -> Option<String> {
    headers::bearer(h)
        .filter(|token| !token.is_empty())
        .map(hash)
}

pub fn one_authorization() -> JsonResponse {
    refuse(400, "Один заголовок Authorization")
}

pub fn dead_key() -> JsonResponse {
    refuse(401, DEAD)
}

pub fn keyless() -> JsonResponse {
    refuse(401, "Этот адрес открывается без ключа")
}

/// Для чтения из браузера вычисляем лимит без запроса к таблице сессий.
/// Для Bearer нужна корзина владельца из key_rate.
pub fn browser_rate(headers: &HeaderMap, path: &str, ip: &str) -> Option<Rate> {
    if many_authorization(headers) || headers::bearer(headers).is_some() {
        return None;
    }
    let mut rate = headers::rate(path, ip, &headers::cookies(headers), false, None);
    // В сокете не должно быть ни сессии, ни её token_hash. Включаем префикс
    // корзины в дайджест.
    if rate.client.starts_with("s:") {
        let client = format!("s:{}", hash(&rate.client));
        rate.bucket = rate.bucket.replace(&rate.client, &client);
        rate.client = client;
    }
    Some(rate)
}

/// Адреса, на которых действует и общий ключ интеграции.
/// Ключ сеанса браузера в таблице sessions. None — запрос с ключом, без cookie или с испорченной cookie.
pub fn session_digest(h: &HeaderMap) -> Option<String> {
    if headers::bearer(h).is_some() {
        return None;
    }
    let token = headers::session(&headers::cookies(h)).ok()??;
    Some(hash(&token))
}

pub fn end_session(db: &Connection, digest: &str) -> Result<()> {
    db.execute("DELETE FROM sessions WHERE token_hash=?", [digest])
        .map(drop)
}

/// Ответ на выход: браузер забывает обе cookie сеанса.
pub fn signed_out() -> JsonResponse {
    let mut reply = crate::ok(serde_json::json!({"ok":true}));
    for name in ["today_session", "opencrm_session"] {
        reply.cookies.push(format!(
            "{name}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0"
        ));
    }
    reply
}

pub fn versioned(path: &str) -> bool {
    matches!(path, "/api/v1" | "/api/v4")
        || path.starts_with("/api/v1/")
        || path.starts_with("/api/v4/")
}

/// Передавайте путь без query и адрес, который выбрал бы Express с учётом TRUST_PROXY.
/// Вызывайте внутри Readers::read вместе с чтением данных маршрута.
pub fn authenticate(
    db: &Connection,
    headers: &HeaderMap,
    path: &str,
    ip: &str,
    route: Route<'_>,
) -> Result<Authentication> {
    if many_authorization(headers) {
        return Ok(Authentication {
            rate: None,
            outcome: Err(one_authorization()),
        });
    }
    let bearer = headers::bearer(headers);
    let key = match bearer {
        Some(token) if !token.is_empty() => lookup(db, token)?,
        _ => None,
    };
    let cookie = headers::cookies(headers);
    let rate = Some(headers::rate(
        path,
        ip,
        &cookie,
        bearer.is_some(),
        key.as_ref(),
    ));
    let answer = |outcome| Ok(Authentication { rate, outcome });
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let versioned = versioned(path);
    let mcp = matches!(path, "/api/mcp" | "/api/mcp/");
    if bearer.is_none() {
        if versioned || mcp || matches!(route, Route::ApiKey(_)) {
            return answer(Err(refuse(401, REQUIRED)));
        }
        if matches!(route, Route::Open) {
            return answer(Ok(Principal::Anonymous));
        }
        let token = match headers::session(&cookie) {
            Ok(token) => token,
            // Некорректный escape в любой паре cookie даёт ошибку 500.
            Err(()) => return answer(Err(refuse(500, "Ошибка сервера"))),
        };
        let user = match token {
            Some(token) => user::read(db, Credential::Session(&hash(&token)), ms)?,
            None => None,
        };
        return answer(match user {
            Some(user) => Ok(Principal::Employee {
                user: Box::new(user),
                via: None,
                key_id: None,
            }),
            None => Err(refuse(401, "Нужен вход в систему")),
        });
    }

    let Some(key) = key else {
        return answer(Err(dead_key()));
    };
    let Some(id) = key.user_id else {
        return answer(if versioned {
            integration(key.id, &key.scopes, route)
        } else {
            Err(refuse(401, SHARED))
        });
    };

    answer(employee(db, id, key.id, &key.kind, ms, route, mcp)?)
}
/// Ворота /api/v1 и /api/v4: любой неотозванный ключ, даже без права api.personal у владельца.
/// Нужны только неизвестным адресам, автора у такого запроса нет.
pub(crate) fn any_key(
    db: &Connection,
    headers: &HeaderMap,
    path: &str,
    ip: &str,
) -> Result<Authentication> {
    let mut check = authenticate(db, headers, path, ip, Route::ApiKey(""))?;
    let known = match headers::bearer(headers).filter(|t| !t.is_empty()) {
        Some(token) if check.rate.is_some() => lookup(db, token)?.is_some(),
        _ => false,
    };
    if known {
        check.outcome = Ok(Principal::Anonymous);
    }
    Ok(check)
}

// Общий ключ интеграции: сотрудника нет, решает область маршрута.
fn integration(
    key_id: i64,
    scopes: &str,
    route: Route<'_>,
) -> std::result::Result<Principal, Refusal> {
    let Route::ApiKey(scope) = route else {
        return Err(refuse(401, SHARED));
    };
    let scopes = serde_json::from_str::<Vec<serde_json::Value>>(scopes).unwrap_or_default();
    if scopes.iter().any(|v| v == scope) {
        Ok(Principal::Integration { key_id })
    } else {
        Err(refuse(403, "У ключа нет нужного права"))
    }
}

/// Внутренний запрос { user: { id } }: роль сотрудника берётся из базы, как у входа из браузера. Отключённый
/// сотрудник или вышедший срок доступа — без доступа.
pub(crate) fn internal(db: &Connection, id: i64, ms: i64) -> Result<Principal> {
    Ok(match user::read(db, Credential::Employee(id), ms)? {
        Some(user) => Principal::Employee {
            user: Box::new(user),
            via: None,
            key_id: None,
        },
        None => Principal::Anonymous,
    })
}

fn employee(
    db: &Connection,
    id: i64,
    key_id: i64,
    kind: &str,
    ms: i64,
    route: Route<'_>,
    mcp: bool,
) -> Result<std::result::Result<Principal, Refusal>> {
    let Some(user) = user::read(db, Credential::Employee(id), ms)? else {
        return Ok(Err(refuse(401, DEAD)));
    };
    let has = |code: &str| user.rights.iter().any(|right| right == code);
    let via = match kind {
        "personal" if has("api.personal") => Via::Api,
        "mcp" if has("api.mcp") => Via::Mcp,
        _ => return Ok(Err(refuse(401, DEAD))),
    };
    if matches!(route, Route::Open) {
        return Ok(Err(keyless()));
    }
    // На /api/mcp проверка права api.mcp предшествует проверке вида ключа.
    if mcp && !has("api.mcp") {
        return Ok(Err(refuse(403, "Нет прав на это действие")));
    }
    if mcp && !matches!(via, Via::Mcp) {
        return Ok(Err(refuse(
            403,
            "Для MCP нужен ключ MCP: Настройки → Ключи",
        )));
    }
    Ok(Ok(Principal::Employee {
        user: Box::new(user),
        via: Some(via),
        key_id: Some(key_id),
    }))
}

#[cfg(test)]
mod tests;

// Предварительное чтение выбирает корзину и исполнителя. Права не переносятся через ожидание тела, места в очереди
// или блокировки SQLite. Ok — номер живого ключа, Err — отказ ворот ключа.
// На адресах v1 и v4 подходит и общий ключ. Если ему не хватает права маршрута, номера в ответе нет:
// Node такой запрос в last_used_at не отмечает.
pub fn key_rate(
    db: &Connection,
    h: &HeaderMap,
    path: &str,
    ip: &str,
    route: Route<'_>,
) -> Result<(Rate, std::result::Result<Option<i64>, Refusal>)> {
    let a = authenticate(db, h, path, ip, route)?;
    let rate = a.rate.ok_or(rusqlite::Error::InvalidQuery)?;
    Ok((
        rate,
        match a.outcome {
            Ok(
                Principal::Employee {
                    key_id: Some(id), ..
                }
                | Principal::Integration { key_id: id },
            ) => Ok(Some(id)),
            Err(_) if matches!(route, Route::ApiKey(_)) => Ok(None),
            Err(refusal) => Err(refusal),
            Ok(_) => Err(dead_key()),
        },
    ))
}

pub fn touch(db: &Connection, id: i64) -> Result<()> {
    let sql = "UPDATE api_keys SET last_used_at=CURRENT_TIMESTAMP WHERE id=?
             AND revoked_at IS NULL
             AND (last_used_at IS NULL OR last_used_at<datetime('now','-1 minute'))";
    db.execute(sql, [id])?;
    Ok(())
}

// У задания нет заголовков входа. Одного rowid недостаточно: после удаления
// SQLite может выдать тот же номер другой сессии. Проверяем и отпечаток строки.
#[derive(Serialize, serde::Deserialize)]
pub enum JobAccess {
    Missing,
    Malformed,
    Session(i64, String),
    Key(i64, String),
}
impl JobAccess {
    pub fn lookup(db: &Connection, h: &HeaderMap) -> Result<Self> {
        if let Some(token) = headers::bearer(h) {
            let digest = hash(token);
            return Ok(lookup(db, token)?.map_or(Self::Key(0, String::new()), |k| {
                Self::Key(k.id, hash(&digest))
            }));
        }
        let token = match headers::session(&headers::cookies(h)) {
            Ok(Some(s)) => s,
            Ok(None) => return Ok(Self::Missing),
            Err(()) => return Ok(Self::Malformed),
        };
        let digest = hash(&token);
        let id = db
            .query_row(
                "SELECT rowid FROM sessions WHERE token_hash=?",
                [&digest],
                |r| r.get(0),
            )
            .optional()?;
        Ok(id.map_or(Self::Missing, |id| Self::Session(id, hash(&digest))))
    }
    pub(crate) fn check(
        &self,
        db: &Connection,
        route: Route<'_>,
    ) -> Result<std::result::Result<Principal, Refusal>> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        match self {
            Self::Malformed => return Ok(Err(refuse(500, "Ошибка сервера"))),
            Self::Missing => (),
            Self::Session(rowid, proof) => {
                let digest: Option<String> = db
                    .query_row(
                        "SELECT token_hash FROM sessions WHERE rowid=?",
                        [rowid],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(digest) = digest
                    && hash(&digest) == *proof
                    && let Some(u) = user::read(db, Credential::Session(&digest), now)?
                {
                    return Ok(Ok(Principal::Employee {
                        user: Box::new(u),
                        via: None,
                        key_id: None,
                    }));
                }
            }
            Self::Key(id, proof) => {
                let sql = "SELECT token_hash,user_id,kind,scopes_json FROM api_keys WHERE id=?
                         AND revoked_at IS NULL";
                let row = db
                    .query_row(sql, [id], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, Option<i64>>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    })
                    .optional()?;
                if let Some((digest, user, kind, scopes)) = row
                    && hash(&digest) == *proof
                {
                    return match user {
                        Some(user) => employee(db, user, *id, &kind, now, Route::SignedIn, false),
                        None => Ok(integration(*id, &scopes, route)),
                    };
                }
                return Ok(Err(refuse(401, DEAD)));
            }
        }
        Ok(Err(refuse(401, "Нужен вход в систему")))
    }
}
