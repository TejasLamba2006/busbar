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
