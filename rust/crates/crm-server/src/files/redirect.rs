use super::{conditions::joined, text};
use axum::{
    http::{HeaderMap, Uri, header::*},
    response::Response,
};
use std::cmp::Reverse;

fn html(title: &str, message: &str) -> String {
    let escaped = message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;");
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>{title}</title>\n</head>\n<body>\n<pre>{escaped}</pre>\n</body>\n</html>\n"
    )
}

// encodeurl сохраняет уже записанные %XX, в том числе регистр цифр.
fn encode(raw: &str) -> String {
    let mut result = String::new();
    for (i, b) in raw.bytes().enumerate() {
        let escape = b == b'%'
            && !raw
                .as_bytes()
                .get(i + 1..i + 3)
                .is_some_and(|s| s.iter().all(u8::is_ascii_hexdigit));
        if escape
            || !matches!(b, b'!' | b'#'..=b';' | b'=' | b'?'..=b'_' | b'a'..=b'z' | b'|' | b'~')
        {
            result.push_str(&format!("%{b:02X}"));
        } else {
            result.push(b as char);
        }
    }
    result
}

pub(super) fn directory(uri: &Uri) -> Response {
    // serve-static берёт исходное написание пути и убирает лишние
    // начальные слеши, иначе Location может увести на другой хост.
    let mut location = format!("/{}/", uri.path().trim_start_matches('/'));
    if let Some(q) = uri.query() {
        location.push('?');
        location.push_str(q);
    }
    let location = encode(&location);
    let doc = html("Redirecting", &format!("Redirecting to {location}"));
    let mut res = text(301, "text/html; charset=UTF-8", doc);
    res.headers_mut()
        .insert(LOCATION, location.parse().unwrap());
    res.headers_mut().insert(
        CONTENT_SECURITY_POLICY,
        "default-src 'none'".parse().unwrap(),
    );
    res
}

pub(crate) fn not_found(method: &str, path: &str) -> Response {
    let doc = html("Error", &format!("Cannot {method} {}", encode(path)));
    let mut res = text(404, "text/html; charset=utf-8", doc);
    res.headers_mut().insert(
        CONTENT_SECURITY_POLICY,
        "default-src 'none'".parse().unwrap(),
    );
    res
}

// res.redirect выбирает между text/plain и text/html. Для каждого типа
// точное совпадение важнее маски, между типами решает вес, затем порядок.
fn preference(accept: &str, subtype: &str) -> Option<(u8, u64, usize)> {
    accept
        .split(',')
        .enumerate()
        .filter_map(|(i, item)| {
            let mut fields = item.split(';');
            let (ty, sub) = fields.next()?.trim().split_once('/')?;
            if !(ty == "*" || ty.eq_ignore_ascii_case("text"))
                || !(sub == "*" || sub.eq_ignore_ascii_case(subtype))
            {
                return None;
            }
            let mut specificity = 4 * u8::from(ty != "*") + 2 * u8::from(sub != "*");
            let mut q = 1.0_f64;
            for param in fields {
                let (key, value) = param.trim().split_once('=')?;
                let value = value.trim_matches('"');
                if key.eq_ignore_ascii_case("q") {
                    q = value.parse().ok()?;
                } else if value == "*" {
                    specificity |= 1;
                } else {
                    return None;
                }
            }
            Some((specificity, q.max(0.).to_bits(), i))
        })
        .max()
}

pub(super) fn telegram(headers: &HeaderMap) -> Response {
    let accept = joined(headers, ACCEPT);
    let accept = if accept.is_empty() { "*/*" } else { &accept };
    let choice = ["html", "plain"]
        .into_iter()
        .filter_map(|sub| {
            let (specificity, q, i) = preference(accept, sub)?;
            (q > 0).then_some(((q, specificity, Reverse(i)), sub))
        })
        .max_by_key(|(score, _)| *score);
    let mut res = match choice {
        Some((_, "html")) => text(
            302,
            "text/html; charset=utf-8",
            "<!DOCTYPE html><head><title>Found</title></head><body><p>Found. Redirecting to /telegram/</p></body>",
        ),
        Some(_) => text(
            302,
            "text/plain; charset=utf-8",
            "Found. Redirecting to /telegram/",
        ),
        None => Response::builder()
            .status(302)
            .header(CONTENT_LENGTH, 0)
            .body(axum::body::Body::empty())
            .unwrap(),
    };
    res.headers_mut()
        .insert(LOCATION, "/telegram/".parse().unwrap());
    res.headers_mut().insert(VARY, "Accept".parse().unwrap());
    res
}
