//! Ответы маршрутов файлов в том виде, что даёт Express: res.sendFile (модуль send),
//! fail после заголовков файла и Content-Disposition.
use crate::files::{
    conditions::{self, Selection},
    disk,
};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderName, HeaderValue, header::*},
    response::Response,
};
use httpdate::fmt_http_date;
use std::{
    fs::File,
    io,
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

// Заголовки, которые setSecurityHeaders ставит каждому ответу /api до маршрута.
pub(super) fn base() -> HeaderMap {
    let mut h = HeaderMap::new();
    let json = crm_core::auth::JsonResponse::new(200, String::new());
    for (name, value) in json.headers {
        if !matches!(name, "content-type" | "content-length" | "etag") {
            h.insert(HeaderName::from_static(name), value.parse().unwrap());
        }
    }
    h
}

pub(super) fn set(h: &mut HeaderMap, name: HeaderName, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        h.insert(name, value);
    }
}

// mime-types.charset: типы из mime-db со своей кодировкой и text/*.
const CHARSETS: [(&str, &str); 41] = [
    ("application/3gpdash-qoe-report+xml", "utf-8"),
    ("application/beep+xml", "utf-8"),
    ("application/cda+xml", "utf-8"),
    ("application/elm+json", "utf-8"),
    ("application/emergencycalldata.cap+xml", "utf-8"),
    ("application/fhir+json", "utf-8"),
    ("application/fhir+xml", "utf-8"),
    ("application/hl7v2+xml", "utf-8"),
    ("application/im-iscomposing+xml", "utf-8"),
    ("application/javascript", "utf-8"),
    ("application/json", "utf-8"),
    ("application/manifest+json", "utf-8"),
    ("application/msc-ivr+xml", "utf-8"),
    ("application/msc-mixer+xml", "utf-8"),
    ("application/news-checkgroups", "us-ascii"),
    ("application/news-groupinfo", "us-ascii"),
    ("application/pidf+xml", "utf-8"),
    ("application/pidf-diff+xml", "utf-8"),
    ("application/poc-settings+xml", "utf-8"),
    ("application/prs.cyn", "7-bit"),
    ("application/vnd.fdsn.stationxml+xml", "xml-based"),
    ("application/vnd.omads-email+xml", "utf-8"),
    ("application/vnd.omads-file+xml", "utf-8"),
    ("application/vnd.omads-folder+xml", "utf-8"),
    ("application/vnd.syncml+xml", "utf-8"),
    ("application/vnd.syncml.dm+wbxml", "utf-8"),
    ("application/vnd.syncml.dm+xml", "utf-8"),
    ("application/vnd.syncml.dmddf+xml", "utf-8"),
    ("application/vnd.syncml.dmtnds+xml", "utf-8"),
    ("application/vnd.wap.wbxml", "utf-8"),
    ("text/css", "utf-8"),
    ("text/javascript", "utf-8"),
    ("text/n3", "utf-8"),
    ("text/parameters", "utf-8"),
    ("text/provenance-notation", "utf-8"),
    ("text/turtle", "utf-8"),
    ("text/vnd.debian.copyright", "utf-8"),
    ("text/vnd.esmertec.theme-descriptor", "utf-8"),
    ("text/vnd.sun.j2me.app-descriptor", "utf-8"),
    ("text/vnd.trolltech.linguist", "utf-8"),
    ("text/vtt", "utf-8"),
];

// mime.contentType для значения с «/»: res.set дописывает кодировку типа.
// Значение без «/» crm-core заменяет на application/octet-stream.
pub(super) fn content_type(mime: &str) -> String {
    if mime.contains("charset") {
        return mime.into();
    }
    let ty = mime
        .trim_start_matches([' ', '\t', '\n', '\r', '\u{b}', '\u{c}'])
        .split([';', ' ', '\t', '\n', '\r'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let charset = CHARSETS
        .iter()
        .find(|(t, _)| *t == ty)
        .map(|(_, c)| *c)
        .or_else(|| ty.starts_with("text/").then_some("utf-8"));
    match charset {
        Some(c) => format!("{mime}; charset={c}"),
        None => mime.into(),
    }
}

// Тип файла по расширению, как send (mime.contentType(extname)). Имена в папке
// загрузок — шестнадцатеричные, иногда с .jpg; у демо — только звук и картинки.
fn by_extension(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("mp3") => "audio/mpeg",
        Some("ogg" | "oga" | "opus") => "audio/ogg",
        Some("m4a") => "audio/mp4",
        Some("wav") => "audio/wav",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

// encodeURIComponent: всё, кроме букв, цифр и - _ . ! ~ * ' ( ).
pub(super) fn uri_component(s: &str) -> String {
    use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
    const KEEP: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'!')
        .remove(b'~')
        .remove(b'*')
        .remove(b'\'')
        .remove(b'(')
        .remove(b')');
    utf8_percent_encode(s, KEEP).to_string()
}

// Content-Disposition по RFC 5987: запасное имя «file» и имя в UTF-8.
pub(super) fn disposition(kind: &str, name: &str) -> String {
    let name = if name.is_empty() { "file" } else { name };
    let encoded = uri_component(name)
        .replace('!', "%21")
        .replace('\'', "%27")
        .replace('(', "%28")
        .replace(')', "%29")
        .replace('*', "%2A");
    format!("{kind}; filename=\"file\"; filename*=UTF-8''{encoded}")
}

// contentDisposition.create(basename(name)) у res.download (content-disposition 2).
pub(super) fn attachment(name: &str) -> String {
    let base = name.trim_end_matches('/');
    let base = base.rsplit('/').next().unwrap_or_default();
    let token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+.^_`|~-".contains(&b))
    };
    let quoted = |s: &str| {
        if token(s) {
            s.to_owned()
        } else {
            format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
        }
    };
    let ascii = base.bytes().all(|b| (0x20..0x7f).contains(&b));
    let escaped = base
        .as_bytes()
        .windows(3)
        .any(|w| w[0] == b'%' && w[1].is_ascii_hexdigit() && w[2].is_ascii_hexdigit());
    if ascii && !escaped {
        return format!("attachment; filename={}", quoted(base));
    }
    // getAscii заменяет каждую единицу UTF-16 вне печатного ASCII знаком «?».
    let fallback: String = base
        .chars()
        .flat_map(|c| {
            let n = if (' '..='~').contains(&c) {
                0
            } else {
                c.len_utf16()
            };
            (0..n.max(1)).map(move |_| if n == 0 { c } else { '?' })
        })
        .collect();
    let mut extended = String::new();
    for c in uri_component(base).chars() {
        match c {
            '\'' | '(' | ')' | '*' => extended.push_str(&format!("%{:X}", c as u32)),
            c => extended.push(c),
        }
    }
    format!(
        "attachment; filename={}; filename*=UTF-8''{extended}",
        quoted(&fallback)
    )
}

// res.status(code).json({ error }) после заголовков маршрута и send:
// тип сохраняется с кодировкой utf-8, ETag файла не заменяется.
pub(super) fn fail(status: u16, message: &str, mut h: HeaderMap, head: bool) -> Response {
    let body = serde_json::json!({ "error": message }).to_string();
    let ty = match h.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()) {
        Some(ty) => with_charset(ty),
        None => "application/json; charset=utf-8".into(),
    };
    set(&mut h, CONTENT_TYPE, &ty);
    if !h.contains_key(ETAG) {
        set(&mut h, ETAG, &crm_core::auth::etag(&body));
    }
    h.insert(CONTENT_LENGTH, body.len().into());
    let mut res = Response::new(if head {
        Body::empty()
    } else {
        Body::from(body)
    });
    *res.status_mut() = axum::http::StatusCode::from_u16(status).unwrap();
    *res.headers_mut() = h;
    res
}

// setCharset в Express: content-type.parse и format с charset=utf-8.
fn with_charset(ty: &str) -> String {
    let mut parts = ty.split(';');
    let main = parts.next().unwrap_or_default().trim().to_ascii_lowercase();
    let mut out = main;
    for p in parts {
        let p = p.trim();
        let Some((k, v)) = p.split_once('=') else {
            continue;
        };
        let k = k.trim().to_ascii_lowercase();
        if k != "charset" {
            out.push_str(&format!("; {k}={}", v.trim()));
        }
    }
    out.push_str("; charset=utf-8");
    out
}

pub(super) struct Options {
    // lastModified: false у подписанной ссылки.
    pub last_modified: bool,
    // dotfiles: 'deny' — любая часть пути с точкой в начале даёт ошибку.
    pub deny_dots: bool,
    // headers у res.download: ставятся вместе с заголовками файла.
    pub disposition: Option<String>,
}

// Ошибка send: заголовки, которые уже стояли на ответе, когда Express передал её
// обработчику (обратному вызову маршрута или общему обработчику ошибок).
pub(super) struct Failed(pub HeaderMap);

// send 1.2 через res.sendFile. Cache-Control уже стоит (no-store или свой у маршрута),
// поэтому send его не ставит. ETag есть всегда: etag включён в приложении.
pub(super) fn file(
    path: &Path,
    options: &Options,
    mut h: HeaderMap,
    req: &HeaderMap,
    head: bool,
) -> Result<Response, Failed> {
    let text = path.to_string_lossy();
    let dotted = |part: &&str| part.len() > 1 && part.starts_with('.');
    let hidden = if options.deny_dots {
        text.split('/').any(|p| dotted(&p))
    } else {
        text.rsplit('/').next().is_some_and(|p| dotted(&p))
    };
    if hidden {
        return Err(Failed(h));
    }
    let opened = File::open(path).and_then(|f| {
        let stat = f.metadata()?;
        if stat.is_file() {
            Ok((f, stat))
        } else {
            Err(io::ErrorKind::IsADirectory.into())
        }
    });
    let Ok((file, stat)) = opened else {
        return Err(Failed(h));
    };
    let Ok(elapsed) = stat
        .modified()
        .and_then(|m| m.duration_since(UNIX_EPOCH).map_err(io::Error::other))
    else {
        return Err(Failed(h));
    };
    // Как в files.rs: Stats.mtime округляет до миллисекунд, дата — до секунд.
    let ms = ((elapsed.as_secs() * 1000) as f64 + f64::from(elapsed.subsec_nanos()) / 1e6).round()
        as u64;
    let modified = UNIX_EPOCH + Duration::from_secs(ms / 1000);
    let size = stat.len();
    let tag = format!("W/\"{size:x}-{ms:x}\"");
    if let Some(d) = &options.disposition {
        set(&mut h, CONTENT_DISPOSITION, d);
    }
    h.entry(ACCEPT_RANGES)
        .or_insert(HeaderValue::from_static("bytes"));
    if options.last_modified && !h.contains_key(LAST_MODIFIED) {
        set(&mut h, LAST_MODIFIED, &fmt_http_date(modified));
    }
    if !h.contains_key(ETAG) {
        set(&mut h, ETAG, &tag);
    }
    let tag = h
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    if !h.contains_key(CONTENT_TYPE) {
        set(&mut h, CONTENT_TYPE, by_extension(path));
    }
    let modified = options.last_modified.then_some(modified);
    let (status, span) = match conditions::select(req, &tag, modified, size) {
        Selection::Full => (200, 0..size),
        Selection::NotModified => {
            for name in [
                CONTENT_ENCODING,
                CONTENT_LANGUAGE,
                CONTENT_LENGTH,
                CONTENT_RANGE,
                CONTENT_TYPE,
            ] {
                h.remove(name);
            }
            let mut res = Response::new(Body::empty());
            *res.status_mut() = axum::http::StatusCode::NOT_MODIFIED;
            *res.headers_mut() = h;
            return Ok(res);
        }
        Selection::Partial(span) => {
            set(
                &mut h,
                CONTENT_RANGE,
                &format!("bytes {}-{}/{size}", span.start, span.end - 1),
            );
            (206, span)
        }
        Selection::Unsatisfiable => {
            set(&mut h, CONTENT_RANGE, &format!("bytes */{size}"));
            return Err(Failed(h));
        }
        Selection::PreconditionFailed => return Err(Failed(h)),
    };
    h.insert(CONTENT_LENGTH, (span.end - span.start).into());
    let body = if head {
        Body::empty()
    } else {
        disk::body(file, span).map_err(|_| Failed(h.clone()))?
    };
    let mut res = Response::new(body);
    *res.status_mut() = axum::http::StatusCode::from_u16(status).unwrap();
    *res.headers_mut() = h;
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispositions_follow_node() {
        assert_eq!(
            attachment("счёт.pdf"),
            "attachment; filename=\"????.pdf\"; filename*=UTF-8''%D1%81%D1%87%D1%91%D1%82.pdf"
        );
        assert_eq!(attachment("a b.txt"), "attachment; filename=\"a b.txt\"");
        assert_eq!(attachment("dir/x.pdf"), "attachment; filename=x.pdf");
        assert_eq!(
            attachment("100%25.txt"),
            "attachment; filename=100%25.txt; filename*=UTF-8''100%2525.txt"
        );
        assert_eq!(
            attachment("it's (1).txt"),
            "attachment; filename=\"it's (1).txt\""
        );
        assert_eq!(
            attachment("😀.txt"),
            "attachment; filename=\"??.txt\"; filename*=UTF-8''%F0%9F%98%80.txt"
        );
        assert_eq!(
            disposition("inline", "it's (1)*.pdf"),
            "inline; filename=\"file\"; filename*=UTF-8''it%27s%20%281%29%2A.pdf"
        );
        assert_eq!(
            disposition("attachment", ""),
            "attachment; filename=\"file\"; filename*=UTF-8''file"
        );
        assert_eq!(content_type("text/plain"), "text/plain; charset=utf-8");
        assert_eq!(
            content_type("application/JSON"),
            "application/JSON; charset=utf-8"
        );
        assert_eq!(content_type("image/png"), "image/png");
        assert_eq!(with_charset("Image/PNG"), "image/png; charset=utf-8");
    }
}
