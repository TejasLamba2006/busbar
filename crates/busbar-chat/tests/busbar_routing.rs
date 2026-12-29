//! Busbar routing ported into the chat layer: bare-model failover, `maxConcurrent`, parking
//! rules and the native web search / fetch redirect.

mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Fixture, Reply, call, chat, fixture, spawn_mock};
use busbar_db::repo::CreateApiKeyParams;
use serde_json::{Value, json};
use tower::ServiceExt;

fn limited() -> Reply {
    Reply::json(429, r#"{"error":{"message":"rate limited","type":"rate_limit_error"}}"#)
}

/// `gpt-4o` is listed by both `openai` and `sumopod`.
#[tokio::test]
async fn a_bare_model_fails_over_to_every_provider_that_lists_it() {
    let primary = spawn_mock(|_, _| limited()).await;
    let spare = spawn_mock(|_, _| Reply::ok("from sumopod")).await;
    let f = fixture();
    f.upstream_conn("openai", "bare-openai", 0, &primary.url);
    f.upstream_conn("sumopod", "bare-sumopod", 0, &spare.url);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("gpt-4o")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("from sumopod"), "{body}");
    assert_eq!((primary.hits(), spare.hits()), (1, 1));
}

#[tokio::test]
async fn bare_failover_never_reaches_a_provider_the_key_does_not_list() {
    let primary = spawn_mock(|_, _| limited()).await;
    let spare = spawn_mock(|_, _| Reply::ok("must not be reached")).await;
    let f = fixture();
    f.upstream_conn("openai", "keyed-openai", 0, &primary.url);
    f.upstream_conn("sumopod", "keyed-sumopod", 0, &spare.url);
    f.repo
        .create_api_key(CreateApiKeyParams {
            id: "1".into(),
            key: "test-api-key".into(),
            name: None,
            machine_id: None,
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("key");
    let mut key = f.repo.get_api_key_by_id("1").expect("read").expect("row");
    key.extra.insert("accessRestricted".into(), json!(1));
    key.extra.insert("accessAllow".into(), json!(r#"["openai/gpt-4o"]"#));
    let app = f.app().layer(axum::Extension(busbar_auth::AuthenticatedApiKey(key)));
    let (status, _, body) = call(&app, "/chat/completions", &chat("gpt-4o")).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(spare.hits(), 0);
}

fn streamed() -> Reply {
    Reply::json(
        200,
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n",
    )
    .header("content-type", "text/event-stream")
}

fn capped(f: &Fixture, id: &str, priority: i64, url: &str) {
    let data = json!({"apiKey":"sk-x","baseUrl":url,"allowPrivateNetworking":true,
        "providerSpecificData":{"maxConcurrent":1}});
    f.insert_conn("deepseek", id, priority, &data.to_string());
}

async fn open_stream(app: &axum::Router) -> axum::response::Response {
    let mut body = chat("deepseek/deepseek-chat");
    body["stream"] = json!(true);
    app.clone()
        .oneshot(
            Request::post("/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("route")
}

#[tokio::test]
async fn a_full_account_is_passed_over_until_its_stream_ends() {
    let first = spawn_mock(|_, _| streamed()).await;
    let second = spawn_mock(|_, _| streamed()).await;
    let f = fixture();
    capped(&f, "cap-first", 1, &first.url);
    capped(&f, "cap-second", 2, &second.url);
    let app = f.app();
    // The client still holds the first answer: its account is at its cap.
    let held = open_stream(&app).await;
    let next = open_stream(&app).await;
    assert_eq!((first.hits(), second.hits()), (1, 1));
    // Both full: the third waits for whichever gets free first.
    let mut third = tokio::spawn(async move { (open_stream(&app).await, app) });
    let early = tokio::time::timeout(std::time::Duration::from_millis(200), &mut third).await;
    assert!(early.is_err(), "went over the limit");
    // A finished stream frees the place.
    axum::body::to_bytes(next.into_body(), 1 << 20).await.expect("drain");
    let (third, app) = third.await.expect("third");
    assert_eq!(third.status(), StatusCode::OK);
    assert_eq!((first.hits(), second.hits()), (1, 2));
    // So does a client that leaves.
    drop(held);
    let again = open_stream(&app).await;
    assert_eq!(again.status(), StatusCode::OK);
    assert_eq!(first.hits(), 2, "priority account is used again once free");
}

#[tokio::test]
async fn a_single_account_keeps_its_limit_and_a_full_queue_answers_429() {
    let upstream = spawn_mock(|_, _| streamed()).await;
    let f = fixture();
    capped(&f, "cap-only", 1, &upstream.url);
    let app = f.app();
    let held = open_stream(&app).await;
    let waiting: Vec<_> = (0..busbar_chat::account_limit::MAX_WAITING)
        .map(|_| {
            let app = app.clone();
            tokio::spawn(async move {
                let response = open_stream(&app).await;
                let status = response.status();
                axum::body::to_bytes(response.into_body(), 1 << 20).await.expect("drain");
                status
            })
        })
        .collect();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(upstream.hits(), 1, "the limit of one was not kept");

    let (status, headers, body) = call(&app, "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert!(headers.contains_key("retry-after"), "{headers:?}");
    assert!(body.contains("limit of concurrent requests"), "{body}");
    let data = f.connection_data("cap-only");
    assert!(!data.contains("rateLimitedUntil") && !data.contains("lastError"), "cooled down: {data}");

    drop(held);
    for request in waiting {
        assert_eq!(request.await.expect("waiting"), StatusCode::OK);
    }
    assert_eq!(upstream.hits(), 1 + busbar_chat::account_limit::MAX_WAITING);
}

#[tokio::test]
async fn a_combo_goes_to_its_next_member_instead_of_waiting() {
    let full = spawn_mock(|_, _| streamed()).await;
    let spare = spawn_mock(|_, _| Reply::ok("spare")).await;
    let f = fixture();
    capped(&f, "cap-combo", 1, &full.url);
    f.upstream_conn("openai", "combo-spare", 1, &spare.url);
    f.repo
        .create_combo("cap-mix", "cap-mix", None, r#"["deepseek/deepseek-chat","openai/gpt-4o"]"#, "", "fallback")
        .expect("combo");
    let app = f.app();
    let _held = open_stream(&app).await;
    let mixed = chat("cap-mix");
    let request = call(&app, "/chat/completions", &mixed);
    let (status, _, body) = tokio::time::timeout(std::time::Duration::from_secs(5), request).await.expect("waited");
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((full.hits(), spare.hits()), (1, 1));
}

#[tokio::test]
async fn an_empty_turn_parks_nothing_and_a_404_parks_only_the_model() {
    let empty = spawn_mock(|_, _| {
        Reply::json(200, "data: [DONE]\n\n").header("content-type", "text/event-stream")
    })
    .await;
    let serving = spawn_mock(|_, _| streamed()).await;
    let f = fixture();
    f.upstream_conn("deepseek", "park-empty", 1, &empty.url);
    f.upstream_conn("deepseek", "park-serving", 2, &serving.url);
    let response = open_stream(&f.app()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(serving.hits(), 1);
    let data = f.connection_data("park-empty");
    assert!(!data.contains("modelLock_") && !data.contains("rateLimitedUntil"), "{data}");

    let gone = spawn_mock(|_, _| Reply::json(404, r#"{"error":{"message":"no such model"}}"#)).await;
    let serving = spawn_mock(|_, _| Reply::ok("served")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "park-gone", 1, &gone.url);
    f.upstream_conn("deepseek", "park-next", 2, &serving.url);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let data = f.connection_data("park-gone");
    assert!(data.contains("modelLock_deepseek-chat"), "{data}");
    assert!(!data.contains("rateLimitedUntil"), "{data}");
}

#[tokio::test]
async fn a_groq_token_limit_413_moves_to_the_next_account() {
    let limited = spawn_mock(|_, _| {
        Reply::json(413, r#"{"error":{"message":"Request too large","code":"rate_limit_exceeded"}}"#)
    })
    .await;
    let serving = spawn_mock(|_, _| Reply::ok("served")).await;
    let f = fixture();
    f.upstream_conn("groq", "tpm-full", 1, &limited.url);
    f.upstream_conn("groq", "tpm-free", 2, &serving.url);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("groq/llama-3.3-70b-versatile")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(serving.hits(), 1);
}

#[derive(Default)]
struct Web {
    calls: parking_lot::Mutex<Vec<(String, Value)>>,
}

#[async_trait::async_trait]
impl busbar_executor::WebTools for Web {
    async fn search(&self, _: &str) -> Result<String, String> {
        Err("unused".into())
    }
    async fn fetch(&self, _: &str) -> Result<String, String> {
        Err("unused".into())
    }
    async fn call(&self, endpoint: &'static str, payload: Value) -> Result<String, String> {
        self.calls.lock().push((endpoint.to_owned(), payload));
        Ok(if endpoint == "/v1/search" {
            json!({"provider":"tavily","results":[{"title":"Rust","url":"https://rust-lang.org"}]})
        } else {
            json!({"title":"Doc","content":{"text":"page body"}})
        }
        .to_string())
    }
}

fn calling(name: &str, arguments: Value) -> Reply {
    Reply::json(200, &json!({"id":"c1","object":"chat.completion","created":1,"model":"m",
        "choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,
            "tool_calls":[{"id":"call_1","type":"function","function":{"name":name,"arguments":arguments.to_string()}}]}}],
        "usage":{"prompt_tokens":1,"completion_tokens":1}}).to_string())
}

// One test: the installed web lanes are process-wide.
#[tokio::test]
async fn native_web_tools_run_on_the_gateway_for_upstreams_without_them() {
    let web = Arc::new(Web::default());
    busbar_executor::set_web_tools(Some(web.clone()));
    let upstream = spawn_mock(|_, body| {
        let name = body
            .pointer("/tools/0/function/name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let arguments = if name == "busbar_web_fetch" {
            json!({"url":"https://example.com/doc"})
        } else {
            json!({"query":"rust"})
        };
        calling(name, arguments)
    })
    .await;
    let f = fixture();
    f.upstream_conn("deepseek", "web-openai", 1, &upstream.url);
    f.upstream_conn("openai", "web-chat", 1, &upstream.url);
    f.raw_settings(r#"{"webSearchFallbackProvider":"tavily","webFetchFallbackProvider":"jina-reader"}"#);
    let app = f.app();

    let search = json!({"model":"openai/gpt-4o","max_tokens":50,
        "messages":[{"role":"user","content":"find rust"}],
        "tools":[{"type":"web_search_20250305","name":"web_search"}]});
    let (status, _, body) = call(&app, "/messages", &search).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let reply: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(reply["content"][0]["type"], "server_tool_use", "{body}");
    assert_eq!(reply["content"][1]["type"], "web_search_tool_result", "{body}");
    assert_eq!(reply["content"][1]["content"][0]["url"], "https://rust-lang.org", "{body}");
    assert_eq!(reply["stop_reason"], "end_turn", "{body}");
    assert_eq!(reply["usage"]["server_tool_use"]["web_search_requests"], 1, "{body}");
    assert_eq!(web.calls.lock()[0].1["model"], "tavily/search");
    assert_eq!(upstream.bodies.lock()[0]["tools"][0]["function"]["name"], "busbar_web_search");

    let mut streaming = search.clone();
    streaming["stream"] = json!(true);
    let (status, headers, body) = call(&app, "/messages", &streaming).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(headers["content-type"].to_str().unwrap().starts_with("text/event-stream"), "{headers:?}");
    for expected in ["event: message_start", "web_search_tool_result", "event: message_stop"] {
        assert!(body.contains(expected), "{expected}: {body}");
    }
    assert_eq!(upstream.bodies.lock()[1]["stream"], false);

    let openai = json!({"model":"openai/gpt-4o","stream":true,
        "messages":[{"role":"user","content":"find rust"}],"tools":[{"type":"web_search"}]});
    let (status, _, body) = call(&app, "/chat/completions", &openai).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("tool_results") && body.ends_with("data: [DONE]\n\n"), "{body}");

    // Fetch runs for a URL the user gave, and for no other.
    let fetch = |said: &str| json!({"model":"openai/gpt-4o","max_tokens":50,
        "messages":[{"role":"user","content":said}],
        "tools":[{"type":"web_fetch_20250910","name":"web_fetch"}]});
    let before = web.calls.lock().len();
    let (_, _, body) = call(&app, "/messages", &fetch("read https://example.com/doc.")).await;
    assert!(body.contains("web_fetch_tool_result") && body.contains("page body"), "{body}");
    assert_eq!(web.calls.lock().len(), before + 1);
    let (_, _, body) = call(&app, "/messages", &fetch("read the doc")).await;
    assert!(body.contains("url_not_in_prior_context"), "{body}");
    assert_eq!(web.calls.lock().len(), before + 1);
    busbar_executor::set_web_tools(None);
}

#[tokio::test]
async fn a_plain_qualified_model_costs_one_settings_and_one_connection_read() {
    let upstream = spawn_mock(|_, _| Reply::ok("done")).await;
    let f = fixture();
    capped(&f, "reads-a", 1, &upstream.url);
    capped(&f, "reads-b", 2, &upstream.url);
    f.raw_settings(r#"{"webSearchFallbackProvider":"tavily","webSearchRouteModel":"openai/gpt-4o"}"#);
    let app = f.app();
    let read = |kind| f.db.reads(kind);
    let before = [
        read(busbar_db::ReadKind::SettingsRow),
        read(busbar_db::ReadKind::ProviderConnections),
        read(busbar_db::ReadKind::ProviderNodes),
    ];
    let (status, _, body) = call(&app, "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(read(busbar_db::ReadKind::SettingsRow) - before[0], 1);
    assert_eq!(read(busbar_db::ReadKind::ProviderConnections) - before[1], 1);
    assert_eq!(read(busbar_db::ReadKind::ProviderNodes) - before[2], 1);
}
