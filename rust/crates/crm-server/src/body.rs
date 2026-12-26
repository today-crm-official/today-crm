//! Один бюджет для всех пользователей. Фиксируем цену до выделения дерева:
//! медленный отправитель и очередь писателя не должны умножать её на число соединений.
mod admission;
mod fields;
mod receive;
mod reject;
mod share;
pub(crate) use admission::tree;
use axum::{
    body::{Body, Bytes},
    extract::Request,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use crm_core::{auth::JsonResponse, error, personal::Write};
pub(crate) use fields::select;
use futures_util::StreamExt;
pub(crate) use receive::{discard, drain};
pub(crate) use reject::{compressed, oversize};
pub(crate) use share::Owner;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{Semaphore, SemaphorePermit},
    time::timeout,
};

pub(crate) const MAX_JSON: usize = 1 << 20;
const SHORT: usize = 8192;
const WAIT: Duration = Duration::from_secs(3);
pub(crate) const RECEIVE: Duration = Duration::from_secs(300);
type Permit = SemaphorePermit<'static>;

const KIB: usize = 1024;
const TREE_KIB: usize = 32 * KIB;
static TREE: Semaphore = Semaphore::const_new(TREE_KIB);
static SHORT_TREE: Semaphore = Semaphore::const_new(8 * KIB);

// Вложенный запрос MCP уже занял место инструмента и держит внешнее тело.
// Он может взять свободное место, но не вставать за самим собой. Второе
// поле — КиБ, которые внешний вызов уже оплатил для одного вложенного дерева.
#[derive(Clone, Copy)]
pub(crate) struct Internal(pub bool, pub usize);

pub(crate) fn paid(req: &Request) -> usize {
    req.extensions().get::<Internal>().map_or(0, |i| i.1)
}

// Сколько памяти держит уже разобранное дерево: строки по ёмкости,
// массивы по ёмкости Vec, поле объекта со своим местом в индексе.
pub(crate) fn footprint(v: &serde_json::Value) -> usize {
    use serde_json::Value;
    const NODE: usize = std::mem::size_of::<Value>();
    match v {
        Value::String(s) => s.capacity(),
        Value::Array(a) => a.capacity() * NODE + a.iter().map(footprint).sum::<usize>(),
        Value::Object(m) => m
            .iter()
            .map(|(k, v)| k.capacity() + 3 * NODE + footprint(v))
            .sum(),
        _ => 0,
    }
}

// Инструмент уже стоит в очереди своего пользователя. Вложенная запись
// платит за своё дерево, но не должна ждать освобождения самой себя.
pub(crate) fn client<'a>(req: &Request, name: &'a str) -> Option<&'a str> {
    (!matches!(req.extensions().get::<Internal>(), Some(Internal(true, _)))).then_some(name)
}
pub(crate) fn busy() -> JsonResponse {
    let mut r = error(503, "База занята, повторите запрос через 5 с");
    r.headers.insert("retry-after", "5".into());
    r
}

pub(crate) fn length(h: &HeaderMap) -> Option<usize> {
    if h.contains_key(header::TRANSFER_ENCODING) {
        return None;
    }
    h.get(header::CONTENT_LENGTH)?.to_str().ok()?.parse().ok()
}

fn json(h: &HeaderMap) -> bool {
    h.get(header::CONTENT_TYPE).is_some_and(|v| {
        v.as_bytes()
            .split(|b| *b == b';')
            .next()
            .unwrap_or_default()
            .trim_ascii()
            .eq_ignore_ascii_case(b"application/json")
    })
}

pub(crate) fn refused(mcp: bool, writing: Option<&'static str>) -> Response {
    let mut r = if mcp {
        let body = serde_json::json!({
            "jsonrpc":"2.0", "id":null,
            "error":{"code":-32000,"message":"Сервер занят. Повторите через 5 с"}
        });
        let mut r = JsonResponse::new(503, body.to_string());
        r.headers.insert("retry-after", "5".into());
        r
    } else {
        busy()
    };
    if let Some(mark) = writing {
        r.headers.insert("x-writing", mark.into());
    }
    crate::native::reply(r, false)
}

// Для стенда: сколько байтов тел держат доли и сколько мест свободно.
// После каждого сценария все счётчики должны вернуться к исходным.
pub(crate) fn counters() -> JsonResponse {
    let (held, transfers) = receive::usage();
    let [tree, short_tree, medium] = admission::free();
    crm_core::ok(serde_json::json!({
        "held": held, "transfers": transfers, "tree": tree, "short_tree": short_tree,
        "medium": medium,
    }))
}

#[derive(Clone, Copy)]
pub(crate) enum Target<'a> {
    Write(&'a Write),
    Mcp,
    Tools(&'a crate::mcp::Catalog),
    Api,
}

pub(crate) enum Input {
    Missing,
    Large,
    Json(Bytes, usize),
}

// Для оценки памяти достаточно границ строк, чисел и контейнеров.
// Синтаксис, глубину и размер чисел проверит штатный парсер уже после списания.
fn estimate(raw: &[u8], target: Target<'_>) -> usize {
    let decoded = String::from_utf8_lossy(raw);
    let text = decoded.trim_start_matches('\u{feff}');
    let array = text.trim_start().starts_with('[');
    // Начало массива оплачивает минимальную ёмкость Vec (4 Value).
    // Дальше учитываем удвоение и старую область при росте. Для поля
    // объекта нужны ещё ключ, индекс и место при сортировке (docs/dev/rust-port.md, «Тела запросов»).
    let mut bytes = 1024 + text.len() * 4;
    let projected = matches!(target,Target::Write(w) if w.scalar_fields().is_some());
    let mut i = 0;
    let s = text.as_bytes();
    while i < s.len() {
        let c = s[i];
        i += 1;
        match c {
            b'"' => {
                while i < s.len() && s[i] != b'"' {
                    if s[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
            }
            b'[' | b'{' => bytes += 384,
            b':' => bytes += 1024,
            b',' => bytes += 256,
            _ => {}
        }
    }
    // Только PATCH v4 читает элементы массива верхнего уровня.
    // Инструмент может построить ещё одно тело из аргументов.
    if matches!(target, Target::Mcp | Target::Tools(_)) {
        bytes *= 2;
    }
    if projected {
        bytes = 8 * KIB + 6 * text.len();
    }
    if array && !matches!(target, Target::Api) {
        syntax_cost(raw)
    } else {
        bytes.div_ceil(KIB)
    }
}

#[cfg(test)]
pub(crate) fn weight(raw: &[u8], target: Target<'_>) -> Option<usize> {
    Some(estimate(raw, target)).filter(|n| *n <= TREE_KIB)
}
// При замене некорректного UTF-8 потребуется отдельная строка.
pub(crate) fn syntax_cost(raw: &[u8]) -> usize {
    if std::str::from_utf8(raw).is_ok() {
        4
    } else {
        4 + (6 * raw.len()).div_ceil(KIB)
    }
}

// who опознаёт отправителя по заголовкам до чтения тела: от этого зависит
// доля, в которой тело ждёт. Err — готовый отказ.
pub(crate) async fn prepare(
    req: &mut Request,
    target: Target<'_>,
    who: impl AsyncFnOnce() -> Owner,
) -> Result<Input, Response> {
    let h = req.headers();
    if !json(h)
        || !(h.contains_key(header::CONTENT_LENGTH) || h.contains_key(header::TRANSFER_ENCODING))
    {
        return Ok(Input::Missing);
    }
    if let Some(refusal) = reject::unreadable(h) {
        return Err(crate::native::reply(refusal, false));
    }
    // Тело дочитает отказ после списания, без буфера и без резерва.
    if length(h).is_some_and(|n| n > MAX_JSON) {
        return Ok(Input::Large);
    }
    let mcp = matches!(target, Target::Mcp | Target::Tools(_));
    let fast = receive::tiny(req)
        .await
        .map_err(IntoResponse::into_response)?;
    let (data, owner) = match fast {
        Some(data) => (data, None),
        None => {
            let owner = who().await;
            let data = match receive::read(req, RECEIVE, &owner).await {
                Ok(data) => data,
                Err(StatusCode::PAYLOAD_TOO_LARGE) => return Ok(Input::Large),
                Err(StatusCode::SERVICE_UNAVAILABLE) => return Err(refused(mcp, None)),
                Err(status) => return Err(status.into_response()),
            };
            (data, Some(owner))
        }
    };
    let data = if let Target::Tools(catalog) = target
        && data.len() > SHORT
        && let Some(owner) = &owner
        && let Some(small) = fields::compact(&data, catalog)
    {
        receive::complete(small, owner)
            .await
            .map_err(|_| refused(true, None))?
    } else {
        data
    };
    let target = match target {
        Target::Tools(_) => Target::Mcp,
        other => other,
    };
    // Половинку суррогатной пары V8 принимает, serde — нет.
    let data = match crm_core::json::mend(&data) {
        std::borrow::Cow::Borrowed(_) => data,
        // Байт вне UTF-8 превращается в три.
        std::borrow::Cow::Owned(mended) if mended.len() > MAX_JSON => return Ok(Input::Large),
        std::borrow::Cow::Owned(mended) => receive::mended(mended, data),
    };
    // Тело плотнее всего бюджета разбираем в одиночку: других деревьев в это время нет.
    let n = estimate(&data, target).min(TREE_KIB);
    Ok(Input::Json(data, n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Method;

    #[tokio::test]
    async fn mime_and_protocol_do_not_depend_on_ascii_parameters() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_bytes(b"application/json; a=\"\xff\"").unwrap(),
        );
        assert!(json(&headers));
        let response = refused(true, Some("copy"));
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()["x-writing"], "copy");
        assert_eq!(response.headers()["retry-after"], "5");
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let reply = serde_json::from_slice::<serde_json::Value>(&body).unwrap();
        assert_eq!(reply["jsonrpc"], "2.0");
        assert_eq!(reply["error"]["code"], -32000);
        assert!(reply["id"].is_null());
    }

    #[test]
    fn account_for_shape_and_batch_semantics() {
        let compact = format!(r#"{{"x":"{}"}}"#, "x".repeat(300_000));
        let dense = format!(r#"{{"x":[{}0]}}"#, "0,".repeat(150_000));
        assert!(weight(compact.as_bytes(), Target::Api).is_some());
        assert_eq!(weight(dense.as_bytes(), Target::Api), None);
        let batch = format!("[{}0]", "0,".repeat(150_000));
        assert_eq!(weight(batch.as_bytes(), Target::Mcp), Some(4));
        assert_eq!(weight(batch.as_bytes(), Target::Api), None);
        let job = Write::parse(&Method::PUT, &"/api/me/theme".parse().unwrap()).unwrap();
        assert_eq!(weight(batch.as_bytes(), Target::Write(&job)), Some(4));
        let quoted = format!(r#"{{"x":"{}"}}"#, r#"[{{\":,"#.repeat(50_000));
        assert!(weight(quoted.as_bytes(), Target::Api).is_some());
    }

    #[tokio::test]
    async fn chunked_limit_and_dense_body() {
        let mut req = Request::post("/api/mcp")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::TRANSFER_ENCODING, "chunked")
            .body(Body::from_stream(futures_util::stream::iter([
                Ok::<_, std::io::Error>(vec![b' '; MAX_JSON]),
                Ok(vec![b'!']),
            ])))
            .unwrap();
        let who = async || Owner::known("k:chunked");
        assert!(matches!(
            prepare(&mut req, Target::Mcp, who).await,
            Ok(Input::Large)
        ));
        let original = format!(r#"{{"x":[{}0]}}"#, "0,".repeat(180_000));
        *req.body_mut() = Body::from(original.clone());
        let Ok(Input::Json(data, price)) = prepare(&mut req, Target::Mcp, who).await else {
            panic!("тело не принято");
        };
        assert_eq!((data, price), (original.into(), TREE_KIB));

        // Замена байтов вне UTF-8 не выходит ни за предел тела, ни из учёта памяти.
        *req.body_mut() = Body::from([b"\"".as_slice(), &[0xff; 400_000], b"\""].concat());
        assert!(matches!(
            prepare(&mut req, Target::Mcp, who).await,
            Ok(Input::Large)
        ));
        let who = async || Owner::known("k:mended");
        *req.body_mut() = Body::from([b"\"".as_slice(), &[0xff; 200_000], b"\""].concat());
        let Ok(Input::Json(data, _)) = prepare(&mut req, Target::Mcp, who).await else {
            panic!("тело не принято");
        };
        assert_eq!(data.len(), 600_002);
        assert!(receive::usage().0 >= 200_002);
    }
}
