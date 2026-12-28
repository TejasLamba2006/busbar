//! Batch of ported Go tests.

use busbar_chat::lanes::codex;
use serde_json::{Value, json};

// go: internal/handlers/chat/codex_fast_test.go::TestApplyCodexFastMode_AccountRetryIsolation
#[test]
fn codex_fast_mode_keeps_request_bytes_and_retry_attempts_isolated() {
    let original = br#"{"messages":[{"content":"hi","role":"user"}],"model":"codex-model"}"#;
    let before = original.to_vec();
    let first = serde_json::from_slice::<Value>(original).expect("original body");
    let mut first = first.as_object().expect("object").clone();
    codex::apply_fast_mode(&mut first, "codex", None, false);
    assert_eq!(first, serde_json::from_slice::<Value>(original).unwrap().as_object().unwrap().clone());
    assert_eq!(original, before.as_slice());

    let mut second = serde_json::from_slice::<Value>(original)
        .expect("original body")
        .as_object()
        .expect("object")
        .clone();
    codex::apply_fast_mode(&mut second, "codex", None, true);
    assert_eq!(second.get("service_tier").and_then(Value::as_str), Some("priority"));
    assert_eq!(original, before.as_slice());

    let mut fallback = serde_json::from_slice::<Value>(original)
        .expect("original body")
        .as_object()
        .expect("object")
        .clone();
    codex::apply_fast_mode(&mut fallback, "openai", None, true);
    assert_eq!(fallback, serde_json::from_slice::<Value>(original).unwrap().as_object().unwrap().clone());
}

#[test]
fn claude_adaptive_thinking_updates_are_clamped() {
    let mut body = json!({"model":"claude-opus-5-5","thinking":{"type":"adaptive","display":"updates"},"messages":[{"role":"user","content":"hi"}]});
    let object = body.as_object_mut().expect("request object");
    assert!(busbar_executor::claude_messages::sanitize_claude_thinking(object));
    assert_eq!(body["thinking"]["display"], "summarized");
}

static CODEX_ROTATION_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static CODEX_QUOTA_ROTATION_TEST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
fn codex_reply() -> crate::common::Reply {
    crate::common::Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: concat!(
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\n",
            "event: response.completed\ndata: {\"type\":\"response.completed\"}\n\n",
            "data: [DONE]\n\n"
        ).into(),
        ..Default::default()
    }
}

// go: internal/handlers/chat/codex_enabled_models_test.go::TestHandleAccountFallback_CodexRotationSkipsIneligibleAccount
#[tokio::test]
async fn codex_rotation_only_sends_models_to_eligible_accounts() {
    use crate::common::{call, chat, fixture, spawn_mock};

    let _guard = CODEX_ROTATION_TEST.lock().await;
    let upstream = spawn_mock(|_, _| codex_reply()).await;
    let f = fixture();
    for (id, models, token) in [
        ("c01-ineligible-a", json!(["gpt-6-astra"]), "token-a"),
        ("c01-eligible-b", json!(["gpt-6-astra", "gpt-6-luna"]), "token-b"),
    ] {
        f.insert_conn(
            "codex",
            id,
            1,
            &json!({
                "apiKey": token,
                "baseUrl": upstream.url,
                "allowPrivateNetworking": true,
                "providerSpecificData": {"enabledModels": models}
            }).to_string(),
        );
    }
    f.raw_settings(r#"{"providerStrategies":{"codex":{"rotateStrategy":"round-robin"}}}"#);

    for _ in 0..2 {
        let (status, _, body) = call(&f.app(), "/chat/completions", &chat("codex/gpt-6-luna")).await;
        assert_eq!(status.as_u16(), 200, "{body}");
    }
    assert_eq!(upstream.hits(), 2);
    for headers in upstream.headers.lock().iter() {
        assert_eq!(headers.get("authorization").map(String::as_str), Some("Bearer token-b"));
    }
}

// go: internal/handlers/chat/codex_plan_order_test.go::TestCodexPlanOrderSettingsRoundTrip
#[test]
fn codex_plan_order_settings_round_trip_without_mutating_cached_values() {
    let f = crate::common::fixture();
    let settings = json!({"codexPlanOrderEnabled":true,"codexPlanOrderTiers":["pro","plus"]});
    f.repo
        .update_settings_raw(settings.as_object().expect("settings object"))
        .expect("save settings");

    let mut loaded = busbar_db::settings::get_settings(&f.db).expect("read settings");
    assert!(loaded.codex_plan_order_enabled);
    assert_eq!(loaded.codex_plan_order_tiers, ["pro", "plus"]);
    loaded.codex_plan_order_tiers[0] = "free".into();
    let again = busbar_db::settings::get_settings(&f.db).expect("read settings again");
    assert_eq!(again.codex_plan_order_tiers, ["pro", "plus"]);
}
// go: internal/handlers/chat/codex_quota_rotation_test.go::TestHandleAccountFallback_CodexRotationSkipsQuotaExhausted
#[tokio::test]
async fn codex_rotation_skips_quota_blocked_account() {
    use crate::common::{call, chat, fixture, spawn_mock};
    use busbar_chat::codex_quota_block::block_codex_connection_until;

    let _guard = CODEX_QUOTA_ROTATION_TEST.lock().await;
    let upstream = spawn_mock(|_, _| codex_reply()).await;
    let f = fixture();
    for (id, token) in [
        ("c01-quota-a", "token-a"),
        ("c01-quota-b", "token-b"),
        ("c01-quota-dead", "token-dead"),
    ] {
        f.insert_conn(
            "codex",
            id,
            1,
            &json!({"apiKey":token,"baseUrl":upstream.url,"allowPrivateNetworking":true}).to_string(),
        );
    }
    f.raw_settings(r#"{"providerStrategies":{"codex":{"rotateStrategy":"round-robin"}}}"#);
    block_codex_connection_until("c01-quota-dead", chrono::Utc::now() + chrono::Duration::hours(1));

    for _ in 0..3 {
        let (status, _, body) = call(&f.app(), "/chat/completions", &chat("codex/gpt-6-astra")).await;
        assert_eq!(status.as_u16(), 200, "{body}");
    }
    let headers = upstream.headers.lock();
    assert_eq!(headers.len(), 3);
    let tokens: Vec<_> = headers.iter().filter_map(|headers| headers.get("authorization").map(String::as_str)).collect();
    assert!(tokens.iter().all(|token| *token == "Bearer token-a" || *token == "Bearer token-b"), "{tokens:?}");
    assert_ne!(tokens[0], tokens[1], "live accounts must alternate");
    drop(headers);
}

/// An upstream that streams `first`, then (when `hold` is set) stays silent until the gateway drops it.
async fn streaming_upstream(first: &'static str, then: Option<&'static str>) -> String {
    let app = axum::Router::new().fallback(move || async move {
        let stream = async_stream::stream! {
            yield Ok::<bytes::Bytes, std::io::Error>(bytes::Bytes::from_static(first.as_bytes()));
            match then {
                Some(rest) => yield Ok(bytes::Bytes::from_static(rest.as_bytes())),
                None => std::future::pending::<()>().await,
            }
        };
        axum::response::Response::builder()
            .header(axum::http::header::CONTENT_TYPE, "text/event-stream")
            .body(axum::body::Body::from_stream(stream))
            .expect("upstream stream")
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("upstream") });
    url
}

async fn stream_request(app: &axum::Router) -> axum::response::Response {
    use tower::ServiceExt;
    app.clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/chat/completions")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({"model":"deepseek/deepseek-chat","stream":true,"messages":[{"role":"user","content":"hi"}]}).to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("route")
}

fn rows(f: &crate::common::Fixture, sql: &'static str) -> i64 {
    f.scalar_int(sql)
}

// go: internal/handlers/chat/cancel_partial_usage_test.go::TestClientCancelAfterPartialOutputRecordsOneCanceledRow
#[tokio::test]
async fn client_hang_up_after_partial_output_records_one_failed_row_and_no_spend() {
    use futures::StreamExt;
    let first = "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"deepseek-chat\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello\"},\"finish_reason\":null}],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7,\"total_tokens\":18}}\n\n";
    let url = streaming_upstream(first, None).await;
    let f = crate::common::fixture();
    f.upstream_conn("deepseek", "c01-cancel-partial", 1, &url);

    let response = stream_request(&f.app()).await;
    assert_eq!(response.status(), 200);
    let mut body = response.into_body().into_data_stream();
    let chunk = body.next().await.expect("first chunk").expect("chunk bytes");
    assert!(String::from_utf8_lossy(&chunk).contains("Hello"));
    // The client leaves before the terminal frame.
    drop(body);

    let count = "SELECT COUNT(*) FROM requestDetails WHERE connectionId = 'c01-cancel-partial'";
    for _ in 0..100 {
        if rows(&f, count) > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(rows(&f, count), 1, "requestDetails rows");
    let status = f.scalar_text("SELECT status FROM requestDetails WHERE connectionId = 'c01-cancel-partial'").expect("status");
    let data = f.scalar_text("SELECT CAST(data AS TEXT) FROM requestDetails WHERE connectionId = 'c01-cancel-partial'").expect("data");
    assert_eq!(status, "error", "requestDetails.status ({data})");
    assert!(data.contains(r#""status":499"#), "the row must agree with the 499 the response carries: {data}");
    assert_eq!(
        rows(&f, "SELECT COUNT(*) FROM usageHistory WHERE connectionId = 'c01-cancel-partial'"),
        0,
        "a canceled turn must not be billed"
    );
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    if let Some(blob) = f.repo.get_usage_daily(&today).expect("daily usage") {
        let daily: Value = serde_json::from_str(&blob).unwrap_or(Value::Null);
        assert_eq!(daily["errors"].as_i64().unwrap_or(0), 0, "a canceled request is not a daily error: {blob}");
    }
}

// go: internal/handlers/chat/cancel_partial_usage_test.go::TestClientCancelAfterTerminalFrameStaysSuccess
#[tokio::test]
async fn client_hang_up_after_the_terminal_frame_stays_a_success() {
    let url = streaming_upstream(
        "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"deepseek-chat\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7,\"total_tokens\":18}}\n\n",
        Some("data: [DONE]\n\n"),
    )
    .await;
    let f = crate::common::fixture();
    f.upstream_conn("deepseek", "c01-cancel-post", 1, &url);

    let response = stream_request(&f.app()).await;
    assert_eq!(response.status(), 200);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.expect("whole turn");
    assert!(String::from_utf8_lossy(&bytes).contains("[DONE]"));
    // The client has everything it asked for and is gone.
    assert_eq!(rows(&f, "SELECT COUNT(*) FROM usageHistory WHERE connectionId = 'c01-cancel-post'"), 1);
    assert_eq!(
        f.scalar_text("SELECT status FROM usageHistory WHERE connectionId = 'c01-cancel-post'").as_deref(),
        Some("success")
    );
}

const COMPACT_ORIGINAL: &str = "deepseek/deepseek-chat";
const COMPACT_TARGET: &str = "groq/llama-3.3-70b";

/// A deepseek upstream (the request's own model) and a groq one (the compact model).
async fn compact_fixture() -> (crate::common::Fixture, crate::common::Mock, crate::common::Mock) {
    use crate::common::{Reply, fixture, spawn_mock};
    let normal = spawn_mock(|_, _| Reply::ok("normal")).await;
    let compact = spawn_mock(|_, _| Reply::ok("compacted")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "c01-compact-normal", 0, &normal.url);
    f.upstream_conn("groq", "c01-compact-target", 0, &compact.url);
    (f, normal, compact)
}

async fn compact_turn(app: &axum::Router, headers: &[(&str, &str)]) -> (axum::http::StatusCode, String) {
    let body = json!({"model":COMPACT_ORIGINAL,"messages":[{"role":"user","content":"compact me"}],"max_tokens":100,"stream":false});
    let (status, _, text) = crate::support::post(app, "/messages", &body, headers).await;
    (status, text)
}

// go: internal/handlers/chat/claude_compact_test.go::TestClaudeCompactModel_MarksAndRoutesTheTurn
#[tokio::test]
async fn a_marked_compaction_turn_routes_to_the_compact_model_and_keeps_the_header_private() {
    let (f, normal, compact) = compact_fixture().await;
    let (status, text) = compact_turn(
        &f.app(),
        &[
            ("x-claude-code-compaction", "auto"),
            ("x-claude-code-request-class", "compaction"),
            ("x-busbar-compact-model", COMPACT_TARGET),
        ],
    )
    .await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(compact.hits(), 1, "the marked compaction turn did not route to the compact model");
    assert_eq!(normal.hits(), 0, "the request's own model must not be reached");
    assert_eq!(compact.bodies.lock()[0]["model"], "llama-3.3-70b");
    assert!(!compact.headers.lock()[0].contains_key("x-busbar-compact-model"), "the header is private to the gateway");
}

// go: internal/handlers/chat/claude_compact_test.go::TestClaudeCompactModel_UnmarkedTurnsRouteUnchanged
#[tokio::test]
async fn unmarked_or_unusable_compact_requests_route_to_the_requests_own_model() {
    for (name, headers) in [
        ("no compaction marker", vec![("x-busbar-compact-model", COMPACT_TARGET)]),
        ("an unknown marker", vec![("x-claude-code-compaction", "always"), ("x-busbar-compact-model", COMPACT_TARGET)]),
        (
            "a marked turn whose request class is not compaction",
            vec![("x-claude-code-compaction", "reactive"), ("x-claude-code-request-class", "summarize"), ("x-busbar-compact-model", COMPACT_TARGET)],
        ),
        ("an unusable compact model", vec![("x-claude-code-compaction", "auto"), ("x-busbar-compact-model", "groq/llama, other")]),
    ] {
        let (f, normal, compact) = compact_fixture().await;
        let (status, text) = compact_turn(&f.app(), &headers).await;
        assert_eq!(status, 200, "{name}: {text}");
        assert_eq!(compact.hits(), 0, "{name}: an unconfigured or unmarked header still re-routed the turn");
        assert_eq!(normal.hits(), 1, "{name}: the request's own model must be reached once");
    }
}

// go: internal/handlers/chat/claude_compact_test.go::TestClaudeCompactModel_AccessIsCheckedOnBothModels
#[tokio::test]
async fn compaction_routing_checks_key_access_on_both_models() {
    use axum::Extension;
    use busbar_auth::AuthenticatedApiKey;
    for (name, allowlist, denied) in [
        ("original allowed but compact denied", vec![COMPACT_ORIGINAL], COMPACT_TARGET),
        ("compact allowed but original denied", vec![COMPACT_TARGET], COMPACT_ORIGINAL),
    ] {
        let (f, normal, compact) = compact_fixture().await;
        f.repo
            .create_api_key(busbar_db::repo::CreateApiKeyParams {
                id: "1".into(),
                key: "sk-key-c01-compact-0123456789".into(),
                name: Some("c01".into()),
                machine_id: Some("m".into()),
                key_display: None,
                token_quota: 0,
                context_limit: 0,
            })
            .expect("create key");
        f.repo
            .set_allowed_models("1", &allowlist.iter().map(|model| (*model).to_owned()).collect::<Vec<_>>())
            .expect("set allowlist");
        let key = f.repo.get_api_key_by_id("1").expect("read key").expect("key row");
        let app = f.app().layer(Extension(AuthenticatedApiKey(key)));
        let (status, text) = compact_turn(
            &app,
            &[("x-claude-code-compaction", "manual"), ("x-busbar-compact-model", COMPACT_TARGET)],
        )
        .await;
        assert_eq!(status, 403, "{name}: {text}");
        let envelope: Value = serde_json::from_str(&text).expect("denial JSON");
        assert_eq!(
            envelope["error"]["message"],
            format!("This API key is not allowed to use model \"{denied}\""),
            "{name}"
        );
        assert_eq!((normal.hits(), compact.hits()), (0, 0), "{name}: a denied turn must reach no upstream");
    }
}

fn codex_text_reply(text: &str) -> crate::common::Reply {
    crate::common::Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: format!(
            "event: response.output_text.delta\ndata: {{\"type\":\"response.output_text.delta\",\"delta\":{}}}\n\nevent: response.completed\ndata: {{\"type\":\"response.completed\"}}\n\ndata: [DONE]\n\n",
            json!(text)
        ),
        ..Default::default()
    }
}

// go: internal/handlers/chat/codex_handler_test.go::TestForwardCodexRequest_Success
#[tokio::test]
async fn codex_request_carries_the_cli_identity_and_a_responses_input() {
    use crate::common::{call, fixture, spawn_mock};
    let upstream = spawn_mock(|_, _| codex_text_reply("codex response")).await;
    let f = fixture();
    f.insert_conn(
        "codex",
        "c01-codex-forward",
        1,
        &json!({"apiKey":"sk-codex","baseUrl":upstream.url,"allowPrivateNetworking":true}).to_string(),
    );
    let request = json!({"model":"codex/gpt-4o-codex","stream":true,"messages":[{"role":"user","content":"hi"}]});
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("codex response"), "{body}");
    let headers = upstream.headers.lock()[0].clone();
    assert_eq!(headers.get("originator").map(String::as_str), Some("codex_cli_rs"));
    assert_eq!(headers.get("authorization").map(String::as_str), Some("Bearer sk-codex"));
    let sent = upstream.bodies.lock()[0].clone();
    assert!(sent["input"].as_array().is_some_and(|input| !input.is_empty()), "expected a Responses API input array: {sent}");
}

// go: internal/handlers/chat/codex_handler_test.go::TestForwardCodexRequest_UpstreamError
#[tokio::test]
async fn codex_upstream_refusal_keeps_its_status() {
    use crate::common::{Reply, call, fixture, spawn_mock};
    let upstream = spawn_mock(|_, _| Reply::json(401, r#"{"error":"unauthorized"}"#)).await;
    let f = fixture();
    f.insert_conn(
        "codex",
        "c01-codex-refused",
        1,
        &json!({"apiKey":"bad-key","baseUrl":upstream.url,"allowPrivateNetworking":true}).to_string(),
    );
    let request = json!({"model":"codex/gpt-4o-codex","stream":true,"messages":[{"role":"user","content":"hi"}]});
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status.as_u16(), 401, "{body}");
}

// go: internal/handlers/chat/codex_handler_test.go::TestExtractSimpleText_String
// go: internal/handlers/chat/codex_handler_test.go::TestExtractSimpleText_EmptyString
// go: internal/handlers/chat/codex_handler_test.go::TestExtractSimpleText_Blocks
#[tokio::test]
async fn codex_system_text_becomes_instructions_from_a_string_or_the_first_text_block() {
    use crate::common::{call, fixture, spawn_mock};
    for (name, system, expected) in [
        ("string", json!("plain text"), Some("plain text")),
        ("empty string", json!(""), None),
        ("blocks", json!([{"type":"text","text":"hello from block"}]), Some("hello from block")),
    ] {
        let upstream = spawn_mock(|_, _| codex_text_reply("ok")).await;
        let f = fixture();
        f.insert_conn(
            "codex",
            "c01-codex-instructions",
            1,
            &json!({"apiKey":"sk-codex","baseUrl":upstream.url,"allowPrivateNetworking":true}).to_string(),
        );
        let request = json!({"model":"codex/gpt-4o-codex","stream":true,"messages":[{"role":"system","content":system},{"role":"user","content":"hi"}]});
        let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
        assert_eq!(status.as_u16(), 200, "{name}: {body}");
        let sent = upstream.bodies.lock()[0].clone();
        match expected {
            Some(text) => assert_eq!(sent["instructions"], text, "{name}: {sent}"),
            None => assert!(
                !sent["instructions"].as_str().is_some_and(|text| text.contains("plain") || text.contains("block")),
                "{name}: an empty system text must add no instructions: {sent}"
            ),
        }
    }
}

// go: internal/handlers/chat/codex_identity_test.go::TestWithCodexIdentity
#[tokio::test]
async fn only_codex_requests_are_stamped_with_the_live_cli_identity() {
    use crate::common::{Reply, call, chat, fixture, spawn_mock};
    let (agent, version) = busbar_chat::lanes::codex_version::identity_headers();

    let codex = spawn_mock(|_, _| codex_text_reply("ok")).await;
    let f = fixture();
    f.insert_conn(
        "codex",
        "c01-identity-codex",
        1,
        &json!({"apiKey":"sk-codex","baseUrl":codex.url,"allowPrivateNetworking":true}).to_string(),
    );
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("codex/gpt-6-astra")).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let headers = codex.headers.lock()[0].clone();
    assert_eq!(headers.get("user-agent"), Some(&agent));
    assert_eq!(headers.get("version"), Some(&version));

    let other = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "c01-identity-other", 1, &other.url);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let headers = other.headers.lock()[0].clone();
    assert_ne!(headers.get("user-agent"), Some(&agent), "a non-codex provider must not be stamped");
    assert!(headers.get("version") != Some(&version));
}

// go: internal/handlers/chat/combo_stream_claude_test.go::TestHandleMessagesCombo_ClaudeStreamingPassthrough
#[tokio::test]
async fn a_claude_native_combo_member_streams_to_a_messages_client_untranslated() {
    use crate::common::{Reply, fixture, spawn_mock};
    let frames = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"minimax-m3.1-flash\",\"content\":[],\"usage\":{\"input_tokens\":10,\"output_tokens\":0}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello world\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );
    let upstream = spawn_mock(move |_, _| Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: frames.into(),
        ..Default::default()
    })
    .await;
    let f = fixture();
    let node = "anthropic-compatible-acme";
    f.repo
        .create_provider_node(
            node,
            Some("anthropic-compatible"),
            Some("Acme"),
            json!({"prefix":"acme","apiType":"messages","baseUrl":format!("{}/proxy/v1", upstream.url)}).as_object().expect("node data"),
        )
        .expect("create node");
    f.insert_conn(
        node,
        "conn-anth-stream-combo",
        1,
        &json!({"apiKey":"sk-test","baseUrl":format!("{}/proxy/v1", upstream.url),"allowPrivateNetworking":true,"providerSpecificData":{"baseUrl":format!("{}/proxy/v1", upstream.url)}}).to_string(),
    );
    f.combo("combo-anth", &["anthropic-compatible-acme/minimax-m3.1-flash"], "fallback");

    let request = json!({"model":"combo-anth","max_tokens":100,"stream":true,"messages":[{"role":"user","content":"hi"}]});
    let (status, _, body) = crate::common::call(&f.app(), "/messages", &request).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("Hello world"), "expected Claude SSE stream passed through, got: {body:?}");
    assert!(body.contains("event: message_stop"), "the stream must stay a Claude Messages stream: {body:?}");
    assert_eq!(upstream.hits(), 1);
}
