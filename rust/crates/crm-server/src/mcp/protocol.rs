use super::*;
use base64::{
    Engine as _, alphabet,
    engine::{GeneralPurpose, GeneralPurposeConfig},
};

use serde::Serialize;

// Buffer.from игнорирует лишние биты последнего символа перед знаком '='.
const HEADER_BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
);

const VERSIONS: [&str; 4] = ["2026-07-28", "2025-11-25", "2025-06-18", "2025-03-26"];
const VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const CAPS: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER: &str = "io.modelcontextprotocol/serverInfo";

fn decode(raw: String) -> String {
    if let Some(inner) = raw
        .strip_prefix("=?base64?")
        .and_then(|v| v.strip_suffix("?="))
        && inner.len().is_multiple_of(4)
        && let Ok(bytes) = HEADER_BASE64.decode(inner)
        && let Ok(text) = String::from_utf8(bytes)
    {
        return text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned();
    }
    raw
}
fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.contains_key(name).then(|| {
        headers
            .get_all(name)
            .iter()
            .map(|h| {
                h.as_bytes()
                    .iter()
                    .copied()
                    .map(char::from)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join(", ")
    })
}
fn accepted() -> JsonResponse {
    let mut r = JsonResponse::new(202, String::new());
    r.headers.remove("content-type");
    r.headers.remove("etag");
    r
}
fn failure(status: u16, id: &Value, code: i32, message: &str, data: Option<Value>) -> JsonResponse {
    let mut e = json!({"code":code,"message":message});
    if let Some(d) = data {
        e["data"] = d;
    }
    JsonResponse::new(
        status,
        stringify(&json!({"jsonrpc":"2.0","id":id,"error":e})),
    )
}

// Не копируем всё дерево inputSchema в промежуточный JSON на каждый tools/list.
#[derive(Serialize)]
struct Envelope<'a, T> {
    jsonrpc: &'static str,
    id: &'a Value,
    result: T,
}

#[derive(Serialize)]
struct ToolList<'a> {
    tools: Vec<&'a Value>,
    #[serde(rename = "resultType", skip_serializing_if = "Option::is_none")]
    result_type: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    _meta: Option<Value>,
}

pub(super) async fn handle(ctx: &Context<'_>, body: Input) -> JsonResponse {
    let invalid = |code, text| failure(400, &Value::Null, code, text, None);
    let mut b = match body {
        Input::Invalid => return invalid(-32700, "Тело запроса — не JSON"),
        Input::Large => return failure(413, &Value::Null, -32600, "Запрос больше 1 МБ", None),
        Input::Json(Value::Array(_)) => return invalid(-32600, "Пакеты не поддерживаются"),
        Input::Json(v) => v,
    };
    if b.get("method").is_none() && (b.get("result").is_some() || b.get("error").is_some()) {
        return accepted();
    }
    // У долгого вызова не держим вторую копию arguments вместе с исходным сообщением.
    let mut params = b.as_object_mut().and_then(|o| o.remove("params"));
    let id = b
        .get("id")
        .filter(|v| v.is_number() || v.is_string())
        .unwrap_or(&Value::Null);
    let bad = |status, code, text: &str| failure(status, id, code, text, None);
    let Some(method) = b["method"].as_str().filter(|_| b["jsonrpc"] == "2.0") else {
        return bad(400, -32600, "Нужен запрос JSON-RPC 2.0 с полем method");
    };
    if b.get("id").is_none() {
        return accepted();
    }
    if id.is_null() {
        return invalid(-32600, "id запроса — строка или число");
    }
    if params.as_ref().is_some_and(|p| !p.is_object()) {
        return bad(400, -32602, "params: нужен объект");
    }
    let p = params.get_or_insert(Value::Null);
    let legacy = |v: &Value| v.as_str().is_some_and(|s| VERSIONS[1..].contains(&s));
    let version = p["_meta"]
        .get(VERSION)
        .filter(|v| method != "initialize" && !legacy(v));
    let modern = version.is_some();
    if let Some(v) = version {
        if v != VERSIONS[0] {
            let text = query::js_string(v);
            return failure(
                400,
                id,
                -32022,
                &format!("Версия протокола {text} не поддерживается"),
                Some(json!({"supported":VERSIONS,"requested":v})),
            );
        }
        for (name, want) in [
            ("MCP-Protocol-Version", v.as_str()),
            ("Mcp-Method", Some(method)),
            ("Mcp-Name", p["name"].as_str()),
        ] {
            if name == "Mcp-Name" && method != "tools/call" {
                continue;
            }
            let Some(got) = header(ctx.headers, name) else {
                return bad(400, -32020, &format!("Нет заголовка {name}"));
            };
            let got = if name == "Mcp-Name" { decode(got) } else { got };
            if Some(got.as_str()) != want {
                return bad(
                    400,
                    -32020,
                    &format!("Заголовок {name} не совпадает с телом запроса"),
                );
            }
        }
        if !p["_meta"][CAPS].is_object() {
            return bad(400, -32602, &format!("Нужно поле _meta[\"{CAPS}\"]"));
        }
    } else if method != "initialize"
        && let Some(v) = header(ctx.headers, "mcp-protocol-version")
        && !VERSIONS[1..].contains(&v.as_str())
    {
        return failure(
            400,
            id,
            -32600,
            &format!("Версия протокола {v} не поддерживается"),
            Some(json!({"supported":VERSIONS})),
        );
    }
    let info = &ctx.catalog.info;
    let mut result = match method {
        "initialize" => {
            let version = p
                .get("protocolVersion")
                .filter(|v| legacy(v))
                .and_then(Value::as_str)
                .unwrap_or(VERSIONS[1]);
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": info,
                "instructions": ctx.view.instructions,
            })
        }
        "server/discover" if modern => {
            json!({"supportedVersions":VERSIONS,"capabilities":{"tools":{}},"instructions":ctx.view.instructions})
        }
        "ping" => json!({}),
        "tools/list" => {
            let tools = ctx
                .catalog
                .tools
                .iter()
                .zip(&ctx.view.allowed)
                .filter_map(|(t, allowed)| allowed.then_some(&t.schema))
                .collect();
            return crm_core::ok(Envelope {
                jsonrpc: "2.0",
                id,
                result: ToolList {
                    tools,
                    result_type: modern.then_some("complete"),
                    _meta: modern.then(|| json!({(SERVER):info})),
                },
            });
        }
        "tools/call" => {
            let Some(name) = p["name"].as_str().filter(|n| !n.is_empty()) else {
                return bad(200, -32602, "Нужно имя инструмента");
            };
            let name = name.to_owned();
            let args = match p
                .as_object_mut()
                .and_then(|o| o.remove("arguments"))
                .unwrap_or_default()
            {
                Value::Null => json!({}),
                v if v.is_object() => v,
                _ => return bad(200, -32602, "arguments: нужен объект"),
            };
            let out = if let Some(_slot) = ctx.calls.enter(ctx.view.user) {
                let Some(tool) = ctx.catalog.tools.iter().find(|t| t.name() == name) else {
                    return bad(200, -32602, &format!("Нет инструмента {name}"));
                };
                tools::run(&io::Io::new(ctx, tool), args).await
            } else {
                Err("Подождите: агент уже выполняет 3 запроса".into())
            };
            let (text, is_error) = match out {
                Ok(v) => (stringify(if v.is_null() { &EMPTY } else { &v }), false),
                Err(e) => (format!("Ошибка: {e}"), true),
            };
            json!({"content":[{"type":"text","text":text}],"isError":is_error})
        }
        _ => {
            return bad(
                if modern { 404 } else { 200 },
                -32601,
                &format!("Метод {method} не поддерживается"),
            );
        }
    };
    if modern {
        result["resultType"] = json!("complete");
        result["_meta"] = json!({(SERVER):info});
    }
    crm_core::ok(Envelope {
        jsonrpc: "2.0",
        id,
        result,
    })
}
static EMPTY: std::sync::LazyLock<Value> =
    std::sync::LazyLock::new(|| json!({"_embedded":{},"empty":true}));

#[test]
fn encoded_name_and_duplicate_headers() {
    let name = "сделки";
    assert_eq!(
        decode(format!("=?base64?{}?=", HEADER_BASE64.encode(name))),
        name
    );
    for value in ["=?base64?x?=", "=?base64?/w==?=", "raw"] {
        assert_eq!(decode(value.into()), value);
    }
    let mut h = HeaderMap::new();
    h.append("mcp-method", "ping".parse().unwrap());
    h.append("mcp-method", "other".parse().unwrap());
    assert_eq!(header(&h, "Mcp-Method").as_deref(), Some("ping, other"));
}

#[test]
fn headers_like_node() {
    for (args, expected) in crate::node_answers::of("decodeHeaderValue") {
        assert_eq!(decode(args[0].as_str().unwrap().into()), expected);
    }
}
