pub(crate) mod conditions;
pub(crate) mod disk;
pub(crate) mod redirect;

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, Uri, header::*},
    response::Response,
};

use conditions::Selection;
use disk::Found;
use httpdate::fmt_http_date;

use std::{
    collections::HashSet,
    env,
    fs::{File, Metadata},
    io,
    path::PathBuf,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data: blob:; font-src 'self'; connect-src 'self'; manifest-src 'self'; worker-src 'self'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";
const ERROR: &str = r#"{"error":"Ошибка сервера"}"#;
const EMBED: &str = "embed-reports.html";

pub(crate) struct Files {
    root: PathBuf,
    policy: HeaderName,
    embed: Option<HeaderValue>,
    telegram: bool,
}

fn embed_policy(value: &str) -> Option<HeaderValue> {
    let mut seen = HashSet::new();
    let mut sites = Vec::new();
    for site in value
        .split(|c: char| c == ',' || (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
        .filter(|s| !s.is_empty())
    {
        let host = site.strip_prefix("https://")?;
        if !host.contains('.')
            || host.split('.').any(|label| {
                label.is_empty()
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
        {
            return None;
        }
        if seen.insert(site) {
            sites.push(site);
        }
    }
    if sites.is_empty() {
        return None;
    }
    CSP.replace(
        "frame-ancestors 'none'",
        &format!("frame-ancestors {}", sites.join(" ")),
    )
    .parse()
    .ok()
}

impl Files {
    pub fn from_env() -> Self {
        Self {
            root: "dist".into(),
            policy: if env::var("CSP_MODE").as_deref() == Ok("report") {
                CONTENT_SECURITY_POLICY_REPORT_ONLY
            } else {
                CONTENT_SECURITY_POLICY
            },
            embed: env::var("VITE_PUBLIC_DEMO")
                .ok()
                .filter(|v| v == "1")
                .and_then(|_| embed_policy(&env::var("TODAY_CRM_EMBED_ANCESTORS").ok()?)),
            telegram: env::var_os("TODAY_CRM_TELEGRAM_URL")
                .or_else(|| env::var_os("OPENCRM_TELEGRAM_URL"))
                .is_some_and(|s| !s.is_empty()),
        }
    }

    pub async fn handle(
        self: &Arc<Self>,
        method: &Method,
        uri: &Uri,
        headers: &HeaderMap,
    ) -> Option<Response> {
        let path = uri.path();
        // Лимит, очередь поиска и проверка сайта начинаются с /api/.
        // Ворота Bearer и проверка дублей Authorization шире, они включают и /api.
        if path.starts_with("/api/")
            || (path.starts_with("/api") && headers.contains_key(AUTHORIZATION))
            || !path.starts_with('/')
            || (self.telegram
                && ((path == "/telegram/" && method == Method::GET)
                    || (matches!(path, "/telegram" | "/telegram/") && method == Method::POST)))
        {
            return None;
        }
        let (files, method, uri, headers) = (
            Arc::clone(self),
            method.clone(),
            uri.clone(),
            headers.clone(),
        );
        let head = method == Method::HEAD;
        let mut res = tokio::task::spawn_blocking(move || files.serve(&method, &uri, &headers))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_else(error);
        let h = res.headers_mut();
        h.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        h.insert(
            REFERRER_POLICY,
            HeaderValue::from_static("strict-origin-when-cross-origin"),
        );
        h.entry(&self.policy)
            .or_insert(HeaderValue::from_static(CSP));
        if head {
            *res.body_mut() = Body::empty();
        }
        Some(res)
    }

    fn serve(&self, method: &Method, uri: &Uri, headers: &HeaderMap) -> io::Result<Response> {
        let path = uri.path();
        let Some(decoded) = disk::decode(path) else {
            // express.static пропускает ошибку декодирования, но wildcard
            // декодирует путь ещё раз и передаёт ошибку общему обработчику.
            return Ok(error());
        };
        // Express снимает завершающий слеш в шаблоне app.all('/telegram/').
        // Маршрут GET без слеша зарегистрирован раньше и принимает также HEAD.
        if self.telegram && matches!(path, "/telegram" | "/telegram/") {
            if path == "/telegram" && matches!(*method, Method::GET | Method::HEAD) {
                return Ok(redirect::telegram(headers));
            }
            let mut res = message(405, "text/plain; charset=utf-8", "Method Not Allowed");
            res.headers_mut()
                .insert(ALLOW, HeaderValue::from_static("GET, POST"));
            res.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
            return Ok(res);
        }
        if method == Method::OPTIONS {
            let mut res = text(200, "text/plain", "GET, HEAD");
            res.headers_mut()
                .insert(ALLOW, HeaderValue::from_static("GET, HEAD"));
            return Ok(res);
        }
        if !matches!(*method, Method::GET | Method::HEAD) {
            return Ok(redirect::not_found(method.as_str(), path));
        }
        let policy = self
            .embed
            .as_ref()
            .filter(|_| matches!(path, "/embed/reports" | "/embed/reports/"));
        let target = if policy.is_some() {
            disk::lookup(&self.root, EMBED, false)?
        } else {
            match disk::lookup(&self.root, &decoded, path.ends_with('/'))? {
                Found::Directory => return Ok(redirect::directory(uri)),
                // У приложения нет исключения для отсутствующих .js, .css и картинок.
                Found::Missing => disk::lookup(&self.root, "index.html", false)?,
                file => file,
            }
        };
        let Found::File(file, stat, mime) = target else {
            if policy.is_some() {
                return Ok(message(
                    404,
                    "text/plain; charset=utf-8",
                    "Окно отчётов не собрано",
                ));
            }
            return Ok(error());
        };
        let mut res = send(file, stat, mime, headers, method == Method::HEAD)?;
        if let Some(policy) = policy {
            res.headers_mut().insert(&self.policy, policy.clone());
            res.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        }
        Ok(res)
    }
}

fn send(
    file: File,
    stat: Metadata,
    mime: &'static str,
    headers: &HeaderMap,
    head: bool,
) -> io::Result<Response> {
    // В Node Stats.mtime округляет до миллисекунд, HTTP-дата отбрасывает доли секунды.
    let elapsed = stat
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let ms = ((elapsed.as_secs() * 1000) as f64 + f64::from(elapsed.subsec_nanos()) / 1e6).round()
        as u64;
    let modified = UNIX_EPOCH + Duration::from_secs(ms / 1000);
    let size = stat.len();
    let tag = format!("W/\"{size:x}-{ms:x}\"");
    let mut res = Response::builder()
        .header(ACCEPT_RANGES, "bytes")
        .header(CACHE_CONTROL, "public, max-age=0")
        .header(LAST_MODIFIED, fmt_http_date(modified))
        .header(ETAG, &tag);
    let span = match conditions::select(headers, &tag, Some(modified), size) {
        Selection::Full => 0..size,
        Selection::NotModified => return Ok(res.status(304).body(Body::empty()).unwrap()),
        Selection::Partial(span) => {
            res = res.status(206).header(
                CONTENT_RANGE,
                format!("bytes {}-{}/{size}", span.start, span.end - 1),
            );
            span
        }
        failure @ (Selection::Unsatisfiable | Selection::PreconditionFailed) => {
            // Как у прежнего сервера Node: 500 с заголовками файла,
            // сохраняя заголовки файла, а res.json дописывает кодировку.
            if matches!(failure, Selection::Unsatisfiable) {
                res = res.header(CONTENT_RANGE, format!("bytes */{size}"));
            }
            let ty = mime.split(';').next().unwrap();
            return Ok(res
                .status(500)
                .header(CONTENT_TYPE, format!("{ty}; charset=utf-8"))
                .header(CONTENT_LENGTH, ERROR.len())
                .body(Body::from(ERROR))
                .unwrap());
        }
    };
    let len = span.end - span.start;
    let body = if head {
        Body::empty()
    } else {
        disk::body(file, span)?
    };
    Ok(res
        .header(CONTENT_TYPE, mime)
        .header(CONTENT_LENGTH, len)
        .body(body)
        .unwrap())
}

fn text(status: u16, ty: &'static str, body: impl Into<String>) -> Response {
    let body = body.into();
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, ty)
        .header(CONTENT_LENGTH, body.len())
        .body(Body::from(body))
        .unwrap()
}

fn message(status: u16, ty: &'static str, body: &'static str) -> Response {
    let mut res = text(status, ty, body);
    res.headers_mut()
        .insert(ETAG, crm_core::auth::etag(body).parse().unwrap());
    res
}

fn error() -> Response {
    message(500, "application/json; charset=utf-8", ERROR)
}

#[cfg(test)]
mod tests;
