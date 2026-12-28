//! What reaches the upstream wire: zai no-op, byte stability, Anthropic tool policy, tool-choice
//! capability, plus the web-fetch route registration.
use crate::common::*;
use crate::util::*;
use busbar_providers::caps::Capabilities;
use serde_json::{Value, json};

// go: internal/integration/zai_noop_test.go::TestZaiLaneLeavesABodyWithoutThinkingAlone
#[tokio::test]
async fn zai_lane_leaves_a_body_without_thinking_alone() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection("glm-1", "glm", "glm", &up, "test-key").await;

    let res = env
        .post("/v1/chat/completions", &chat_body("glm/glm-5.2", false))
        .await;
    res.assert_status(200);
    let sent = up.last();
    let wire = sent.json();
    for key in ["thinking", "reasoning_effort", "enable_thinking", "reasoning"] {
        assert!(
            wire.get(key).is_none(),
            "reasoning field {key:?} reached the upstream: {}",
            sent.text()
        );
    }
}

// go: internal/integration/zai_noop_test.go::TestZaiLaneRejectsAnUnparsableBody
#[tokio::test]
async fn zai_lane_rejects_an_unparsable_body() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection("glm-1", "glm", "glm", &up, "test-key").await;

    let res = env
        .req(axum::http::Method::POST, "/v1/chat/completions")
        .raw("not a request object")
        .send()
        .await;
    assert_ne!(res.status, 200, "a body that is not a request object must not be forwarded");
    assert_eq!(up.count(), 0, "the upstream must not see an unparsable request");
}

async fn assert_stable_forwarding(env: &Env, up: &Upstream, body: &Value, n: usize) {
    let mut first: Option<Vec<u8>> = None;
    for i in 0..n {
        let res = env.post("/v1/chat/completions", body).await;
        assert_eq!(res.status, 200, "request {}/{n}: {}", i + 1, res.trunc());
        let got = up.last().body;
        match &first {
            None => first = Some(got),
            Some(first) => assert_eq!(
                first,
                &got,
                "request {}/{n} forwarded a different body",
                i + 1
            ),
        }
    }
    assert_eq!(up.count(), n, "upstream saw a different number of requests than POSTs");
}

// go: internal/integration/wire_stability_test.go::TestForwardedBodyByteStableAcrossIdenticalRequests
#[tokio::test]
async fn forwarded_body_byte_stable_across_identical_requests() {
    let (env, up) = Env::provider().await;
    let mut body = chat_body("deepseek/step-5-preview", false);
    body["reasoning_effort"] = json!("high");
    assert_stable_forwarding(&env, &up, &body, 50).await;
}

// go: internal/integration/wire_stability_test.go::TestAnthropicLaneBodyByteStableAcrossIdenticalRequests
#[tokio::test]
async fn anthropic_lane_body_byte_stable_across_identical_requests() {
    let env = Env::new();
    let up = env.upstream(|_| claude_messages_reply()).await;
    anthropic_connection(&env, "conn-anthropic", &up);
    let body = json!({
        "model": "claude/claude-sonnet-4-5",
        "messages": [{"role": "user", "content": "hi"}],
        "reasoning_effort": "high",
    });
    assert_stable_forwarding(&env, &up, &body, 50).await;
}

// go: internal/integration/webfetch_route_test.go::TestWebFetchRouteIsRegistered
#[tokio::test]
async fn web_fetch_route_is_registered() {
    let env = Env::new();
    let res = env.post("/v1/web/fetch", &json!({})).await;
    assert_ne!(res.status, 404, "route is not registered: {}", res.trunc());
    assert_eq!(
        res.status, 400,
        "want 400 from the handler's own validation: {}",
        res.trunc()
    );
}

fn tool_choice_of(up: &Upstream) -> Value {
    up.last().json()["tool_choice"].clone()
}

async fn anthropic_policy_fixture() -> (Env, Upstream) {
    let env = Env::new();
    let up = env.upstream(|_| claude_messages_reply()).await;
    anthropic_connection(&env, "conn-anthropic", &up);
    (env, up)
}

// go: internal/integration/anthropic_tool_policy_test.go::TestToolChoicePolicyReachesAnthropicUpstream
#[tokio::test]
async fn tool_choice_policy_reaches_anthropic_upstream() {
    let (env, up) = anthropic_policy_fixture().await;
    let res = env
        .post(
            "/v1/chat/completions",
            &json!({
                "model": "claude/claude-sonnet-4-5",
                "messages": [{"role": "user", "content": "hi"}],
                "tools": [probe_tool()],
                "parallel_tool_calls": false,
            }),
        )
        .await;
    res.assert_status(200);
    let sent = up.last();
    assert!(
        sent.json().get("parallel_tool_calls").is_none(),
        "parallel_tool_calls reached the Claude wire: {}",
        sent.text()
    );
    assert_eq!(
        tool_choice_of(&up)["disable_parallel_tool_use"],
        json!(true),
        "the single-tool-call policy was lost"
    );
}

// go: internal/integration/anthropic_tool_policy_test.go::TestNamedToolChoiceSurvivesTheParallelPolicy
#[tokio::test]
async fn named_tool_choice_survives_the_parallel_policy() {
    let (env, up) = anthropic_policy_fixture().await;
    let res = env
        .post(
            "/v1/chat/completions",
            &json!({
                "model": "claude/claude-sonnet-4-5",
                "messages": [{"role": "user", "content": "hi"}],
                "tools": [probe_tool()],
                "tool_choice": {"type": "function", "function": {"name": "probe"}},
                "parallel_tool_calls": false,
            }),
        )
        .await;
    res.assert_status(200);
    let choice = tool_choice_of(&up);
    assert_eq!(choice["type"], "tool", "tool_choice = {choice}");
    assert_eq!(choice["name"], "probe", "tool_choice = {choice}");
    assert_eq!(choice["disable_parallel_tool_use"], json!(true));
}

// go: internal/integration/anthropic_tool_policy_test.go::TestToolChoiceNoneReachesAnthropicUpstream
#[tokio::test]
async fn tool_choice_none_reaches_anthropic_upstream() {
    let (env, up) = anthropic_policy_fixture().await;
    let res = env
        .post(
            "/v1/chat/completions",
            &json!({
                "model": "claude/claude-sonnet-4-5",
                "messages": [{"role": "user", "content": "hi"}],
                "tools": [probe_tool()],
                "tool_choice": "none",
            }),
        )
        .await;
    res.assert_status(200);
    let choice = tool_choice_of(&up);
    assert!(!choice.is_null(), "tool_choice was dropped on the way to Claude");
    assert_eq!(choice["type"], "none");
}

// go: internal/integration/toolchoice_capability_test.go::TestDeclaredForcedToolChoiceRelaxesPins
#[tokio::test]
async fn declared_forced_tool_choice_relaxes_pins() {
    let named = json!({"type": "function", "function": {"name": "probe"}});
    let cases: [(&str, Value, Value); 4] = [
        ("named pin becomes auto", named, json!("auto")),
        ("hosted pin becomes auto", json!({"type": "web_search"}), json!("auto")),
        ("required passes through", json!("required"), json!("required")),
        ("auto passes through", json!("auto"), json!("auto")),
    ];
    for (name, tool_choice, want) in cases {
        let env = Env::new();
        let up = env.upstream(|_| chat_completion()).await;
        env.add_connection("conn-temporary", "nous", "Temporary", &up, "sk-nous")
            .await;
        // Process-wide registry: a model name no other test shares.
        let model = unique("temporary-model");
        busbar_providers::custom_caps::set_custom_model_caps(
            "nous",
            &model,
            Capabilities {
                forced_tool_choice: Some(false),
                ..Capabilities::default()
            },
        );
        let res = env
            .post(
                "/v1/chat/completions",
                &json!({
                    "model": format!("nous/{model}"),
                    "messages": [{"role": "user", "content": "hi"}],
                    "tool_choice": tool_choice,
                    "tools": [probe_tool()],
                }),
            )
            .await;
        res.assert_status(200);
        assert_eq!(
            up.last().json()["tool_choice"],
            want,
            "{name}: tool_choice on the wire (body: {})",
            up.last().text()
        );
    }
}

// go: internal/integration/toolchoice_capability_test.go::TestRejectedToolChoiceRetriesWithoutDeclaration
#[tokio::test]
async fn rejected_tool_choice_retries_without_declaration() {
    let env = Env::new();
    let up = env
        .upstream(|req| {
            if req.n == 1 {
                Reply::json(
                    400,
                    r#"{"error":{"code":"unsupported_tool_choice","message":"This model supports only tool_choice \"auto\", \"required\" or \"none\""}}"#,
                )
            } else {
                chat_completion()
            }
        })
        .await;
    env.add_connection(
        "conn-temporary-reactive",
        "nous",
        "Temporary Reactive",
        &up,
        "sk-nous",
    )
    .await;
    let model = unique("reactive-model");
    env.add_combo(
        "combo-temporary-reactive",
        "temporary-combo",
        &[&format!("nous/{model}")],
    );
    let res = env
        .post(
            "/v1/chat/completions",
            &json!({
                "model": "temporary-combo",
                "messages": [{"role": "user", "content": "hi"}],
                "tools": [probe_tool()],
                "tool_choice": {"type": "function", "function": {"name": "probe"}},
            }),
        )
        .await;
    res.assert_status(200);
    assert_eq!(up.count(), 2, "want one refusal plus one rewritten replay");
    assert_eq!(
        up.last().json()["tool_choice"],
        "auto",
        "replay body: {}",
        up.last().text()
    );
}
