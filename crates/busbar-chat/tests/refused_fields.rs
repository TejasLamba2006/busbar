//! Request fields a provider refuses, seen on the wire.

mod common;
use common::{Reply, call, fixture, spawn_mock};
use serde_json::{Value, json};

/// The body the upstream receives for one request.
async fn sent(provider: &str, model: &str, path: &str) -> Value {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let fixture = fixture();
    let url = format!("{}/v1/chat/completions", upstream.url);
    let data = json!({"apiKey": "sk-fake", "baseUrl": url, "allowPrivateNetworking": true});
    fixture.insert_conn(provider, "c", 0, &data.to_string());
    let body = json!({"model": format!("{provider}/{model}"), "max_tokens": 900, "temperature": 0.3,
        "messages": [{"role": "user", "content": "hi"}]});
    call(&fixture.app(), path, &body).await;
    let bodies = upstream.bodies.lock();
    bodies.first().cloned().unwrap_or_else(|| panic!("{provider}/{model}: nothing was sent"))
}

// Busbar 1 `paramSupport.js`: { provider: "github", match: /gpt-5\.4/i, drop: ["temperature"] }.
#[tokio::test]
async fn github_gets_no_temperature_for_gpt_5_4() {
    for path in ["/chat/completions", "/messages"] {
        for model in ["gpt-5.4", "gpt-5.4-mini"] {
            let body = sent("github", model, path).await;
            assert!(body.get("temperature").is_none(), "{model} {path}: {body}");
        }
        let other = sent("github", "gpt-5-mini", path).await;
        assert_eq!(other["temperature"], 0.3, "{path}");
    }
}

// Busbar 1 `paramSupport.js`: Claude refuses `temperature`, GPT-5.6 and newer every value but 1.
#[tokio::test]
async fn the_opencode_lanes_send_no_temperature_a_model_refuses() {
    for path in ["/chat/completions", "/messages", "/responses"] {
        for (provider, model) in [
            ("opencode-go", "claude-haiku-5-5"),
            ("opencode-go", "gpt-6-luna"),
            ("opencode-zen", "claude-sonnet-5"),
            ("opencode-zen", "gpt-5.6-sol"),
        ] {
            let body = sent(provider, model, path).await;
            assert!(body.get("temperature").is_none(), "{provider}/{model} {path}: {body}");
        }
        let other = sent("opencode-go", "glm-5.3", path).await;
        assert_eq!(other["temperature"], 0.3, "{path}");
    }
}
