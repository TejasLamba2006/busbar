//! Batch of ported Go tests.

use std::time::Duration;

use crate::common::{Reply, call, chat, fixture, spawn_mock};
use busbar_db::settings;
use serde_json::{Value, json};
use tokio::time::timeout;

const GEMINI_OK: &str = r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"ok"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":1,"candidatesTokenCount":1,"totalTokenCount":2}}"#;

/// A native Gemini (Cloud Code) connection; `gemini` itself is the OpenAI-compatible lane.
fn gemini_conn(f: &crate::common::Fixture, id: &str, url: &str) {
    f.insert_conn(
        "gemini-cli",
        id,
        1,
        &json!({"accessToken":"tok","baseUrl":format!("{url}/v1internal"),"allowPrivateNetworking":true,"projectId":"proj","providerSpecificData":{"projectId":"proj"}}).to_string(),
    );
}

// go: internal/handlers/chat/hooks_test.go::TestPreCallHookMutationReachesUpstream
#[tokio::test]
async fn pre_call_hook_mutation_reaches_upstream() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let hook = spawn_mock(|_, envelope| {
        let mut body = envelope["body"].clone();
        body["messages"][0]["content"] = json!("mutated by hook");
        Reply::json(200, &body.to_string())
    }).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-hook-mutate", 1, &upstream.url);
    f.raw_settings(&json!({"preCallHooks":[{"url":format!("{}/pre",hook.url),"timeoutMs":2000}]}).to_string());
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(upstream.bodies.lock()[0]["messages"][0]["content"], "mutated by hook");
    assert_eq!(hook.bodies.lock()[0]["body"]["messages"][0]["content"], "hello");
}

// go: internal/handlers/chat/hooks_test.go::TestPreCallHooksChainInOrder
#[tokio::test]
async fn pre_call_hooks_chain_mutations_in_settings_order() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let first = spawn_mock(|_, envelope| {
        let mut body = envelope["body"].clone();
        body["messages"][0]["content"] = json!("from-A");
        Reply::json(200, &body.to_string())
    }).await;
    let second = spawn_mock(|_, envelope| {
        let mut body = envelope["body"].clone();
        let prior = body["messages"][0]["content"].as_str().unwrap_or_default();
        body["messages"][0]["content"] = json!(format!("{prior}-and-B"));
        Reply::json(200, &body.to_string())
    }).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-hook-chain", 1, &upstream.url);
    f.raw_settings(&json!({"preCallHooks":[
        {"url":format!("{}/first",first.url),"timeoutMs":2000},
        {"url":format!("{}/second",second.url),"timeoutMs":2000}
    ]}).to_string());
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(first.hits(), 1);
    assert_eq!(second.bodies.lock()[0]["body"]["messages"][0]["content"], "from-A");
    assert_eq!(upstream.bodies.lock()[0]["messages"][0]["content"], "from-A-and-B");
}

// go: internal/handlers/chat/hooks_test.go::TestPreCallHookFailureFailsOpen
#[tokio::test]
async fn pre_call_hook_failure_fails_open() {
    let upstream = spawn_mock(|_, _| Reply::ok("upstream-ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-hook-open", 1, &upstream.url);
    f.raw_settings(r#"{"preCallHooks":[{"url":"http://127.0.0.1:1/pre","timeoutMs":500}]}"#);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(upstream.hits(), 1);
}

// go: internal/handlers/chat/hooks_test.go::TestPreCallHookTimeoutFailsOpen
#[tokio::test]
async fn pre_call_hook_timeout_fails_open_within_bound() {
    let upstream = spawn_mock(|_, _| Reply::ok("upstream-ok")).await;
    let hook = spawn_mock(|_, _| Reply::json(200, "").after(Duration::from_secs(5))).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-hook-timeout", 1, &upstream.url);
    f.raw_settings(&json!({"preCallHooks":[{"url":format!("{}/pre",hook.url),"timeoutMs":150}]}).to_string());
    let result = timeout(Duration::from_secs(2), call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat"))).await;
    let (status, _, body) = result.expect("the hook call must be cut at its 150ms timeout, not wait for the 5s stall");
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(upstream.hits(), 1);
}

// go: internal/handlers/chat/hooks_test.go::TestPostCallHookFailureFailsOpen
#[tokio::test]
async fn post_call_hook_failure_fails_open() {
    let upstream = spawn_mock(|_, _| Reply::ok("upstream-ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-post-open", 1, &upstream.url);
    f.raw_settings(r#"{"postCallHooks":[{"url":"http://127.0.0.1:1/post","timeoutMs":500}]}"#);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert!(body.contains("upstream-ok"), "{body}");
}

// go: internal/handlers/chat/hooks_test.go::TestPostCallHookBlockingFailureStopsResponse
#[tokio::test]
async fn blocking_post_call_hook_failure_withholds_response() {
    let upstream = spawn_mock(|_, _| Reply::ok("upstream-ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-post-block", 1, &upstream.url);
    f.raw_settings(r#"{"postCallHooks":[{"url":"http://127.0.0.1:1/post","timeoutMs":500,"blocking":true}]}"#);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, axum::http::StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&body).expect("hook failure JSON")["error"]["type"], "hook_error", "{body}");
    assert_eq!(upstream.hits(), 1);
    assert!(!body.contains("upstream-ok"), "{body}");
}

// go: internal/handlers/chat/hooks_test.go::TestHookPayloadCarriesCorrelationIDs
#[tokio::test]
async fn hook_payload_carries_correlation_ids() {
    let upstream = spawn_mock(|_, _| Reply::ok("upstream-ok")).await;
    let hook = spawn_mock(|_, _| Reply::json(200, "")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-hook-correlation", 1, &upstream.url);
    f.raw_settings(&json!({"preCallHooks":[{"url":format!("{}/pre",hook.url),"timeoutMs":2000}]}).to_string());
    // The server stack stamps `x-request-id` before the handler; the payload must carry that id.
    let (status, _, body) = crate::support::post(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat"), &[("x-request-id", "req-c05-correlation")]).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let payload = &hook.bodies.lock()[0];
    assert_eq!(payload["stage"], "pre_call");
    assert_eq!(payload["request_id"], "req-c05-correlation");
    assert!(payload.get("api_key_id").is_some());
    assert!(payload["body"].is_object());
    assert_eq!(payload["body"]["model"], "deepseek-chat");
}

// go: internal/handlers/chat/hooks_test.go::TestHookSettingsRoundTrip
#[test]
fn hook_settings_round_trip_through_database() {
    let f = fixture();
    f.raw_settings(&json!({
        "preCallHooks":[{"url":"http://127.0.0.1:9001","timeoutMs":2500,"blocking":true}],
        "postCallHooks":[{"url":"http://127.0.0.1:9002"},{"url":"http://127.0.0.1:9003","timeoutMs":800}]
    }).to_string());
    let loaded = settings::get_settings(&f.db).expect("read settings");
    assert_eq!(loaded.pre_call_hooks.len(), 1);
    assert_eq!(loaded.pre_call_hooks[0].url, "http://127.0.0.1:9001");
    assert_eq!(loaded.pre_call_hooks[0].timeout_ms, 2500);
    assert!(loaded.pre_call_hooks[0].blocking);
    assert_eq!(loaded.post_call_hooks.len(), 2);
    assert_eq!(loaded.post_call_hooks[0].url, "http://127.0.0.1:9002");
    assert_eq!(loaded.post_call_hooks[0].timeout_ms, 0);
    assert_eq!(loaded.post_call_hooks[1].url, "http://127.0.0.1:9003");
    assert_eq!(loaded.post_call_hooks[1].timeout_ms, 800);
}

// go: internal/handlers/chat/hooks_test.go::TestPostCallHookCoversMessagesLane
#[tokio::test]
async fn post_call_hook_covers_messages_lane() {
    let upstream = spawn_mock(|_, _| Reply::json(200, r#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"text","text":"upstream-ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#)).await;
    let hook = spawn_mock(|_, envelope| {
        let mut body = envelope["body"].clone();
        body["content"][0]["text"] = json!("post-hooked");
        Reply::json(200, &body.to_string())
    }).await;
    let f = fixture();
    f.upstream_conn("claude", "pool-c05-post-messages", 1, &upstream.url);
    f.raw_settings(&json!({"postCallHooks":[{"url":format!("{}/post",hook.url),"timeoutMs":2000}]}).to_string());
    let (status, _, body) = call(&f.app(), "/messages", &json!({"model":"claude/claude-sonnet-4-5","max_tokens":64,"messages":[{"role":"user","content":"hello"}]})).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert!(body.contains("post-hooked"), "{body}");
    assert_eq!(hook.bodies.lock()[0]["stage"], "post_call");
}

// go: internal/handlers/chat/image_prefetch_wiring_test.go::TestDispatch_PrefetchesRemoteImagesForBase64OnlyTargets
#[tokio::test]
async fn dispatch_prefetches_images_only_for_base64_targets() {
    busbar_chat::image_inline::trust_loopback_image_hosts();
    let image_app = axum::Router::new().fallback(|| async {
        axum::response::Response::builder().header("content-type", "image/png").body(axum::body::Body::from(&b"\x89PNG\r\n\x1a\n\0\0\0\0"[..])).expect("image response")
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind image listener");
    let address = listener.local_addr().expect("image address");
    tokio::spawn(async move { axum::serve(listener, image_app).await.expect("image server") });
    let image_url = format!("http://{address}/a.png");
    let request = json!({"model":"gemini-cli/gemini-2.5-pro","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":image_url}}]}]});
    let gemini = spawn_mock(|_, _| Reply::json(200, GEMINI_OK)).await;
    let f = fixture();
    gemini_conn(&f, "pool-c05-image-gemini", &gemini.url);
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let outbound = gemini.bodies.lock()[0].clone();
    assert!(!outbound.to_string().contains(&image_url), "{outbound}");
    let inline = &outbound["request"]["contents"][0]["parts"][0]["inlineData"];
    assert_eq!(inline["mimeType"], "image/png", "{outbound}");
    assert!(inline["data"].as_str().is_some_and(|data| !data.is_empty()), "{outbound}");

    let openai = spawn_mock(|_, _| Reply::ok("ok")).await;
    let other = fixture();
    other.upstream_conn("openai", "pool-c05-image-openai", 1, &openai.url);
    let request = json!({"model":"openai/gpt-4o","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":image_url}}]}]});
    let (status, _, body) = call(&other.app(), "/chat/completions", &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(openai.bodies.lock()[0]["messages"][0]["content"][0]["image_url"]["url"], image_url);
}

// go: internal/handlers/chat/image_prefetch_wiring_test.go::TestDispatch_DispatchesThroughPrefetch
#[tokio::test]
async fn dispatch_path_prefetches_remote_images_before_upstream() {
    busbar_chat::image_inline::trust_loopback_image_hosts();
    let image_app = axum::Router::new().fallback(|| async {
        axum::response::Response::builder().header("content-type", "image/png").body(axum::body::Body::from(&b"\x89PNG\r\n\x1a\n\0\0\0\0"[..])).expect("image response")
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind image listener");
    let address = listener.local_addr().expect("image address");
    tokio::spawn(async move { axum::serve(listener, image_app).await.expect("image server") });
    let image_url = format!("http://{address}/a.png");
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("ollama", "pool-c05-image-dispatch", 1, &upstream.url);
    let request = json!({"model":"ollama/m","messages":[{"role":"user","content":[{"type":"text","text":"what is this"},{"type":"image_url","image_url":{"url":image_url}}]}]});
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let outbound = upstream.bodies.lock()[0].to_string();
    assert!(!outbound.contains(&image_url), "{outbound}");
    assert!(outbound.contains("data:image/png;base64,"), "{outbound}");
}

// go: internal/handlers/chat/jailbreak_test.go::TestModelOnWithDocInjectsPrompt
#[tokio::test]
async fn armed_model_document_injects_prompt_and_does_not_prefix_match() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-jailbreak-doc", 1, &upstream.url);
    f.repo.save_jailbreak_preset(&busbar_db::repo::JailbreakDoc {
        id: "model-on-doc".into(), name: "model-on-doc".into(), prompt: "CUSTOM RULES".into(), gemini_safety: true, ..Default::default()
    }).expect("save preset");
    f.repo.set_jailbreak_model_preset("deepseek/deepseek-chat", "model-on-doc", true).expect("arm model");
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let outbound = upstream.bodies.lock()[0].clone();
    assert_eq!(outbound["messages"].as_array().expect("messages").len(), 2);
    assert_eq!(outbound["messages"][0]["role"], "system");
    assert_eq!(outbound["messages"][0]["content"], "CUSTOM RULES");
    assert_eq!(outbound["messages"][1]["content"], "hello");
    assert_eq!(f.repo.jailbreak_usage().expect("usage").get("model-on-doc"), Some(&1));

    let control = spawn_mock(|_, _| Reply::ok("ok")).await;
    let other = fixture();
    other.upstream_conn("deepseek", "pool-c05-jailbreak-nearby", 1, &control.url);
    let (status, _, body) = call(&other.app(), "/chat/completions", &chat("deepseek/deepseek-chat-turbo")).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(control.bodies.lock()[0]["messages"][0]["content"], "hello");
}

// go: internal/handlers/chat/jailbreak_test.go::TestModelWithSpecificPresetInjectsCorrectPrompt
#[tokio::test]
async fn model_specific_presets_select_the_bound_prompt_and_safety_flag() {
    let gemini = spawn_mock(|_, _| Reply::json(200, GEMINI_OK)).await;
    let claude = spawn_mock(|_, _| Reply::json(200, r#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#)).await;
    let f = fixture();
    gemini_conn(&f, "pool-c05-jailbreak-gemini", &gemini.url);
    f.upstream_conn("claude", "pool-c05-jailbreak-claude", 1, &claude.url);
    f.repo.save_jailbreak_preset(&busbar_db::repo::JailbreakDoc {
        id: "coder".into(), name: "Coder".into(), prompt: "CODER INSTRUCTION".into(), gemini_safety: true, ..Default::default()
    }).expect("save coder");
    f.repo.save_jailbreak_preset(&busbar_db::repo::JailbreakDoc {
        id: "writer".into(), name: "Writer".into(), prompt: "WRITER INSTRUCTION".into(), gemini_safety: false, ..Default::default()
    }).expect("save writer");
    f.repo.set_jailbreak_model_preset("gemini-cli/gemini-2.5-pro", "coder", true).expect("bind coder");
    f.repo.set_jailbreak_model_preset("claude/claude-sonnet-4-5", "writer", true).expect("bind writer");

    // The first model gets the coder prompt and the Gemini safety settings.
    let request = chat("gemini-cli/gemini-2.5-pro");
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let coder = gemini.bodies.lock()[0]["request"].clone();
    assert!(coder["systemInstruction"]["parts"].to_string().contains("CODER INSTRUCTION"), "{coder}");
    assert_eq!(coder["safetySettings"].as_array().expect("safety settings").len(), 4);

    // The second model gets the writer prompt in front of its own system text, without safety.
    let request = json!({"model":"claude/claude-sonnet-4-5","max_tokens":64,"system":"base system","messages":[{"role":"user","content":"write poem"}]});
    let (status, _, body) = call(&f.app(), "/messages", &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let writer = claude.bodies.lock()[0].clone();
    assert_eq!(writer["system"], "WRITER INSTRUCTION\n\nbase system");
    assert!(writer.get("safetySettings").is_none(), "{writer}");

    // Rebinding the Gemini model to the writer preset switches the prompt and drops the safety flag.
    f.repo.set_jailbreak_model_preset("gemini-cli/gemini-2.5-pro", "writer", true).expect("rebind writer");
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("gemini-cli/gemini-2.5-pro")).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let rebound = gemini.bodies.lock()[1]["request"].clone();
    assert!(rebound["systemInstruction"]["parts"].to_string().contains("WRITER INSTRUCTION"), "{rebound}");
    assert!(rebound.get("safetySettings").is_none(), "{rebound}");
}

// go: internal/handlers/chat/jailbreak_test.go::TestModelOnWithEmptyDocInjectsNothing
#[tokio::test]
async fn enabled_empty_jailbreak_document_does_not_inject_prompt() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-jailbreak-empty", 1, &upstream.url);
    f.repo.save_jailbreak_preset(&busbar_db::repo::JailbreakDoc {
        id: "empty".into(), name: "empty".into(), prompt: String::new(), ..Default::default()
    }).expect("save empty doc");
    f.repo.set_jailbreak_model_preset("deepseek/deepseek-chat", "empty", true).expect("enable empty doc");
    let request = chat("deepseek/deepseek-chat");
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(upstream.bodies.lock()[0]["messages"], request["messages"]);
}

// go: internal/handlers/chat/jailbreak_test.go::TestSystemPromptPrependedToClaudeStringSystem
// go: internal/handlers/chat/jailbreak_test.go::TestSystemPromptPrependedToClaudeBlockSystem
#[tokio::test]
async fn claude_jailbreak_prompt_prepends_to_string_and_block_systems() {
    for (conn, system, expected) in [
        ("pool-c05-claude-system-string", json!("be concise"), json!("CUSTOM RULES\n\nbe concise")),
        ("pool-c05-claude-system-block", json!([{"type":"text","text":"be concise"}]), json!([{"type":"text","text":"CUSTOM RULES"},{"type":"text","text":"be concise"}])),
    ] {
        let upstream = spawn_mock(|_, _| Reply::json(200, r#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#)).await;
        let f = fixture();
        f.upstream_conn("claude", conn, 1, &upstream.url);
        f.repo.save_jailbreak_preset(&busbar_db::repo::JailbreakDoc {
            id: "claude-system".into(), name: "Claude system".into(), prompt: "CUSTOM RULES".into(), ..Default::default()
        }).expect("save preset");
        f.repo.set_jailbreak_model_preset("claude/claude-sonnet-4-5", "claude-system", true).expect("arm model");
        let request = json!({"model":"claude/claude-sonnet-4-5","max_tokens":64,"system":system,"messages":[{"role":"user","content":"hello"}]});
        let (status, _, body) = call(&f.app(), "/messages", &request).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{body}");
        let sent = upstream.bodies.lock()[0]["system"].clone();
        // The Claude lane may add its own cache anchor to the original block; the text is what is compared.
        match (&sent, &expected) {
            (Value::Array(sent), Value::Array(expected)) => {
                assert_eq!(sent.len(), expected.len(), "{conn}: {sent:?}");
                for (sent, expected) in sent.iter().zip(expected) {
                    assert_eq!(sent["text"], expected["text"], "{conn}");
                    assert_eq!(sent["type"], expected["type"], "{conn}");
                }
            }
            _ => assert_eq!(sent, expected, "{conn}"),
        }
    }
}

// go: internal/handlers/chat/jailbreak_test.go::TestComboArmedByComboNameInjectsIntoUpstream
#[tokio::test]
async fn armed_combo_name_injects_prompt_into_member() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-combo-armed", 1, &upstream.url);
    f.combo("pool-c05-armed-combo", &["deepseek/deepseek-chat"], "fallback");
    f.repo.save_jailbreak_preset(&busbar_db::repo::JailbreakDoc {
        id: "combo-prompt".into(), name: "combo-prompt".into(), prompt: "COMBO RULE".into(), ..Default::default()
    }).expect("save preset");
    f.repo.set_jailbreak_model_preset("pool-c05-armed-combo", "combo-prompt", true).expect("arm combo");
    let (status, _, body) = call(&f.app(), "/messages", &json!({"model":"pool-c05-armed-combo","max_tokens":50,"messages":[{"role":"user","content":"hi"}]})).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(upstream.bodies.lock()[0]["messages"][0]["content"], "COMBO RULE");
}

// go: internal/handlers/chat/jailbreak_test.go::TestComboWithoutArmInjectsNothing
#[tokio::test]
async fn unarmed_combo_does_not_inject_prompt() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-combo-unarmed", 1, &upstream.url);
    f.combo("pool-c05-unarmed-combo", &["deepseek/deepseek-chat"], "fallback");
    let (status, _, body) = call(&f.app(), "/messages", &json!({"model":"pool-c05-unarmed-combo","max_tokens":50,"messages":[{"role":"user","content":"hi"}]})).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let sent = upstream.bodies.lock()[0].to_string();
    assert!(!sent.contains(r#""role":"system""#), "unarmed combo still injected a system prompt: {sent}");
}

// go: internal/handlers/chat/jailbreak_test.go::TestSingleModelArmedInjectsIntoUpstream
#[tokio::test]
async fn armed_single_model_injects_prompt_into_upstream() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-single-jailbreak", 1, &upstream.url);
    f.repo.save_jailbreak_preset(&busbar_db::repo::JailbreakDoc {
        id: "single-model".into(), name: "single-model".into(), prompt: "SINGLE INJECTED RULE".into(), ..Default::default()
    }).expect("save preset");
    f.repo.set_jailbreak_model_preset("deepseek/deepseek-chat", "single-model", true).expect("arm model");
    let (status, _, body) = call(&f.app(), "/messages", &json!({"model":"deepseek/deepseek-chat","max_tokens":50,"messages":[{"role":"user","content":"hi"}]})).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(upstream.bodies.lock()[0]["messages"][0]["content"], "SINGLE INJECTED RULE");
}

// go: internal/handlers/chat/jailbreak_test.go::TestSingleModelOpenAIArmedInjectsIntoUpstream
#[tokio::test]
async fn armed_openai_chat_model_injects_prompt_upstream() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-openai-jailbreak", 1, &upstream.url);
    f.repo.save_jailbreak_preset(&busbar_db::repo::JailbreakDoc {
        id: "openai-chat".into(), name: "OpenAI chat".into(), prompt: "SINGLE OPENAI RULE".into(), ..Default::default()
    }).expect("save preset");
    f.repo.set_jailbreak_model_preset("deepseek/deepseek-chat", "openai-chat", true).expect("arm model");
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(upstream.bodies.lock()[0]["messages"][0]["content"], "SINGLE OPENAI RULE");
}

// go: internal/handlers/chat/jailbreak_test.go::TestKeywordArmedPresetInjectsIntoUpstream
#[tokio::test]
async fn keyword_armed_preset_injects_into_upstream() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-keyword-jailbreak", 1, &upstream.url);
    f.repo.save_jailbreak_preset(&busbar_db::repo::JailbreakDoc {
        id: "keyword".into(), name: "Keyword".into(), prompt: "KEYWORD INJECTED RULE".into(),
        keywords: vec![json!({"text":"deepseek"})], ..Default::default()
    }).expect("save keyword preset");
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(upstream.bodies.lock()[0]["messages"][0]["content"], "KEYWORD INJECTED RULE");
}

// go: internal/handlers/chat/jailbreak_test.go::TestPresetExcludeBlocksKeywordInjection
#[tokio::test]
async fn preset_exclude_blocks_keyword_jailbreak() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-excluded-jailbreak", 1, &upstream.url);
    f.repo.save_jailbreak_preset(&busbar_db::repo::JailbreakDoc {
        id: "excluded".into(), name: "Excluded".into(), prompt: "KEYWORD RULE".into(),
        keywords: vec![json!({"text":"deepseek"})], excludes: vec![json!({"text":"deepseek-chat"})], ..Default::default()
    }).expect("save excluded preset");
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let outbound = upstream.bodies.lock()[0].clone();
    assert_eq!(outbound["messages"], chat("deepseek/deepseek-chat")["messages"]);
    assert!(!outbound.to_string().contains("KEYWORD RULE"));
    assert!(!outbound.to_string().contains(r#""role":"system""#), "{outbound}");
}

// go: internal/handlers/chat/jailbreak_test.go::TestComboLegKeywordInjectsIntoUpstream
#[tokio::test]
async fn keyword_matches_combo_member_model() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-combo-keyword", 1, &upstream.url);
    f.combo("pool-c05-keyword-combo", &["deepseek/deepseek-chat"], "fallback");
    f.repo.save_jailbreak_preset(&busbar_db::repo::JailbreakDoc {
        id: "combo-keyword".into(), name: "Combo keyword".into(), prompt: "COMBO LEG RULE".into(),
        keywords: vec![json!({"text":"deepseek"})], ..Default::default()
    }).expect("save combo keyword preset");
    let (status, _, body) = call(&f.app(), "/messages", &json!({"model":"pool-c05-keyword-combo","max_tokens":50,"messages":[{"role":"user","content":"hi"}]})).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(upstream.bodies.lock()[0]["messages"][0]["content"], "COMBO LEG RULE");
}

// go: internal/handlers/chat/kimchi_handler_test.go::TestForwardKimchiRequest_Success
#[tokio::test]
async fn kimchi_forward_success_strips_artifacts_and_returns_body() {
    let upstream = spawn_mock(|_, _| Reply::ok("hi")).await;
    let f = fixture();
    f.upstream_conn("kimchi", "pool-c05-kimchi-success", 1, &upstream.url);
    let request = json!({"model":"kimchi/claude-sonnet-4-6","messages":[{"role":"user","content":"hi","cache_control":{}}],"anthropic_version":"2023-06-01"});
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert!(body.contains("hi"), "{body}");
    let sent = upstream.bodies.lock()[0].clone();
    assert_eq!(sent["model"], "claude-sonnet-4-6");
    assert!(sent.get("anthropic_version").is_none());
    assert!(sent["messages"][0].get("cache_control").is_none());
    assert_eq!(upstream.headers.lock()[0].get("authorization").map(String::as_str), Some("Bearer sk-pool-c05-kimchi-success"));
}

// go: internal/handlers/chat/kimchi_handler_test.go::TestForwardKimchiRequest_Stream
#[tokio::test]
async fn kimchi_forward_stream_delivers_content() {
    let upstream = spawn_mock(|_, _| Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\ndata: [DONE]\n\n".into(),
        ..Default::default()
    }).await;
    let f = fixture();
    f.upstream_conn("kimchi", "pool-c05-kimchi-stream", 1, &upstream.url);
    let request = json!({"model":"kimchi/kimi-k2.5","stream":true,"messages":[{"role":"user","content":"hi"}]});
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert!(body.contains("hello"), "{body}");
}

// go: internal/handlers/chat/kimchi_handler_test.go::TestForwardKimchiRequest_UpstreamError
#[tokio::test]
async fn kimchi_forward_exposes_upstream_error_status() {
    let upstream = spawn_mock(|_, _| Reply::json(401, r#"{"error":"unauthorized"}"#)).await;
    let f = fixture();
    f.upstream_conn("kimchi", "pool-c05-kimchi-error", 1, &upstream.url);
    let (status, _, body) = call(&f.app(), "/chat/completions", &json!({"model":"kimchi/x","stream":true,"messages":[{"role":"user","content":"hi"}]})).await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(upstream.hits(), 1);
}

// go: internal/handlers/chat/kiro_handler_test.go::TestForwardKiroRequest_UpstreamError
#[tokio::test]
async fn kiro_forward_exposes_upstream_error_status() {
    let upstream = spawn_mock(|_, _| Reply::json(401, r#"{"error":"unauthorized"}"#)).await;
    let f = fixture();
    f.insert_conn("kiro", "pool-c05-kiro-error", 1, &json!({"apiKey":"bad-key","accessToken":"bad-token","baseUrl":upstream.url,"authMethod":"social"}).to_string());
    let (status, _, body) = call(&f.app(), "/chat/completions", &json!({"model":"kiro/claude-sonnet-4.5","messages":[{"role":"user","content":"hello"}],"stream":true})).await;
    assert_eq!(status, axum::http::StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(upstream.hits(), 1);
}

// go: internal/handlers/chat/jailbreak_native_wire_test.go::TestJailbreakNativeWire
#[tokio::test]
async fn jailbreak_prompt_survives_native_gemini_and_kiro_translation() {
    for (provider, client_model, prompt) in [
        ("antigravity", "ag/gemini-3-flash", "PERSONA_NATIVE_GEMINI_RULE"),
        ("kiro", "kr/claude-sonnet-4.5", "PERSONA_NATIVE_KIRO_RULE"),
    ] {
        let captured = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<serde_json::Value>::new()));
        let capture = captured.clone();
        let response_body = if provider == "kiro" {
            crate::support::eventstream_frame(
                &[(":event-type", "assistantResponseEvent")],
                br#"{"content":"ok"}"#,
            )
        } else {
            br#"{"response":{"candidates":[{"content":{"role":"model","parts":[{"text":"ok"}]},"finishReason":"STOP"}]}}"#.to_vec()
        };
        let content_type = if provider == "kiro" {
            "application/vnd.amazon.eventstream"
        } else {
            "application/json"
        };
        let app = axum::Router::new().fallback(move |request: axum::http::Request<axum::body::Body>| {
            let capture = capture.clone();
            let response_body = response_body.clone();
            async move {
                let bytes = axum::body::to_bytes(request.into_body(), 1 << 20)
                    .await
                    .expect("read native request");
                capture.lock().push(serde_json::from_slice(&bytes).expect("native request JSON"));
                axum::response::Response::builder()
                    .status(axum::http::StatusCode::OK)
                    .header(axum::http::header::CONTENT_TYPE, content_type)
                    .body(axum::body::Body::from(response_body))
                    .expect("native response")
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind native upstream");
        let address = listener.local_addr().expect("native upstream address");
        tokio::spawn(async move { axum::serve(listener, app).await.expect("native upstream") });
        let base_url = format!("http://{address}");

        let f = fixture();
        let conn_data = if provider == "kiro" {
            json!({"apiKey":"tok-kiro","accessToken":"tok-kiro","authMethod":"social","baseUrl":base_url,"allowPrivateNetworking":true})
        } else {
            json!({"apiKey":"tok-ag","accessToken":"tok-ag","projectId":"proj-test-1","providerSpecificData":{"projectId":"proj-test-1"},"baseUrl":base_url,"allowPrivateNetworking":true})
        };
        f.insert_conn(provider, &format!("pool-c05-native-{provider}"), 1, &conn_data.to_string());
        f.repo.save_jailbreak_preset(&busbar_db::repo::JailbreakDoc {
            id: "native-wire".into(), name: "Native wire".into(), prompt: prompt.into(), ..Default::default()
        }).expect("save preset");
        f.repo.set_jailbreak_model_preset(client_model, "native-wire", true).expect("arm model");

        let request = json!({"model":client_model,"max_tokens":50,"messages":[
            {"role":"system","content":"be helpful"}, {"role":"user","content":"hi"}
        ]});
        let unarmed = json!({"model":format!("{client_model}-unarmed"),"max_tokens":50,"messages":[
            {"role":"system","content":"be helpful"}, {"role":"user","content":"hi"}
        ]});
        let (status, _, body) = call(&f.app(), "/chat/completions", &unarmed).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{provider} unarmed: {body}");
        let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{provider} armed: {body}");

        let bodies = captured.lock();
        assert_eq!(bodies.len(), 2, "{provider}: both control and armed requests reach upstream");
        assert!(!bodies[0].to_string().contains(prompt), "{provider} unarmed request leaked prompt: {}", bodies[0]);
        let native_prompt = if provider == "kiro" {
            bodies[1].pointer("/conversationState/currentMessage/userInputMessage/content")
        } else {
            bodies[1].pointer("/request/systemInstruction/parts/1/text")
        }
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("{provider} native prompt field missing: {}", bodies[1]));
        assert!(native_prompt.contains(prompt), "{provider} native prompt missing: {}", bodies[1]);
    }
}

// go: internal/handlers/chat/jailbreak_test.go::TestGeminiSafetyContextRoundTrip
#[tokio::test]
async fn gemini_safety_flag_defaults_off_and_survives_preset_resolution() {
    let upstream = spawn_mock(|_, _| Reply::json(200, GEMINI_OK)).await;
    let f = fixture();
    gemini_conn(&f, "pool-c05-safety-context", &upstream.url);
    let request = chat("gemini-cli/gemini-2.5-pro");

    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert!(upstream.bodies.lock()[0]["request"].get("safetySettings").is_none(), "default safety flag must be off");

    f.repo.save_jailbreak_preset(&busbar_db::repo::JailbreakDoc {
        id: "safety-context".into(), name: "Safety context".into(), prompt: "SAFETY RULE".into(), gemini_safety: true, ..Default::default()
    }).expect("save safety preset");
    f.repo.set_jailbreak_model_preset("gemini-cli/gemini-2.5-pro", "safety-context", true).expect("arm safety preset");
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let sent = upstream.bodies.lock()[1]["request"].clone();
    assert!(sent["safetySettings"].as_array().is_some_and(|settings| settings.len() == 4), "safety flag lost on route: {sent}");
}

// go: internal/handlers/chat/jailbreak_test.go::TestGeminiSafetySettingsInjectedAndPreserved
#[test]
fn gemini_safety_settings_are_injected_and_existing_settings_preserved() {
    let mut body = json!({"contents":[{"role":"user","parts":[{"text":"hi"}]}]});
    busbar_translator::gemini::apply_safety_settings(&mut body);
    assert_eq!(body["safetySettings"], json!([
        {"category":"HARM_CATEGORY_HARASSMENT","threshold":"BLOCK_NONE"},
        {"category":"HARM_CATEGORY_HATE_SPEECH","threshold":"BLOCK_NONE"},
        {"category":"HARM_CATEGORY_SEXUALLY_EXPLICIT","threshold":"BLOCK_NONE"},
        {"category":"HARM_CATEGORY_DANGEROUS_CONTENT","threshold":"BLOCK_NONE"}
    ]));
    assert!(body["contents"].is_array(), "original contents lost: {body}");

    let mut with_own = json!({"safetySettings":[{"category":"X","threshold":"BLOCK_ONLY"}],"contents":[]});
    let original = with_own.clone();
    busbar_translator::gemini::apply_safety_settings(&mut with_own);
    assert_eq!(with_own, original, "existing safetySettings must stay untouched");
}
