//! The reasoning-effort pass on real requests: the body an in-process upstream receives.
#[path = "it/common.rs"]
mod common;

use common::{Env, Reply, Upstream, chat_body, chat_completion};
use serde_json::{Value, json};

/// A connection for `provider` whose upstream answers anything; `base_path` completes the URL.
async fn provider(env: &Env, provider: &str, base_path: &str, extra: Value) -> Upstream {
    let upstream = env.upstream(|_| chat_completion()).await;
    let mut data = json!({
        "apiKey": "sk-test",
        "baseUrl": format!("{}{base_path}", upstream.url),
    });
    data.as_object_mut()
        .unwrap()
        .extend(extra.as_object().cloned().unwrap_or_default());
    env.add_connection_data(&format!("conn-{provider}"), provider, provider, data);
    upstream
}

/// An anthropic-compatible node: the Messages wire, prefix `clx`.
async fn claude_node(env: &Env) -> Upstream {
    let upstream = env.upstream(|_| chat_completion()).await;
    env.add_node(
        "node-claude",
        "anthropic-compatible",
        "Claude node",
        json!({"prefix":"clx","apiType":"anthropic-compatible"}),
    );
    env.add_connection_data(
        "conn-claude",
        "node-claude",
        "Claude node",
        json!({"apiKey":"sk-node","baseUrl":format!("{}/v1/messages", upstream.url)}),
    );
    upstream
}

async fn chat(env: &Env, body: &Value) {
    // The upstream answers a canned reply that need not parse for every wire: only the request matters.
    env.post("/v1/chat/completions", body).await;
}

#[tokio::test]
async fn openai_compatible_gets_reasoning_effort_and_a_clean_model() {
    let env = Env::new();
    let up = provider(&env, "openai", "/chat/completions", json!({})).await;
    chat(&env, &chat_body("openai/gpt-5.5(high)", false)).await;
    let request = up.last();
    let body = request.json();
    assert_eq!(body["model"], "gpt-5.5");
    assert_eq!(body["reasoning_effort"], "high", "{body}");
    assert!(!request.text().contains("(high)"), "{}", request.text());
    assert!(body.get("thinking").is_none() && body.get("reasoning").is_none());
}

#[tokio::test]
async fn max_maps_to_the_levels_the_model_advertises() {
    let env = Env::new();
    let up = provider(&env, "openai", "/chat/completions", json!({})).await;
    chat(&env, &chat_body("openai/gpt-5.5(max)", false)).await;
    assert_eq!(up.last().json()["reasoning_effort"], "xhigh");
}

#[tokio::test]
async fn claude_provider_gets_the_claude_dialect() {
    let env = Env::new();
    let up = claude_node(&env).await;
    chat(&env, &chat_body("clx/claude-sonnet-5(high)", false)).await;
    let body = up.last().json();
    assert_eq!(body["model"], "claude-sonnet-5", "{body}");
    assert_eq!(body["thinking"]["type"], "adaptive", "{body}");
    assert_eq!(body["output_config"]["effort"], "high", "{body}");
    assert!(body.get("reasoning_effort").is_none(), "{body}");
}

#[tokio::test]
async fn claude_budget_model_gets_a_budget() {
    let env = Env::new();
    let up = claude_node(&env).await;
    chat(
        &env,
        &chat_body("clx/claude-haiku-4-5-20251001(medium)", false),
    )
    .await;
    let body = up.last().json();
    assert_eq!(body["thinking"]["type"], "enabled", "{body}");
    assert!(
        body["thinking"]["budget_tokens"].as_i64().unwrap() >= 1024,
        "{body}"
    );
    assert!(
        body["max_tokens"].as_i64().unwrap() > body["thinking"]["budget_tokens"].as_i64().unwrap()
    );
}

#[tokio::test]
async fn gemini_native_gets_a_thinking_config() {
    let env = Env::new();
    let up = provider(
        &env,
        "antigravity",
        "",
        json!({"projectId": "proj-1", "accessToken": "token"}),
    )
    .await;
    chat(
        &env,
        &chat_body("antigravity/gemini-3.1-pro-preview(low)", false),
    )
    .await;
    let request = up.last();
    let text = request.text();
    assert!(!text.contains("(low)"), "{text}");
    let body = request.json();
    let config = body
        .pointer("/request/generationConfig/thinkingConfig")
        .or_else(|| body.pointer("/generationConfig/thinkingConfig"))
        .unwrap_or_else(|| panic!("no thinkingConfig: {body}"));
    assert_eq!(
        config["thinkingLevel"]
            .as_str()
            .map(str::to_lowercase)
            .as_deref(),
        Some("low"),
        "{body}"
    );
}

#[tokio::test]
async fn gemini_openai_endpoint_gets_reasoning_effort() {
    let env = Env::new();
    let up = provider(&env, "gemini", "/chat/completions", json!({})).await;
    chat(
        &env,
        &chat_body("gemini/gemini-3.1-pro-preview(high)", false),
    )
    .await;
    let body = up.last().json();
    assert_eq!(body["model"], "gemini-3.1-pro-preview");
    assert_eq!(body["reasoning_effort"], "high", "{body}");
}

#[tokio::test]
async fn responses_provider_gets_reasoning_object() {
    let env = Env::new();
    let up = env.upstream(|_| Reply::sse("data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"status\":\"completed\",\"output\":[]}}\n\n")).await;
    env.add_connection_data(
        "conn-muse",
        "muse",
        "Muse",
        json!({"apiKey": "sk-muse", "baseUrl": format!("{}/chat/completions", up.url)}),
    );
    chat(
        &env,
        &chat_body("muse/muse-spark-1.3-contributor(low)", false),
    )
    .await;
    let body = up.last().json();
    assert_eq!(body["model"], "muse-spark-1.3-contributor");
    assert_eq!(body["reasoning"]["effort"], "low", "{body}");
    assert!(body.get("reasoning_effort").is_none(), "{body}");
}

#[tokio::test]
async fn responses_client_suffix_reaches_a_chat_provider() {
    let env = Env::new();
    let up = provider(&env, "openai", "/chat/completions", json!({})).await;
    env.post(
        "/v1/responses",
        &json!({"model": "openai/gpt-5.5(high)", "input": "hi"}),
    )
    .await;
    let body = up.last().json();
    assert_eq!(body["model"], "gpt-5.5", "{body}");
    assert_eq!(body["reasoning_effort"], "high", "{body}");
}

#[tokio::test]
async fn claude_client_suffix_reaches_a_chat_provider() {
    let env = Env::new();
    let up = provider(&env, "openai", "/chat/completions", json!({})).await;
    env.post(
        "/v1/messages",
        &common::claude_messages_body("openai/gpt-5.5(medium)", false),
    )
    .await;
    let body = up.last().json();
    assert_eq!(body["model"], "gpt-5.5", "{body}");
    assert_eq!(body["reasoning_effort"], "medium", "{body}");
}

#[tokio::test]
async fn combo_member_suffix_applies_and_request_suffix_outranks_it() {
    let env = Env::new();
    let up = provider(&env, "openai", "/chat/completions", json!({})).await;
    env.add_combo("combo-1", "think", &["openai/gpt-5.5(low)"]);
    chat(&env, &chat_body("think", false)).await;
    let body = up.last().json();
    assert_eq!(body["model"], "gpt-5.5", "{body}");
    assert_eq!(body["reasoning_effort"], "low", "{body}");

    chat(&env, &chat_body("think(high)", false)).await;
    assert_eq!(up.last().json()["reasoning_effort"], "high");
}

#[tokio::test]
async fn suffix_outranks_the_body_and_the_body_alone_is_kept() {
    let env = Env::new();
    let up = provider(&env, "openai", "/chat/completions", json!({})).await;
    let mut body = chat_body("openai/gpt-5.5(high)", false);
    body["reasoning_effort"] = json!("low");
    chat(&env, &body).await;
    assert_eq!(up.last().json()["reasoning_effort"], "high");

    let mut body = chat_body("openai/gpt-5.5", false);
    body["reasoning_effort"] = json!("low");
    chat(&env, &body).await;
    assert_eq!(up.last().json()["reasoning_effort"], "low");
}

#[tokio::test]
async fn none_is_clamped_only_where_the_model_cannot_disable() {
    let env = Env::new();
    let up = provider(&env, "gemini", "/chat/completions", json!({})).await;
    let mut body = chat_body("gemini/gemini-3.1-pro-preview", false);
    body["reasoning_effort"] = json!("none");
    chat(&env, &body).await;
    assert_eq!(up.last().json()["reasoning_effort"], "minimal");

    let env = Env::new();
    let up = provider(&env, "openai", "/chat/completions", json!({})).await;
    chat(&env, &chat_body("openai/gpt-5.5(none)", false)).await;
    assert_eq!(up.last().json()["reasoning_effort"], "none");
}

#[tokio::test]
async fn unsupported_level_is_mapped_onto_an_advertised_one() {
    let env = Env::new();
    let up = provider(&env, "gemini", "/chat/completions", json!({})).await;
    chat(&env, &chat_body("gemini/gemini-4-argon(minimal)", false)).await;
    assert_eq!(up.last().json()["reasoning_effort"], "low");
}

#[tokio::test]
async fn a_request_without_thinking_is_forwarded_untouched() {
    let env = Env::new();
    let up = provider(&env, "openai", "/chat/completions", json!({})).await;
    let mut body = chat_body("openai/gpt-5.5", false);
    body["temperature"] = json!(0.25);
    chat(&env, &body).await;
    let sent = up.last().json();
    assert_eq!(sent["temperature"], 0.25);
    assert_eq!(sent["messages"], body["messages"]);
    for key in [
        "reasoning_effort",
        "reasoning",
        "thinking",
        "max_tokens",
        "thinking_levels",
    ] {
        assert!(sent.get(key).is_none(), "{key} appeared: {sent}");
    }
}

#[tokio::test]
async fn operator_mode_fills_a_gap_but_never_overrides_the_client() {
    let env = Env::new();
    env.patch_settings(json!({"providerThinking": {"openai": {"mode": "low"}}}));
    let up = provider(&env, "openai", "/chat/completions", json!({})).await;
    chat(&env, &chat_body("openai/gpt-5.5", false)).await;
    assert_eq!(up.last().json()["reasoning_effort"], "low");

    let mut body = chat_body("openai/gpt-5.5", false);
    body["reasoning_effort"] = json!("high");
    chat(&env, &body).await;
    assert_eq!(up.last().json()["reasoning_effort"], "high");
}

#[tokio::test]
async fn a_model_named_with_parentheses_still_resolves_by_exact_alias() {
    let env = Env::new();
    let up = provider(&env, "openai", "/chat/completions", json!({})).await;
    env.db
        .with(|connection| {
            connection
                .execute(
                    "INSERT INTO kv(scope, key, value) VALUES('modelAliases', 'my-model(v2)', ?1)",
                    [json!("openai/gpt-4o").to_string()],
                )
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            Ok(())
        })
        .expect("alias");
    chat(&env, &chat_body("my-model(v2)", false)).await;
    assert_eq!(up.last().json()["model"], "gpt-4o");
}
