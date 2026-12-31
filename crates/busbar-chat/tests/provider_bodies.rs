//! Bodies a provider refuses or bills in full, seen on the wire. Found by sending the same
//! requests through Busbar 1 and Busbar 2.

mod common;
use common::{Reply, call, fixture, spawn_mock};
use serde_json::{Value, json};

/// The body the upstream receives for `body`, sent to `path` with the model `provider/model`.
async fn sent(provider: &str, model: &str, path: &str, mut body: Value) -> Value {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let fixture = fixture();
    let data = json!({"apiKey": "sk-fake", "baseUrl": upstream.url, "allowPrivateNetworking": true});
    fixture.insert_conn(provider, "c", 0, &data.to_string());
    body["model"] = json!(format!("{provider}/{model}"));
    call(&fixture.app(), path, &body).await;
    let bodies = upstream.bodies.lock();
    bodies.first().cloned().unwrap_or_else(|| panic!("{provider}/{model}: nothing was sent"))
}

fn hi() -> Value {
    json!([{"role": "user", "content": "hi"}])
}

#[tokio::test]
async fn github_claude_gets_the_tool_choice_as_an_object() {
    let tools = json!([{"name": "run", "description": "Run it", "input_schema": {"type": "object", "properties": {}}}]);
    for (choice, want) in [
        (json!({"type": "auto"}), json!({"type": "auto"})),
        (json!({"type": "none"}), json!({"type": "none"})),
        // Opus 5.5 takes no forced tool.
        (json!({"type": "tool", "name": "run"}), json!({"type": "auto"})),
        (
            json!({"type": "any", "disable_parallel_tool_use": true}),
            json!({"type": "auto", "disable_parallel_tool_use": true}),
        ),
    ] {
        let body = json!({"max_tokens": 900, "messages": hi(), "tools": tools, "tool_choice": choice});
        let sent = sent("github", "claude-opus-5.5", "/messages", body).await;
        assert_eq!(sent["tool_choice"], want, "{choice}");
    }
}

#[tokio::test]
async fn claude_before_4_6_gets_a_thinking_budget_in_place_of_adaptive() {
    for (provider, model) in [
        ("anthropic", "claude-sonnet-4-5-20250929"),
        ("anthropic", "claude-opus-4-5"),
        ("anthropic", "claude-haiku-4-5"),
        ("github", "claude-sonnet-4.5"),
    ] {
        for (effort, budget) in [("low", 1_024), ("high", 24_576)] {
            let body = json!({"max_tokens": 8_000, "messages": hi(), "thinking": {"type": "adaptive"}, "output_config": {"effort": effort}});
            let sent = sent(provider, model, "/messages", body).await;
            assert_eq!(sent["thinking"], json!({"type": "enabled", "budget_tokens": budget}), "{model} {effort}");
            assert!(sent["max_tokens"].as_i64() > Some(budget), "{model} {effort}: {sent}");
            assert!(sent.get("output_config").is_none(), "{model} {effort}: {sent}");
        }
    }
    // The highest effort stays within the 64,000 tokens the model can write.
    let body = json!({"max_tokens": 8_000, "messages": hi(), "thinking": {"type": "adaptive"}, "output_config": {"effort": "max"}});
    let sent_max = sent("anthropic", "claude-sonnet-4-5-20250929", "/messages", body).await;
    assert_eq!((&sent_max["max_tokens"], &sent_max["thinking"]["budget_tokens"]), (&json!(64_000), &json!(62_976)));
    let body = json!({"max_tokens": 8_000, "messages": hi(), "thinking": {"type": "adaptive"}, "output_config": {"effort": "high"}});
    let newer = sent("anthropic", "claude-sonnet-4-6", "/messages", body).await;
    assert_eq!(newer["thinking"], json!({"type": "adaptive"}));
    assert_eq!(newer["output_config"], json!({"effort": "high"}));
}
