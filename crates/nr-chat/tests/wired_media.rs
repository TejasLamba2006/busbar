//! Media in a request's history, through the real chat route: old-turn media no candidate can
//! serve is stripped, and a plain model that cannot see an image is switched to the vision pool.

mod common;

use common::{Reply, call, fixture, spawn_mock};
use serde_json::json;

fn old_image_history() -> serde_json::Value {
    json!({"model": "deepseek/deepseek-chat", "messages": [
        {"role": "user", "content": [
            {"type": "text", "text": "what is this"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
        ]},
        {"role": "assistant", "content": "a cat"},
        {"role": "user", "content": "now write a poem"},
    ]})
}

/// A text-only model never sees an earlier turn's image: the upstream would answer 400 for it.
#[tokio::test]
async fn old_turn_media_is_stripped_for_a_text_only_model() {
    let up = spawn_mock(|_, _| Reply::ok("poem")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 1, &up.url);
    let (status, _, body) = call(&f.app(), "/chat/completions", &old_image_history()).await;
    assert_eq!(status, 200, "{body}");
    let sent = up.bodies.lock()[0].to_string();
    assert!(!sent.contains("image_url"), "{sent}");
    assert!(sent.contains("now write a poem"), "{sent}");
}

/// With a vision model in the pool the history is served as the client sent it.
#[tokio::test]
async fn old_turn_media_is_kept_when_a_candidate_can_see_it() {
    let up = spawn_mock(|_, _| Reply::ok("poem")).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-1", 1, &up.url);
    let mut body = old_image_history();
    body["model"] = json!("openai/gpt-4o");
    let (status, _, text) = call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{text}");
    assert!(up.bodies.lock()[0].to_string().contains("image_url"));
}

/// An image sent to a plain text-only model pulls in the vision pool, like it does for a combo.
#[tokio::test]
async fn a_plain_text_model_is_switched_to_the_vision_pool_for_an_image() {
    let text = spawn_mock(|_, _| Reply::ok("text")).await;
    let vision = spawn_mock(|_, _| Reply::ok("vision")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-text", 1, &text.url);
    f.upstream_conn("openai", "conn-vision", 1, &vision.url);
    f.raw_settings(r#"{"capacityAdapter":{"vision":{"enabled":true,"models":["openai/gpt-4o"]}}}"#);
    let body = json!({"model": "deepseek/deepseek-chat", "messages": [{"role": "user", "content": [
        {"type": "text", "text": "what is this"},
        {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
    ]}]});
    let (status, _, out) = call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!((vision.hits(), text.hits()), (1, 0));
}

// go: internal/handlers/chat/fallback_claude_body_test.go::TestClaudeBodyForNonClaudeUpstreamConvertsToolRoundTrip
// go: internal/handlers/chat/fallback_claude_body_test.go::TestClaudeBodyForNonClaudeUpstreamKeepsOperatorSystemPrompt
/// A Messages client's tool round trip reaches a later non-Claude combo member as Chat
/// Completions tool turns: the model sees its own tool output.
#[tokio::test]
async fn a_claude_body_reaches_a_later_chat_member_with_its_tool_output() {
    let first = spawn_mock(|_, _| Reply::json(503, r#"{"error":{"message":"down"}}"#)).await;
    let second = spawn_mock(|_, _| Reply::ok("done")).await;
    let f = fixture();
    f.upstream_conn("openai-compatible-fba", "conn-a", 0, &first.url);
    f.upstream_conn("openai-compatible-fbb", "conn-b", 1, &second.url);
    f.combo(
        "shapes",
        &["openai-compatible-fba/m-a", "openai-compatible-fbb/m-b"],
        "fallback",
    );
    let body = json!({"model": "shapes", "max_tokens": 64, "system": "OPERATOR-RULES-CANARY", "messages": [
        {"role": "user", "content": "Check the repo."},
        {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_01", "name": "Bash", "input": {"command": "git status"}}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_01", "content": "NEEDLE-TOKEN"}]},
    ], "tools": [{"name": "Bash", "description": "run", "input_schema": {"type": "object"}}]});
    let (status, _, out) = call(&f.app(), "/messages", &body).await;
    assert_eq!(status, 200, "{out}");
    let sent = second.bodies.lock()[0].clone();
    assert!(sent.to_string().contains("NEEDLE-TOKEN"), "{sent}");
    assert!(sent.to_string().contains("OPERATOR-RULES-CANARY"), "{sent}");
    assert!(
        sent["messages"]
            .as_array()
            .is_some_and(|messages| messages.iter().any(|m| m["role"] == "tool")),
        "{sent}"
    );
}
