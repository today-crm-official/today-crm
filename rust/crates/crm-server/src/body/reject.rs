//! Отказы, для которых тело не нужно: сжатие, чужая кодировка, размер.
use super::*;

// Тело читаем только несжатое и в UTF-8. Express принимал ещё gzip, deflate, br и UTF-16,
// но ни браузер, ни мостики так не пишут, а распаковка обошла бы предел размера.
pub(super) fn unreadable(h: &HeaderMap) -> Option<JsonResponse> {
    if compressed(h) {
        return Some(error(
            415,
            "Сжатое тело не принимается: пришлите запрос без Content-Encoding",
        ));
    }
    named_charset(h)
        .is_some_and(|name| !name.is_empty() && !name.eq_ignore_ascii_case(b"utf-8"))
        .then(|| error(415, "Тело запроса принимается только в UTF-8"))
}

// identity и пустое значение означают обычное тело: так пишут некоторые клиенты HTTP.
pub(crate) fn compressed(h: &HeaderMap) -> bool {
    h.get_all(header::CONTENT_ENCODING).iter().any(|v| {
        let v = v.as_bytes().trim_ascii();
        !v.is_empty() && !v.eq_ignore_ascii_case(b"identity")
    })
}

fn named_charset(h: &HeaderMap) -> Option<Vec<u8>> {
    let value = h.get(header::CONTENT_TYPE).map(|v| v.as_bytes())?;
    let space = |b: u8| b == b' ' || b == b'\t';
    let len = value.len();
    let mut i = value.iter().position(|b| *b == b';').unwrap_or(len);
    while i < len {
        i += 1;
        while i < len && space(value[i]) {
            i += 1;
        }
        let start = i;
        while i < len && !matches!(value[i], b';' | b'=') {
            i += 1;
        }
        if i >= len || value[i] == b';' {
            continue;
        }
        let key = value[start..i].trim_ascii_end();
        i += 1;
        while i < len && space(value[i]) {
            i += 1;
        }
        let mut found = None;
        if i < len && value[i] == b'"' {
            i += 1;
            let mut text = Vec::new();
            while i < len {
                let c = value[i];
                i += 1;
                if c == b'"' {
                    found = Some(text);
                    break;
                }
                if c == b'\\' && i < len {
                    text.push(value[i]);
                    i += 1;
                } else {
                    text.push(c);
                }
            }
            // Без закрывающей кавычки параметр не сохраняется.
            while i < len && value[i] != b';' {
                i += 1;
            }
        } else {
            let from = i;
            while i < len && value[i] != b';' {
                i += 1;
            }
            found = Some(value[from..i].trim_ascii_end().to_vec());
        }
        if key.eq_ignore_ascii_case(b"charset")
            && let Some(name) = found
        {
            return Some(name);
        }
    }
    None
}

fn comms(path: &str) -> bool {
    matches!(
        path.strip_prefix("/api/v1/")
            .and_then(|v| v.split('/').next()),
        Some("calls" | "messages" | "channel-status")
    )
}

fn message(path: &str) -> JsonResponse {
    let text = if let Some(name) = path.strip_prefix("/api/import/") {
        if name.strip_suffix(".csv").is_some_and(|stem| {
            !stem.is_empty()
                && stem
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        }) {
            "Файл больше 900 КБ: разбейте таблицу на части, например по воронкам"
        } else {
            "Тело запроса больше 1 МБ: пришлите меньше строк (разумно 100–200 за вызов)"
        }
    } else if comms(path) {
        "Событие больше 64 КБ"
    } else {
        "Запрос больше 1 МБ: сократите текст или отправьте данные частями"
    };
    error(413, text)
}

// Слишком большое тело дочитываем без буфера и без места в очередях: отправитель с обычной
// скоростью получает текст отказа и сохраняет соединение, а молчащий держит только свой сокет.
pub(crate) async fn oversize(req: &mut Request) -> Response {
    let answer = message(req.uri().path());
    if discard(req).await {
        crate::native::reply(answer, req.method() == axum::http::Method::HEAD)
    } else {
        StatusCode::REQUEST_TIMEOUT.into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(value: &[u8]) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_bytes(value).unwrap(),
        );
        h
    }

    // Ожидания получены от content-type 2.1.0 и проверки express.json.
    #[test]
    fn charset_follows_body_parser() {
        for (value, valid) in [
            ("application/json", true),
            ("application/json; charset=utf-8", true),
            ("application/json;charset=UTF-16", true),
            ("application/json; charset=latin1", false),
            ("application/json; charset=\"UTF-8\"", true),
            ("application/json; charset=\"l\\atin1\"", false),
            ("application/json; charset=\"\\utf-8\"", true),
            ("application/json; charset=utf-8; charset=latin1", true),
            ("application/json; charset=latin1; charset=utf-8", false),
            ("application/json; charset=", true),
            ("application/json;;", true),
            ("application/json; x; charset=koi8-r", false),
            ("application/json; x=1;charset = utf-8 ", true),
            ("application/json; CHARSET\t=\tKOI8", false),
            ("application/json; charset=\"utf-8", true),
            ("application/json; charset=\"koi8", true),
            (
                "application/json; a=\"x;charset=koi8\"; charset=utf-8",
                true,
            ),
            (
                "application/json; a=\"x\\\";charset=koi8\"; charset=utf-8",
                true,
            ),
            ("application/json; a=\"x\\\"; charset=koi8", true),
            ("application/json; charset", true),
            ("application/json; =koi8; charset=utf-8", true),
            ("application/json; charset =koi8", false),
            ("application/json; charset=ut", false),
            ("application/json; charset=utf", false),
            ("application/json; charset=UTF-", true),
            ("application/json; charset=\"\";charset=koi8", true),
            ("application/json; a=b=charset=koi8", true),
            ("application/json; a=\"b\"charset=koi8; charset=koi8", false),
            ("application/json; charset= \"utf-8\"x", true),
            ("application/json; charset=\tkoi8\t", false),
            ("application/json ; charset=koi8", false),
            ("application/json; charset=\"koi8\\", true),
            ("application/json; a=\\\"; charset=koi8", false),
            ("application/json; xcharset=koi8", true),
            ("application/json;charset=utf-8;", true),
            ("application/json; charset=\" utf-8\"", false),
            ("application/json; charset=utf-8 x", true),
        ] {
            let name = named_charset(&typed(value.as_bytes())).unwrap_or_default();
            let utf = name.is_empty()
                || name
                    .get(..4)
                    .is_some_and(|p| p.eq_ignore_ascii_case(b"utf-"));
            assert_eq!(utf, valid, "{value}");
        }
        assert!(named_charset(&typed(b"application/json; a=\"\xff\"")).is_none());
        assert!(named_charset(&HeaderMap::new()).is_none());
    }

    #[test]
    fn unreadable_bodies_and_route_text() {
        let mut coded = typed(b"application/json");
        assert!(unreadable(&coded).is_none());
        for (coding, refused) in [
            ("identity", false),
            ("Identity", false),
            ("", false),
            ("gzip", true),
            ("br", true),
            ("identity, gzip", true),
        ] {
            coded.insert(header::CONTENT_ENCODING, coding.parse().unwrap());
            assert_eq!(unreadable(&coded).is_some(), refused, "{coding}");
        }
        let legacy = typed(b"application/json; charset=utf-16");
        assert_eq!(unreadable(&legacy).unwrap().status, 415);

        for (path, text) in [
            ("/api/import/deals_2-a.csv", "Файл больше 900 КБ"),
            ("/api/import/de.als.csv", "Тело запроса больше 1 МБ"),
            ("/api/import/.csv", "Тело запроса больше 1 МБ"),
            ("/api/import/plans", "Тело запроса больше 1 МБ"),
            ("/api/v1/messages/7/8/files", "Событие больше 64 КБ"),
            ("/api/v1/channel-status", "Событие больше 64 КБ"),
            ("/api/v1/deals/7/stage", "Запрос больше 1 МБ"),
            ("/api/tasks", "Запрос больше 1 МБ"),
        ] {
            let reply = message(path);
            assert_eq!(reply.status, 413);
            assert!(reply.body.contains(text), "{path}: {}", reply.body);
        }
    }
}
