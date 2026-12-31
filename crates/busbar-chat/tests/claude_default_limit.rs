//! The answer limit Claude gets when the client sets none, seen on the wire.

mod common;
use common::{Reply, call, fixture, spawn_mock};
use serde_json::{Value, json};

/// The `max_tokens` the upstream receives for one request.
async fn sent(provider: &str, model: &str, path: &str, own: Option<i64>, effort: Option<&str>) -> Value {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let fixture = fixture();
    let data = json!({"apiKey": "sk-ant-oat01-fake", "baseUrl": format!("{}/v1/messages", upstream.url), "allowPrivateNetworking": true});
    fixture.insert_conn(provider, "c", 0, &data.to_string());
    let mut body = json!({"model": format!("{provider}/{model}"), "messages": [{"role": "user", "content": "hi"}]});
    if path == "/responses" {
        body = json!({"model": body["model"], "input": "hi"});
        if let Some(effort) = effort {
            body["reasoning"] = json!({"effort": effort});
        }
    } else if let Some(effort) = effort {
        body["reasoning_effort"] = json!(effort);
    }
    if let Some(own) = own {
        body[if path == "/responses" { "max_output_tokens" } else { "max_tokens" }] = json!(own);
    }
    call(&fixture.app(), path, &body).await;
    let bodies = upstream.bodies.lock();
    let body = bodies.first().unwrap_or_else(|| panic!("{provider}/{model}: nothing was sent"));
    body["max_tokens"].clone()
}

#[tokio::test]
async fn claude_gets_64000_tokens_when_the_client_sets_no_limit() {
    for path in ["/chat/completions", "/responses"] {
        for (provider, model) in [
            ("anthropic", "claude-sonnet-5-5"),
            ("anthropic-compatible-x", "a-model-of-my-own"),
            ("github", "claude-haiku-4.5"),
            ("opencode-go", "claude-haiku-5-5"),
            ("opencode-zen", "claude-sonnet-5"),
            ("minimax-code", "minimax-m3"),
        ] {
            for effort in [None, Some("low"), Some("high")] {
                let limit = sent(provider, model, path, None, effort).await;
                assert_eq!(limit, 64_000, "{provider}/{model} {path} {effort:?}");
            }
            assert_eq!(sent(provider, model, path, Some(900), None).await, 900, "{provider}/{model} {path}");
        }
        assert_eq!(sent("anthropic", "claude-opus-5-5(low)", path, None, None).await, 64_000, "{path}");
        let limit = sent("anthropic", "claude-opus-4-20250514", path, None, Some("max")).await;
        assert_eq!(limit, 32_000, "{path}");
    }
}
