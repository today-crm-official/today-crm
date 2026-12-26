use super::Key;
use crate::space;
use http::{HeaderMap, header};
use percent_encoding::percent_decode_str;
use serde::Serialize;

// Node читает байты значений заголовков как latin1, повторные Cookie соединяет через «; ».
pub(super) fn cookies(headers: &HeaderMap) -> String {
    headers
        .get_all(header::COOKIE)
        .iter()
        .map(|value| {
            value
                .as_bytes()
                .iter()
                .copied()
                .map(char::from)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("; ")
}

// Отсутствие Bearer допускает cookie. Пустое значение означает неверную форму Bearer.
pub(super) fn bearer(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(header::AUTHORIZATION)?.as_bytes();
    if !raw.get(..6)?.eq_ignore_ascii_case(b"bearer")
        || raw.get(6).is_some_and(|&b| !space(char::from(b)))
    {
        return None;
    }
    let Some(token) = raw.strip_prefix(b"Bearer ") else {
        return Some("");
    };
    if token.len() != 48
        || !(token.starts_with(b"tcrm_") || token.starts_with(b"ocrm_"))
        || !token[5..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Some("");
    }
    std::str::from_utf8(token).ok()
}

fn decode(s: &str) -> Result<String, ()> {
    // decodeURIComponent отвергает и обрыв %XX, и неверную последовательность UTF-8.
    for (i, _) in s.match_indices('%') {
        if !s
            .as_bytes()
            .get(i + 1..i + 3)
            .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
        {
            return Err(());
        }
    }
    percent_decode_str(s)
        .decode_utf8()
        .map(|s| s.into_owned())
        .map_err(|_| ())
}

pub(super) fn session(cookie: &str) -> Result<Option<String>, ()> {
    let (mut current, mut old) = (None, None);
    for part in cookie.split(';') {
        let pair = part
            .trim_matches(space)
            .split('=')
            .map(decode)
            .collect::<Result<Vec<_>, _>>()?;
        if let [name, value, ..] = pair.as_slice()
            && !value.is_empty()
        {
            match name.as_str() {
                "today_session" => current = Some(value.clone()),
                "opencrm_session" => old = Some(value.clone()),
                _ => {}
            }
        }
    }
    Ok(current.or(old))
}

// Поле client может содержать значение сессии. В журнал его не пишем.
#[derive(Serialize)]
pub struct Rate {
    pub client: String,
    pub bucket: String,
}

pub(super) fn rate(path: &str, ip: &str, cookie: &str, bearer: bool, key: Option<&Key>) -> Rate {
    // Лимит срабатывает раньше проверки роли и срока. Для cookie он берёт первое
    // непустое значение без декодирования, даже если сессии уже нет в базе.
    let client = if let Some(key) = key {
        if let Some(id) = key.user_id {
            format!("u:{id}")
        } else if matches!(
            path.strip_prefix("/api/v1/")
                .and_then(|p| p.split('/').next()),
            Some("messages" | "calls" | "channel-status")
        ) {
            format!("comms:{}", key.id)
        } else {
            format!("k:{}", key.id)
        }
    } else if !bearer
        && let Some(s) = cookie.split(';').enumerate().find_map(|(i, s)| {
            let part = if i == 0 {
                s
            } else {
                s.trim_start_matches(space)
            };
            part.strip_prefix("today_session=")
                .or_else(|| part.strip_prefix("opencrm_session="))
                .filter(|s| !s.is_empty())
        })
    {
        // В latin1 каждый символ занимает одну единицу UTF-16.
        format!("s:{}", s.chars().take(64).collect::<String>())
    } else {
        format!("ip:{ip}")
    };
    let bucket = if matches!(path, "/api/mcp" | "/api/mcp/") && !client.starts_with("ip:") {
        format!("mcp:{client}")
    } else {
        client.clone()
    };
    Rate { client, bucket }
}

#[test]
fn rate_buckets_follow_owner_session_and_address() {
    let key = |id, user_id| Key {
        id,
        user_id,
        kind: "mcp".into(),
        scopes: "[]".into(),
    };
    let of = |path: &str, cookie: &str, bearer, key: Option<&Key>| {
        let rate = rate(path, "10.0.0.1", cookie, bearer, key);
        (rate.client, rate.bucket)
    };
    let same = |s: &str| (s.to_owned(), s.to_owned());
    // Два ключа одного сотрудника делят место, другой сотрудник и общий ключ — нет.
    assert_eq!(
        of("/api/reports", "", true, Some(&key(1, Some(7)))),
        same("u:7")
    );
    assert_eq!(
        of("/api/v4/events", "", true, Some(&key(2, Some(7)))),
        same("u:7")
    );
    assert_eq!(
        of("/api/v4/events", "", true, Some(&key(3, Some(8)))),
        same("u:8")
    );
    assert_eq!(
        of("/api/v4/events", "", true, Some(&key(4, None))),
        same("k:4")
    );
    // Мостик шлёт сообщения отдельным счётом, MCP — своим ведром.
    assert_eq!(
        of("/api/v1/messages", "", true, Some(&key(4, None))),
        same("comms:4")
    );
    assert_eq!(
        of("/api/mcp", "", true, Some(&key(1, Some(7)))),
        ("u:7".into(), "mcp:u:7".into())
    );
    // Браузер — по сессии. Выдуманный ключ — по адресу, а не по ведру на ключ, и куку рядом не читает.
    assert_eq!(
        of("/api/me", "a=1; today_session=x", false, None),
        same("s:x")
    );
    assert_eq!(
        of("/api/me", "today_session=x", true, None),
        same("ip:10.0.0.1")
    );
    assert_eq!(of("/api/me", "", false, None), same("ip:10.0.0.1"));
}
