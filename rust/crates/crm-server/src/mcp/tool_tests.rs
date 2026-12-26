//! Инструменты MCP без базы: какие запросы уходят в CRM и что агент получает в
//! ответ. Ответы CRM подставляет тест. Снимок запросов — tests/mcp-tools.json,
//! права и сами маршруты проверяют tests/mcp-route.test.js и mcp-tools.test.js.
use super::{io::Io, *};
use crate::native::contention::Fixture;
use axum::{http::header, response::Response};
use futures_util::FutureExt;
use std::sync::Arc;
use tokio::time::Duration;

const EMPTY: &str = r#"{"_embedded":{},"_links":{}}"#;
const BUSY: &str = "Подождите: CRM уже собирает много данных, попробуйте через минуту";
const KEY: &str = "Bearer tcrm_test";

// Ответ CRM: статус, тело, сколько молчать и Retry-After.
struct Reply(u16, String, u64, Option<&'static str>);
fn say(status: u16, text: impl Into<String>) -> Reply {
    Reply(status, text.into(), 0, None)
}
// Страница сделок, за которой есть следующая.
fn page(n: usize) -> Reply {
    say(
        200,
        json!({"_embedded": {"leads": [{"id": n}]}, "_links": {"next": {"href": "x"}}}).to_string(),
    )
}

struct Stand {
    front: Front,
    calls: Calls,
    headers: HeaderMap,
    _files: Fixture,
}

impl Stand {
    // Часы останавливаем после открытия базы: её потоки ждут по-настоящему.
    async fn new(name: &str) -> Self {
        let files = Fixture::new(name).await;
        tokio::time::pause();
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, KEY.parse().unwrap());
        headers.insert(header::COOKIE, "session=other".parse().unwrap());
        Self {
            front: Front::new(crate::front::Access::Direct, files.native.clone()),
            calls: Calls::default(),
            headers,
            _files: files,
        }
    }

    // Вызов инструмента: ответ и запросы [метод, путь, параметры, тело].
    async fn ask(
        &self,
        name: &str,
        args: Value,
        answer: impl Fn(usize) -> Reply + Send + Sync + 'static,
    ) -> (Result<Value>, Vec<Value>) {
        self.with(name, answer, async |io| tools::run(io, args).await)
            .await
    }

    async fn with(
        &self,
        name: &str,
        answer: impl Fn(usize) -> Reply + Send + Sync + 'static,
        run: impl AsyncFnOnce(&Io<'_>) -> Result<Value>,
    ) -> (Result<Value>, Vec<Value>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let ctx = Context {
            reserved: false,
            paid: 0,
            front: &self.front,
            headers: &self.headers,
            ip: "127.0.0.1".into(),
            catalog: catalog(),
            calls: &self.calls,
            view: catalog::View {
                user: 1,
                allowed: vec![],
                instructions: String::new(),
            },
        };
        let tool = catalog().tools.iter().find(|t| t.name() == name).unwrap();
        let mut io = Io::new(&ctx, tool);
        let (log, answer) = (seen.clone(), Arc::new(answer));
        io.stub = Some(Box::new(move |req| {
            let (log, answer) = (log.clone(), answer.clone());
            async move {
                // Внутрь идёт только ключ: кука запроса сменила бы сотрудника.
                assert_eq!(req.headers()[header::AUTHORIZATION], KEY);
                assert!(!req.headers().contains_key(header::COOKIE));
                let (head, body) = req.into_parts();
                let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                let pairs: Vec<_> =
                    url::form_urlencoded::parse(head.uri.query().unwrap_or_default().as_bytes())
                        .into_owned()
                        .collect();
                let n = {
                    let mut log = log.lock().unwrap();
                    log.push(json!([
                        head.method.as_str(),
                        head.uri.path(),
                        pairs,
                        serde_json::from_slice::<Value>(&body).unwrap_or_default(),
                    ]));
                    log.len()
                };
                let Reply(status, text, silence, retry) = answer(n);
                tokio::time::sleep(Duration::from_secs(silence)).await;
                let mut out = Response::builder().status(status);
                if let Some(seconds) = retry {
                    out = out.header(header::RETRY_AFTER, seconds);
                }
                out.body(Body::from(text)).unwrap()
            }
            .boxed()
        }));
        let out = run(&io).await;
        let requests = std::mem::take(&mut *seen.lock().unwrap());
        (out, requests)
    }
}

#[tokio::test]
async fn requests_match_snapshot() {
    let s = Stand::new("mcp-snapshot").await;
    let snapshot: Value =
        serde_json::from_str(include_str!("../../../../../tests/mcp-tools.json")).unwrap();
    let calls = snapshot["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 50);
    for call in calls {
        let name = call["tool"].as_str().unwrap();
        let (out, requests) = s.ask(name, call["args"].clone(), |_| say(200, EMPTY)).await;
        assert!(out.is_ok(), "{name} {}: {out:?}", call["args"]);
        assert_eq!(json!(requests), call["requests"], "{name} {}", call["args"]);
    }
}

#[tokio::test]
async fn bad_arguments_send_nothing() {
    let s = Stand::new("mcp-arguments").await;
    let entity = "entity: одно из leads, contacts, companies";
    let too_big = "lead_id: нужно целое число";
    for (name, args, message) in [
        (
            "list_leads",
            json!({"created_from": "вчера"}),
            "не понял дату: вчера",
        ),
        (
            "move_lead_stage",
            json!({"status_id": 3}),
            "lead_id: нужен номер записи",
        ),
        (
            "move_lead_stage",
            json!({"lead_id": 5, "status_id": true}),
            "status_id: нужен номер записи",
        ),
        (
            "add_task",
            json!({"text": "  ", "complete_till": "2026-12-01"}),
            "text: нужен текст задачи",
        ),
        (
            "add_task",
            json!({"text": "Позвонить"}),
            "complete_till: нужен срок задачи",
        ),
        (
            "add_task",
            json!({"text": "Позвонить", "complete_till": "2026-12-01", "lead_id": -1}),
            "lead_id: нужен номер записи",
        ),
        (
            "add_note",
            json!({"lead_id": 5, "text": ""}),
            "text: нужен текст примечания",
        ),
        (
            "complete_task",
            json!({"task_id": "7"}),
            "task_id: нужен номер записи",
        ),
        ("get_pipeline", json!({}), "pipeline_id: нужно значение"),
        ("get_lead", json!({"lead_id": "abc"}), too_big),
        ("search", json!({}), "query: нужно значение"),
        // Номер — точное целое: 1e300 не уходит в путь как «1e+300».
        ("get_lead", json!({"lead_id": 1e300}), too_big),
        (
            "get_lead",
            json!({"lead_id": 9_007_199_254_740_992_i64}),
            too_big,
        ),
        (
            "get_lead",
            json!({"lead_id": "99999999999999999999"}),
            too_big,
        ),
        (
            "get_pipeline",
            json!({"pipeline_id": -1e20}),
            "pipeline_id: нужно целое число",
        ),
        (
            "aggregate",
            json!({"entity": "leads", "tz_offset": 1e21}),
            "tz_offset: нужно целое число",
        ),
        // Значение не из перечня схемы в путь запроса не попадает.
        ("list_notes", json!({"entity": "users"}), entity),
        ("list_notes", json!({"entity": "leads/../users"}), entity),
        ("list_notes", json!({"entity": "leads/1/notes?x="}), entity),
        ("list_notes", json!({"entity": "leads%2F1"}), entity),
        ("list_tags", json!({"entity": ["leads"]}), entity),
        ("list_custom_fields", json!({"entity": "tasks"}), entity),
        (
            "list_events",
            json!({"entity": "contact"}),
            "entity: одно из lead",
        ),
        (
            "aggregate",
            json!({"entity": "users"}),
            "entity: одно из leads, tasks, contacts, companies, unsorted",
        ),
        (
            "list_communications",
            json!({"lead_id": 1, "unsorted_id": 2}),
            "Укажите что-то одно: lead_id, contact_id или unsorted_id",
        ),
        (
            "list_communications",
            json!({"kind": "call"}),
            "Укажите lead_id, contact_id, unsorted_id или date_from",
        ),
        ("list_communications", json!({"lead_id": "x"}), too_big),
    ] {
        let (out, requests) = s.ask(name, args.clone(), |_| say(200, EMPTY)).await;
        assert_eq!(out, Err(message.to_owned()), "{name} {args}");
        assert!(requests.is_empty(), "{name} {args}");
    }
    for (name, args) in [
        ("get_lead", json!({"lead_id": 9_007_199_254_740_991_i64})),
        ("get_lead", json!({"lead_id": "12"})),
        // Дробное усекается.
        ("get_pipeline", json!({"pipeline_id": 3.7})),
        ("list_notes", json!({"entity": null})),
        ("list_notes", json!({})),
        ("list_tags", json!({"entity": "companies"})),
    ] {
        let (out, _) = s.ask(name, args.clone(), |_| say(200, EMPTY)).await;
        assert!(out.is_ok(), "{name} {args}: {out:?}");
    }
}

#[tokio::test]
async fn communications_filter() {
    let s = Stand::new("mcp-communications").await;
    for (args, pairs) in [
        (json!({"lead_id": 5}), json!([["filter[lead_id]", "5"]])),
        (
            json!({"contact_id": "7", "kind": "call", "before_id": 120, "cursor": "c1.x2", "limit": 20}),
            json!([
                ["filter[contact_id]", "7"],
                ["filter[kind]", "call"],
                ["before_id", "120"],
                ["cursor", "c1.x2"],
                ["limit", "20"]
            ]),
        ),
        (
            json!({"unsorted_id": 3}),
            json!([["filter[unsorted_id]", "3"]]),
        ),
        (
            json!({"date_from": "2026-12-01", "date_to": 1_796_158_800}),
            json!([
                ["filter[created_at][from]", "1796072400"],
                ["filter[created_at][to]", "1796158800"]
            ]),
        ),
    ] {
        let (out, requests) = s
            .ask("list_communications", args, |_| say(200, EMPTY))
            .await;
        assert!(out.is_ok(), "{out:?}");
        assert_eq!(
            json!(requests),
            json!([["GET", "/api/v4/today/communications", pairs, null]])
        );
    }
}

#[tokio::test]
async fn answers_become_text() {
    let s = Stand::new("mcp-answers").await;
    let deny = r#"{"error":"Нет прав на это действие"}"#;
    let long = "ы".repeat(400);
    let cut = format!("today CRM ответила 503: {}", "ы".repeat(150));
    let note = json!({"lead_id": 5, "text": "x"});
    let task = json!({"text": "x", "complete_till": 1});
    for (name, args, status, body, message) in [
        (
            "get_lead",
            json!({"lead_id": 5}),
            404,
            r#"{"error":"Не найдено"}"#,
            r#"today CRM ответила 404: {"error":"Не найдено"}"#,
        ),
        (
            "add_note",
            note,
            403,
            deny,
            "Нет прав: Нет прав на это действие",
        ),
        (
            "complete_task",
            json!({"task_id": 7}),
            404,
            deny,
            "Не найдено или нет доступа",
        ),
        (
            "move_lead_stage",
            json!({"lead_id": 5, "status_id": 2}),
            401,
            r#"{"error":"Ключ отозван"}"#,
            "Ключ не действует: Ключ отозван",
        ),
        (
            "add_task",
            task.clone(),
            500,
            "сбой",
            "today CRM ответила 500: сбой",
        ),
        // Тело ошибки — до 300 байт.
        ("list_users", json!({}), 503, long.as_str(), cut.as_str()),
        (
            "list_communications",
            json!({"lead_id": 5}),
            404,
            r#"{"error":"Сделка не найдена"}"#,
            "Не найдено или нет доступа",
        ),
        (
            "list_communications",
            json!({"lead_id": 5}),
            403,
            r#"{"error":"Нет прав"}"#,
            r#"today CRM ответила 403: {"error":"Нет прав"}"#,
        ),
    ] {
        let body = body.to_owned();
        let (out, requests) = s.ask(name, args, move |_| say(status, body.clone())).await;
        assert_eq!(out, Err(message.to_owned()), "{name}");
        assert_eq!(requests.len(), 1, "{name}");
    }
    // Пустой ответ протокол заменит на {"_embedded":{},"empty":true}.
    let (out, _) = s
        .ask("complete_task", json!({"task_id": 7}), |_| say(204, ""))
        .await;
    assert_eq!(out, Ok(Value::Null));
    // Запись отдаёт ответ маршрута как есть.
    let (out, _) = s.ask("add_task", task, |_| say(201, r#"{"id":42}"#)).await;
    assert_eq!(out, Ok(json!({"id": 42})));
}

#[tokio::test]
async fn pages_are_collected_up_to_limits() {
    let s = Stand::new("mcp-pages").await;
    let all = || json!({"all_pages": true});
    let (out, requests) = s.ask("list_leads", all(), page).await;
    let data = out.unwrap();
    assert_eq!(requests.len(), 200);
    assert_eq!(requests[0][2], json!([["page", "1"]]));
    assert_eq!(requests[199][2], json!([["page", "200"]]));
    assert_eq!(data["_total_items"], 200);
    assert_eq!(data["_embedded"]["leads"].as_array().unwrap().len(), 200);
    assert_eq!(data["_truncated"], true);
    assert_eq!(
        data["_note"],
        "забрано 200 страниц, записей больше: сузьте фильтр или считайте через aggregate"
    );
    // Без next — одна страница и без _truncated; у тегов свой предел страницы.
    let (out, requests) = s
        .ask("list_tags", json!({}), |_| {
            say(
                200,
                r#"{"_embedded":{"tags":[{"name":"vip"}]},"_links":{}}"#,
            )
        })
        .await;
    assert_eq!(
        out,
        Ok(json!({"_total_items": 1, "_embedded": {"tags": [{"name": "vip"}]}}))
    );
    assert_eq!(requests[0][2], json!([["limit", "250"], ["page", "1"]]));
    // Страница, на которой ответ перешёл 4 МБ, не входит.
    let (out, requests) = s
        .ask("list_leads", all(), |n| {
            let row = json!({"id": n, "name": "я".repeat(500_000)});
            say(
                200,
                json!({"_embedded": {"leads": [row]}, "_links": {"next": {}}}).to_string(),
            )
        })
        .await;
    let data = out.unwrap();
    assert_eq!((requests.len(), &data["_total_items"]), (5, &json!(4)));
    assert_eq!(data["_truncated"], true);
    let note = data["_note"].as_str().unwrap();
    assert!(note.contains("4 МБ"), "{note}");
    assert!(
        note.contains("сузьте фильтр или считайте через aggregate"),
        "{note}"
    );
    assert!(stringify(&data).len() <= 4 * 1024 * 1024 + 1024);
    // Ключ отозвали посреди сбора: собранное не отдаём.
    let (out, requests) = s
        .ask("list_leads", all(), |n| match n {
            1 => page(1),
            _ => say(401, r#"{"error":"Нужен действующий ключ API"}"#),
        })
        .await;
    assert_eq!(
        out,
        Err(r#"today CRM ответила 401: {"error":"Нужен действующий ключ API"}"#.into())
    );
    assert_eq!(requests.len(), 2);
}

#[tokio::test]
async fn time_limits() {
    let s = Stand::new("mcp-time").await;
    let all = || json!({"all_pages": true});
    let slow = |n, seconds| {
        let Reply(status, text, ..) = page(n);
        Reply(status, text, seconds, None)
    };
    let collected = |out: Result<Value>| {
        let data = out.unwrap();
        assert_eq!(data["_truncated"], true);
        assert_eq!(data["_total_items"], 2);
        assert_eq!(data["_embedded"]["leads"], json!([{"id": 1}, {"id": 2}]));
        data["_note"].as_str().unwrap().to_owned()
    };
    // 50 секунд на страницу: на третьей выходят общие 120.
    let (out, _) = s.ask("list_leads", all(), move |n| slow(n, 50)).await;
    let note = collected(out);
    assert!(note.contains("время вызова вышло"), "{note}");
    // Третья страница молчит дольше своих 60 секунд, общий срок ещё не вышел.
    let (out, _) = s
        .ask("list_leads", all(), move |n| {
            slow(n, if n == 3 { 300 } else { 0 })
        })
        .await;
    let note = collected(out);
    assert!(note.contains("страница 3 не ответила за 60 с"), "{note}");
    assert!(!note.contains("время вызова вышло"), "{note}");
    // До первой страницы отдавать нечего.
    let (out, _) = s.ask("list_leads", all(), move |n| slow(n, 300)).await;
    assert_eq!(out, Err("CRM не ответила на запрос за 60 секунд".into()));
    // CRM занята: повторы по Retry-After обрывает общий срок.
    let started = tokio::time::Instant::now();
    let (out, requests) = s
        .ask("get_lead", json!({"lead_id": 1}), |_| {
            Reply(429, "{}".into(), 0, Some("30"))
        })
        .await;
    assert_eq!(out, Err("Запрос занял слишком много времени".into()));
    assert_eq!(started.elapsed().as_secs(), 120);
    assert_eq!(requests.len(), 4);
    // Освободилась — повтор отправляет то же тело.
    let (out, requests) = s
        .ask(
            "add_note",
            json!({"lead_id": 5, "text": "x"}),
            |n| match n {
                1 => Reply(503, "{}".into(), 0, Some("1")),
                _ => say(201, r#"{"id":1}"#),
            },
        )
        .await;
    assert_eq!(out, Ok(json!({"id": 1})));
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0], requests[1]);
}

#[tokio::test]
async fn inner_requests_stay_inside_the_tool() {
    let s = Stand::new("mcp-inside").await;
    for (method, path) in [
        ("GET", "/api/mcp"),
        ("GET", "/api/mcp/"),
        ("GET", "/api/mcp?x=1"),
        ("GET", "/api/v4/../mcp"),
        ("GET", "/api/v4/%2e%2e/mcp"),
        ("GET", "/api/v4/./leads"),
        ("GET", "/index.html"),
        ("GET", "http://example.com/api/v4/leads"),
        ("GET", "//example.com/api/v4/leads"),
        ("DELETE", "/api/v4/leads"),
        ("GET", "/api/me"),
    ] {
        let (out, requests) = s
            .with(
                "list_leads",
                |_| say(200, EMPTY),
                async |io| io.call(method, path, None).await,
            )
            .await;
        assert!(out.is_err(), "{method} {path}");
        assert!(requests.is_empty(), "{method} {path}");
    }
    // Сбой соединения: агенту — без адреса и подробностей.
    let (out, _) = s
        .ask("get_lead", json!({"lead_id": 1}), |_| {
            say(502, "connect ECONNREFUSED 127.0.0.1:3001")
        })
        .await;
    assert_eq!(out, Err("CRM не ответила, попробуйте ещё раз".into()));
}

// Страницы лежат в памяти сервера: сборов разом на всю CRM не больше четырёх.
#[tokio::test]
async fn four_collections_at_once() {
    let s = Stand::new("mcp-collections").await;
    let all = || json!({"all_pages": true});
    let held: Vec<_> = (0..4).map(|_| s.calls.enter(0).unwrap()).collect();
    for (name, args) in [
        ("list_leads", all()),
        ("list_tasks", all()),
        // У этих двух all_pages включён сам.
        ("list_users", json!({})),
        ("list_tags", json!({})),
    ] {
        let (out, requests) = s.ask(name, args, |_| say(200, EMPTY)).await;
        assert_eq!(out, Err(BUSY.into()), "{name}");
        assert!(requests.is_empty(), "{name}");
    }
    let (out, _) = s
        .ask("list_leads", json!({"limit": 5}), |_| say(200, EMPTY))
        .await;
    assert!(out.is_ok(), "одна страница места не занимает");
    drop(held);
    // Место свободно после ответа, отказа, срока и ухода клиента.
    let free = || s.calls.0.lock().unwrap().is_empty();
    let (out, _) = s.ask("list_leads", all(), |_| say(200, EMPTY)).await;
    assert!(out.is_ok() && free());
    let (out, _) = s.ask("list_leads", all(), |_| say(401, "{}")).await;
    assert!(out.is_err() && free());
    let silent = || Reply(200, EMPTY.into(), 300, None);
    let (out, _) = s.ask("list_leads", all(), move |_| silent()).await;
    assert!(out.is_err() && free());
    {
        let mut call = std::pin::pin!(s.ask("list_leads", all(), move |_| silent()));
        let early = tokio::time::timeout(Duration::from_secs(1), call.as_mut()).await;
        assert!(early.is_err() && !free());
    }
    // pin! держит вызов до конца блока: клиент ушёл — будущее снято.
    assert!(free());
}
