mod common;

use axum::http::StatusCode;
use common::{Reply, call, chat, fixture, spawn_mock};

// go: internal/handlers/chat/combo_fallback_chain_test.go::TestComboFallbackChain_Success
#[tokio::test]
async fn fallback_chain_uses_configured_next_combo() {
    let primary =
        spawn_mock(|_, _| Reply::json(503, r#"{"error":{"message":"primary unavailable"}}"#)).await;
    let fallback = spawn_mock(|_, _| Reply::ok("fallback answered")).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-primary", 0, &primary.url);
    f.upstream_conn("deepseek", "conn-fallback", 0, &fallback.url);
    f.combo("primary-combo", &["openai/gpt-4o"], "fallback");
    f.combo("fallback-combo", &["deepseek/deepseek-chat"], "fallback");
    f.raw_settings(r#"{"comboStrategies":{"primary-combo":{"strategy":"fallback","fallbackCombos":["fallback-combo"]}}}"#);
    let (status, headers, body) = call(&f.app(), "/chat/completions", &chat("primary-combo")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("fallback answered"), "{body}");
    assert_eq!(
        headers
            .get("x-busbar-combo")
            .and_then(|value| value.to_str().ok()),
        Some("fallback-combo")
    );
}

// go: internal/handlers/chat/combo_fallback_chain_test.go::TestComboFallbackChain_NonRetryable400
#[tokio::test]
async fn fallback_chain_does_not_fall_through_request_error() {
    let primary = spawn_mock(|_, _| {
        Reply::json(
            400,
            r#"{"error":{"message":"bad request model not supported"}}"#,
        )
    })
    .await;
    let fallback = spawn_mock(|_, _| Reply::ok("must not be served")).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-primary", 0, &primary.url);
    f.upstream_conn("deepseek", "conn-fallback", 0, &fallback.url);
    f.combo("primary-combo", &["openai/gpt-4o"], "fallback");
    f.combo("fallback-combo", &["deepseek/deepseek-chat"], "fallback");
    f.raw_settings(r#"{"comboStrategies":{"primary-combo":{"strategy":"fallback","fallbackCombos":["fallback-combo"]}}}"#);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("primary-combo")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(fallback.hits(), 0);
}

// go: internal/handlers/chat/combo_fallback_chain_test.go::TestNestedComboExpansion_AndCyclePrevention
#[test]
fn nested_combo_expands_and_cycles_reject() {
    let f = fixture();
    f.combo("sub2", &["openai/gpt-4o"], "fallback");
    f.combo("sub1", &["sub2"], "fallback");
    f.combo("root-combo", &["sub1"], "fallback");
    let target = busbar_chat::resolution::resolve_model(&f.state, "root-combo").expect("root combo");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("openai", "gpt-4o")
    );
    f.combo("comboA", &["comboB"], "fallback");
    f.combo("comboB", &["comboA"], "fallback");
    assert!(busbar_chat::resolution::resolve_model(&f.state, "comboA").is_err());
}

// go: internal/handlers/chat/combo_fallback_chain_test.go::TestComboFallbackChain_MultiFallback_A_to_B_to_C
#[tokio::test]
async fn fallback_chain_tries_later_sibling_after_intermediate_failure() {
    let first =
        spawn_mock(|_, _| Reply::json(503, r#"{"error":{"message":"server A unavailable"}}"#))
            .await;
    let second =
        spawn_mock(|_, _| Reply::json(503, r#"{"error":{"message":"server B unavailable"}}"#))
            .await;
    let third = spawn_mock(|_, _| Reply::ok("answered by combo C")).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-a", 0, &first.url);
    f.upstream_conn("groq", "conn-b", 0, &second.url);
    f.upstream_conn("deepseek", "conn-c", 0, &third.url);
    f.combo("combo-a", &["openai/gpt-4o"], "fallback");
    f.combo("combo-b", &["groq/qwen"], "fallback");
    f.combo("combo-c", &["deepseek/deepseek-chat"], "fallback");
    f.raw_settings(r#"{"comboStrategies":{"combo-a":{"strategy":"fallback","fallbackCombos":["combo-b","combo-c"]},"combo-b":{"strategy":"fallback"}}}"#);
    let (status, headers, body) = call(&f.app(), "/chat/completions", &chat("combo-a")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("answered by combo C"), "{body}");
    assert_eq!(
        headers
            .get("x-busbar-combo")
            .and_then(|value| value.to_str().ok()),
        Some("combo-c")
    );
}
