//! Reasoning / thinking controls as the upstream sees them.
use serde_json::{Value, json};

use crate::common::*;

fn assert_no_reasoning(up: &Upstream) {
    let sent = up.last();
    let wire = sent.json();
    for key in ["reasoning_effort", "thinking", "enable_thinking", "reasoning"] {
        assert!(
            wire.get(key).is_none(),
            "reasoning field {key:?} reached the upstream: {}",
            sent.text()
        );
    }
}

async fn step_request(extra: (&str, Value)) -> (Env, Upstream) {
    let (env, up) = Env::provider().await;
    let mut body = chat_body("deepseek/step-5-preview", false);
    body[extra.0] = extra.1;
    env.post("/v1/chat/completions", &body).await.assert_status(200);
    (env, up)
}

// go: internal/integration/thinking_test.go::TestStepModelOmitsDisabledReasoning
#[tokio::test]
async fn step_model_omits_disabled_reasoning() {
    let (_env, up) = step_request(("reasoning_effort", json!("none"))).await;
    assert_eq!(up.last().model(), "step-5-preview");
    assert_no_reasoning(&up);
}

// go: internal/integration/thinking_test.go::TestStepModelOmitsReasoningEnabledFalse
#[tokio::test]
async fn step_model_omits_reasoning_enabled_false() {
    let (_env, up) = step_request(("reasoning", json!({"enabled": false}))).await;
    assert_no_reasoning(&up);
}

// go: internal/integration/thinking_test.go::TestStepModelMapsReasoningEnabledTrueToAuto
#[tokio::test]
async fn step_model_maps_reasoning_enabled_true_to_auto() {
    let (_env, up) = step_request(("reasoning", json!({"enabled": true}))).await;
    assert_eq!(up.last().json()["reasoning_effort"], "auto");
}

// go: internal/integration/thinking_test.go::TestStepModelClampsMaxToHigh
#[tokio::test]
async fn step_model_clamps_max_to_high() {
    let (_env, up) = step_request(("reasoning_effort", json!("max"))).await;
    assert_eq!(up.last().json()["reasoning_effort"], "high");
}

// go: internal/integration/thinking_test.go::TestSuffixLevelStrippedFromWireModel
#[tokio::test]
async fn suffix_level_stripped_from_wire_model() {
    let (env, up) = Env::provider().await;
    env.post("/v1/chat/completions", &chat_body("deepseek/step-5-preview(none)", false))
        .await
        .assert_status(200);
    let sent = up.last();
    assert_eq!(sent.model(), "step-5-preview", "want the suffix-free model id");
    assert!(
        sent.json().get("reasoning_effort").is_none(),
        "reasoning_effort reached the upstream: {}",
        sent.text()
    );
}

// go: internal/integration/thinking_test.go::TestSuffixLevelApplies
#[tokio::test]
async fn suffix_level_applies() {
    let (env, up) = Env::provider().await;
    env.post(
        "/v1/chat/completions",
        &chat_body("deepseek/deepseek-reasoner(high)", false),
    )
    .await
    .assert_status(200);
    let sent = up.last();
    assert_eq!(sent.model(), "deepseek-reasoner");
    assert_eq!(sent.json()["reasoning_effort"], "high");
}

// go: internal/integration/thinking_test.go::TestProviderThinkingOffOnStepModel
#[tokio::test]
async fn provider_thinking_off_on_step_model() {
    let (env, up) = Env::provider().await;
    env.put(
        "/api/settings",
        &json!({"providerThinking": {"deepseek": {"mode": "off"}}}),
    )
    .await
    .assert_status(200);
    env.post("/v1/chat/completions", &chat_body("deepseek/step-5-preview", false))
        .await
        .assert_status(200);
    let sent = up.last();
    assert!(
        sent.json().get("reasoning_effort").is_none(),
        "reasoning_effort reached the upstream: {}",
        sent.text()
    );
}

// go: internal/integration/thinking_test.go::TestEmptyToolsArrayDropped
#[tokio::test]
async fn empty_tools_array_dropped() {
    let (env, up) = Env::provider().await;
    let mut body = chat_body("deepseek/deepseek-chat", false);
    body["tools"] = json!([]);
    env.post("/v1/chat/completions", &body).await.assert_status(200);
    let sent = up.last();
    assert!(
        sent.json().get("tools").is_none(),
        "empty tools array reached the upstream: {}",
        sent.text()
    );
}

// go: internal/integration/thinking_test.go::TestClaudeUpstreamMapsEffortToThinking
#[tokio::test]
async fn claude_upstream_maps_effort_to_thinking() {
    let env = Env::new();
    let up = env
        .upstream(|_| {
            Reply::json(
                200,
                r#"{"id":"msg_integration","type":"message","role":"assistant","model":"MiniMax-M3","content":[{"type":"text","text":"upstream reply"}],"stop_reason":"end_turn","usage":{"input_tokens":11,"output_tokens":7}}"#,
            )
        })
        .await;
    let data = json!({
        "apiKey": "mcode-access",
        "baseUrl": format!("{}/mavis/api/v1/llm/v1/messages", up.url),
    });
    env.repo
        .create_provider_connection(
            "conn-mcode",
            "minimax-code",
            "oauth",
            "MiniMax Code",
            Some(1),
            data.as_object().expect("data"),
        )
        .expect("create connection");
    let mut body = chat_body("minimax-code/MiniMax-M3", false);
    body["reasoning_effort"] = json!("high");
    env.post("/v1/chat/completions", &body).await.assert_status(200);
    let sent = up.last();
    let wire = sent.json();
    assert!(wire.get("reasoning_effort").is_none(), "reached a Claude upstream: {}", sent.text());
    assert_eq!(wire["thinking"]["type"], "adaptive", "thinking = {}", wire["thinking"]);
    assert_eq!(wire["output_config"]["effort"], "high", "output_config = {}", wire["output_config"]);
}

// go: internal/integration/thinking_test.go::TestSuffixOnAComboNameResolvesAndApplies
#[tokio::test]
async fn suffix_on_a_combo_name_resolves_and_applies() {
    let (env, up) = Env::provider().await;
    env.add_combo("combo-1", "mycombo", &["deepseek/deepseek-v4-pro"]);
    env.post("/v1/chat/completions", &chat_body("mycombo(high)", false))
        .await
        .assert_status(200);
    let sent = up.last();
    assert_eq!(sent.model(), "deepseek-v4-pro", "want the combo member");
    assert_eq!(
        sent.json()["reasoning_effort"],
        "high",
        "the suffix level must reach the upstream: {}",
        sent.text()
    );
}
