//! The answer limit a GPT model or a Command Code model gets when the client sets none, seen on the wire.

mod common;
use common::{Reply, call, fixture, spawn_mock};
use serde_json::{Value, json};

/// The limit the upstream receives for one request, whatever its name there.
async fn sent(provider: &str, model: &str, path: &str, own: Option<i64>, effort: &str) -> Option<i64> {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let fixture = fixture();
    let data = json!({"apiKey": "sk-fake", "baseUrl": format!("{}/v1/chat/completions", upstream.url), "allowPrivateNetworking": true});
    fixture.insert_conn(provider, "c", 0, &data.to_string());
    let responses = path == "/responses";
    let mut body = json!({"model": format!("{provider}/{model}")});
    if responses {
        body["input"] = json!("hi");
    } else {
        body["messages"] = json!([{"role": "user", "content": "hi"}]);
    }
    if !effort.starts_with('(') {
        body[if responses { "reasoning" } else { "reasoning_effort" }] =
            if responses { json!({"effort": effort}) } else { json!(effort) };
    } else {
        body["model"] = json!(format!("{provider}/{model}{effort}"));
    }
    if let Some(own) = own {
        body[if responses { "max_output_tokens" } else { "max_tokens" }] = json!(own);
    }
    call(&fixture.app(), path, &body).await;
    let bodies = upstream.bodies.lock();
    let body = bodies.first().unwrap_or_else(|| panic!("{provider}/{model}: nothing was sent"));
    let body = body.get("params").unwrap_or(body);
    ["max_tokens", "max_completion_tokens", "max_output_tokens"]
        .iter()
        .find_map(|field| body.get(*field).and_then(Value::as_i64))
}

#[tokio::test]
async fn an_effort_cuts_no_answer_of_gpt_or_command_code() {
    for path in ["/chat/completions", "/responses", "/messages"] {
        for effort in ["low", "(low)"] {
            for (provider, model) in [
                ("openai", "gpt-6-luna"),
                ("github", "gpt-6-sol"),
                ("commandcode-goat", "deepseek/deepseek-v4-pro"),
            ] {
                assert_eq!(sent(provider, model, path, None, effort).await, None, "{provider}/{model} {path} {effort}");
            }
        }
        // Command Code's own format always carries a limit.
        let limit = sent("commandcode", "deepseek/deepseek-v4-flash", path, None, "(low)").await;
        assert_eq!(limit, Some(64_000), "{path}");
        assert_eq!(sent("openai", "gpt-6-luna", path, Some(9_000), "low").await, Some(9_000), "{path}");
    }
}
