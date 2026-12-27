//! `claude` (OAuth accounts) and `anthropic` (API key) speak Anthropic Messages: the request an
//! in-process upstream receives and the reply each client wire gets back.
//!
//! The real host never gets a request. A connection carries an edge relay
//! (`providerSpecificData.vercelRelayUrl`, the production relay lane) naming the fake upstream,
//! so the router still sees the official `https://api.anthropic.com/v1/messages` endpoint and
//! the fake receives it in `x-relay-target` / `x-relay-path`, as a relay would.
#[path = "it/common.rs"]
mod common;

use axum::http::Method;
use common::{Env, Reply, UpReq, Upstream, chat_body, claude_messages_body};
use serde_json::{Value, json};

const OAUTH_TOKEN: &str = "oauth-access-token";
const API_KEY: &str = "sk-ant-api03-test";
const MODEL: &str = "claude-sonnet-4-5";

const TEXT_REPLY: &str = r#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"text","text":"upstream reply"}],"stop_reason":"end_turn","usage":{"input_tokens":10,"output_tokens":7,"cache_read_input_tokens":5,"cache_creation_input_tokens":3}}"#;
const TOOL_REPLY: &str = r#"{"id":"msg_2","type":"message","role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"text","text":"checking"},{"type":"tool_use","id":"toolu_01","name":"get_weather","input":{"city":"Paris"}}],"stop_reason":"tool_use","usage":{"input_tokens":20,"output_tokens":9}}"#;

fn sse(events: &[(&str, Value)]) -> Reply {
    let body: String = events
        .iter()
        .map(|(name, data)| format!("event: {name}\ndata: {data}\n\n"))
        .collect();
    Reply::sse(&body)
}

fn text_stream() -> Reply {
    sse(&[
        ("message_start", json!({"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":MODEL,"content":[],"stop_reason":null,"usage":{"input_tokens":10,"output_tokens":1,"cache_read_input_tokens":5,"cache_creation_input_tokens":3}}})),
        ("content_block_start", json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}})),
        ("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"streamed "}})),
        ("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"reply"}})),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        ("message_delta", json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":7}})),
        ("message_stop", json!({"type":"message_stop"})),
    ])
}

fn tool_stream() -> Reply {
    sse(&[
        ("message_start", json!({"type":"message_start","message":{"id":"msg_2","type":"message","role":"assistant","model":MODEL,"content":[],"stop_reason":null,"usage":{"input_tokens":20,"output_tokens":1}}})),
        ("content_block_start", json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_01","name":"get_weather","input":{}}})),
        ("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"city\":"}})),
        ("content_block_delta", json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"Paris\"}"}})),
        ("content_block_stop", json!({"type":"content_block_stop","index":0})),
        ("message_delta", json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":9}})),
        ("message_stop", json!({"type":"message_stop"})),
    ])
}

/// An OAuth `claude` account: only an access token, far from expiry so nothing refreshes it.
fn oauth_account(env: &Env, up: &Upstream, extra: Value) {
    let mut data = json!({
        "accessToken": OAUTH_TOKEN,
        "expiresAt": "2099-01-01T00:00:00Z",
        "allowPrivateNetworking": true,
        "providerSpecificData": {"vercelRelayUrl": up.url},
    });
    data.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap_or_default());
    env.repo
        .create_provider_connection("conn-oauth", "claude", "oauth", "Claude", Some(1), data.as_object().unwrap())
        .expect("oauth connection");
}

/// An API-key `anthropic` account.
fn key_account(env: &Env, up: &Upstream) {
    env.add_connection_data(
        "conn-key",
        "anthropic",
        "Anthropic",
        json!({"apiKey": API_KEY, "allowPrivateNetworking": true, "providerSpecificData": {"vercelRelayUrl": up.url}}),
    );
}

/// What the relay was asked to reach: the official host and the exact path and query.
fn relayed(request: &UpReq) -> (String, String) {
    (request.header("x-relay-target"), request.header("x-relay-path"))
}

fn assert_oauth_auth(request: &UpReq) {
    assert_eq!(request.header("authorization"), format!("Bearer {OAUTH_TOKEN}"));
    assert_eq!(request.header("x-api-key"), "", "an OAuth token must not ride x-api-key");
    assert_eq!(relayed(request), ("https://api.anthropic.com".into(), "/v1/messages?beta=true".into()));
    assert_eq!(request.header("anthropic-version"), "2023-06-01");
    assert!(!request.header("anthropic-beta").is_empty());
}

fn assert_key_auth(request: &UpReq) {
    assert_eq!(request.header("x-api-key"), API_KEY);
    assert_eq!(request.header("authorization"), "", "an API key must not also send Authorization");
    assert_eq!(relayed(request), ("https://api.anthropic.com".into(), "/v1/messages".into()));
    assert_eq!(request.header("anthropic-version"), "2023-06-01");
}

fn weather_tool() -> Value {
    json!({"type":"function","function":{"name":"get_weather","description":"Weather","parameters":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}}})
}

#[tokio::test]
async fn messages_client_oauth_keeps_claude_body_and_reply() {
    let env = Env::new();
    let up = env.upstream(|_| Reply::json(200, TEXT_REPLY)).await;
    oauth_account(&env, &up, json!({}));
    let res = env.post("/v1/messages", &claude_messages_body(&format!("claude/{MODEL}"), false)).await;
    res.assert_status(200);
    let request = up.last();
    assert_oauth_auth(&request);
    let body = request.json();
    assert_eq!(body["model"], MODEL, "{body}");
    assert_eq!(body["max_tokens"], 512);
    assert!(body["system"].to_string().contains("be terse"), "{body}");
    assert_eq!(body["messages"][0]["role"], "user");
    assert!(body.get("choices").is_none() && body["messages"].as_array().unwrap().len() == 1);
    let reply = res.json();
    assert_eq!(reply["type"], "message", "{reply}");
    assert_eq!(reply["content"][0]["text"], "upstream reply");
    assert_eq!(reply["usage"]["cache_read_input_tokens"], 5);
}

#[tokio::test]
async fn messages_client_api_key_uses_x_api_key() {
    let env = Env::new();
    let up = env.upstream(|_| Reply::json(200, TEXT_REPLY)).await;
    key_account(&env, &up);
    let res = env.post("/v1/messages", &claude_messages_body(&format!("anthropic/{MODEL}"), false)).await;
    res.assert_status(200);
    let request = up.last();
    assert_key_auth(&request);
    assert_eq!(request.json()["model"], MODEL);
    assert_eq!(res.json()["content"][0]["text"], "upstream reply");
}

#[tokio::test]
async fn messages_client_streams_claude_events_for_both_account_kinds() {
    for oauth in [true, false] {
        let env = Env::new();
        let up = env.upstream(|_| text_stream()).await;
        let model = if oauth {
            oauth_account(&env, &up, json!({}));
            format!("claude/{MODEL}")
        } else {
            key_account(&env, &up);
            format!("anthropic/{MODEL}")
        };
        let res = env.post("/v1/messages", &claude_messages_body(&model, true)).await;
        res.assert_status(200);
        let request = up.last();
        if oauth { assert_oauth_auth(&request) } else { assert_key_auth(&request) }
        assert_eq!(request.json()["stream"], true);
        let text = res.text();
        for want in ["event: message_start", "event: content_block_delta", "streamed ", "event: message_stop"] {
            assert!(text.contains(want), "oauth={oauth} missing {want:?} in {text}");
        }
        assert!(!text.contains("[DONE]") && !text.contains("chat.completion"), "{text}");
    }
}

#[tokio::test]
async fn messages_client_on_a_custom_base_url_keeps_claude_body_and_key_auth() {
    // Go keeps the Claude body whatever the base URL is; the OAuth header and the beta query
    // belong to Anthropic's own endpoint only.
    let env = Env::new();
    let up = env.upstream(|_| Reply::json(200, TEXT_REPLY)).await;
    oauth_account(&env, &up, json!({"baseUrl": format!("{}/proxy/v1/messages", up.url), "providerSpecificData": {}}));
    let res = env.post("/v1/messages", &claude_messages_body(&format!("claude/{MODEL}"), false)).await;
    res.assert_status(200);
    let request = up.last();
    assert_eq!(request.path, "/proxy/v1/messages");
    assert_eq!(request.query, "");
    assert_eq!(request.header("x-api-key"), OAUTH_TOKEN);
    assert_eq!(request.json()["messages"][0]["role"], "user");
    assert_eq!(res.json()["type"], "message");
}

#[tokio::test]
async fn caller_beta_flags_are_merged_once() {
    let env = Env::new();
    let up = env.upstream(|_| Reply::json(200, TEXT_REPLY)).await;
    key_account(&env, &up);
    let res = env
        .req(Method::POST, "/v1/messages")
        .json(&claude_messages_body(&format!("anthropic/{MODEL}"), false))
        .header("anthropic-beta", "context-1m-2025-08-07")
        .send()
        .await;
    res.assert_status(200);
    let beta = up.last().header("anthropic-beta");
    let flags: Vec<&str> = beta.split(',').map(str::trim).collect();
    assert_eq!(flags.iter().filter(|flag| **flag == "context-1m-2025-08-07").count(), 1, "{beta}");
    assert!(flags.contains(&"prompt-caching-scope-2026-01-05"), "{beta}");
}

#[tokio::test]
async fn chat_client_non_streaming_tool_call_round_trip() {
    let env = Env::new();
    let up = env.upstream(|request| {
        if request.json()["messages"].as_array().is_some_and(|messages| messages.len() > 1) {
            Reply::json(200, TEXT_REPLY)
        } else {
            // A subscription account cloaks the client's tools (Go `cloakClaudeTools`): the model
            // answers with the suffixed name and the client gets its own back.
            Reply::json(200, &TOOL_REPLY.replace("get_weather", "get_weather_ide"))
        }
    }).await;
    oauth_account(&env, &up, json!({}));
    let first = json!({
        "model": format!("claude/{MODEL}"),
        "messages": [
            {"role":"system","content":"be terse"},
            {"role":"user","content":"Weather in Paris?"},
            {"role":"user","content":"Be quick."}
        ],
        "tools": [weather_tool()],
    });
    let res = env.post("/v1/chat/completions", &first).await;
    res.assert_status(200);
    let request = up.last();
    assert_oauth_auth(&request);
    let sent = request.json();
    assert_eq!(sent["model"], MODEL, "{sent}");
    assert!(sent["system"].to_string().contains("be terse"), "{sent}");
    assert!(sent["max_tokens"].as_u64().unwrap_or(0) > 0, "{sent}");
    let messages = sent["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1, "consecutive user turns merge: {sent}");
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["content"].as_array().map(Vec::len), Some(2), "{sent}");
    assert!(messages.iter().all(|message| message["role"] != "system"));
    assert_eq!(sent["tools"][0]["name"], "get_weather_ide", "{sent}");
    assert_eq!(sent["tools"][0]["input_schema"]["required"][0], "city", "{sent}");
    assert!(sent["tools"][0].get("function").is_none(), "{sent}");

    let reply = res.json();
    let choice = &reply["choices"][0];
    assert_eq!(choice["finish_reason"], "tool_calls", "{reply}");
    let call = &choice["message"]["tool_calls"][0];
    assert_eq!(call["id"], "toolu_01");
    assert_eq!(call["function"]["name"], "get_weather");
    assert_eq!(serde_json::from_str::<Value>(call["function"]["arguments"].as_str().unwrap()).unwrap(), json!({"city":"Paris"}));

    let second = json!({
        "model": format!("claude/{MODEL}"),
        "messages": [
            {"role":"user","content":"Weather in Paris?"},
            choice["message"].clone(),
            {"role":"tool","tool_call_id":"toolu_01","content":"18C and sunny"}
        ],
        "tools": [weather_tool()],
    });
    let res = env.post("/v1/chat/completions", &second).await;
    res.assert_status(200);
    let sent = up.last().json();
    let messages = sent["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3, "{sent}");
    assert_eq!(messages[1]["role"], "assistant");
    assert!(messages[1]["content"].as_array().unwrap().iter().any(|block| block["type"] == "tool_use" && block["id"] == "toolu_01"), "{sent}");
    assert_eq!(messages[2]["role"], "user");
    assert_eq!(messages[2]["content"][0]["type"], "tool_result", "{sent}");
    assert_eq!(messages[2]["content"][0]["tool_use_id"], "toolu_01");
    let reply = res.json();
    assert_eq!(reply["choices"][0]["message"]["content"], "upstream reply", "{reply}");
    assert_eq!(reply["choices"][0]["finish_reason"], "stop");
}

#[tokio::test]
async fn chat_client_streaming_text_and_tool_call() {
    let env = Env::new();
    let up = env.upstream(|request| {
        if request.json().get("tools").is_some() { tool_stream() } else { text_stream() }
    }).await;
    key_account(&env, &up);
    let res = env.post("/v1/chat/completions", &chat_body(&format!("anthropic/{MODEL}"), true)).await;
    res.assert_status(200);
    assert_key_auth(&up.last());
    assert_eq!(up.last().json()["stream"], true);
    let text = res.text();
    assert!(text.contains("chat.completion.chunk") && text.contains("streamed "), "{text}");
    assert!(text.contains("\"finish_reason\":\"stop\""), "{text}");
    assert!(text.trim_end().ends_with("data: [DONE]"), "{text}");
    assert!(!text.contains("message_start"), "{text}");

    let mut body = chat_body(&format!("anthropic/{MODEL}"), true);
    body["tools"] = json!([weather_tool()]);
    let res = env.post("/v1/chat/completions", &body).await;
    res.assert_status(200);
    let text = res.text();
    assert!(text.contains("toolu_01") && text.contains("get_weather"), "{text}");
    assert!(text.contains("\"finish_reason\":\"tool_calls\""), "{text}");
    let arguments: String = common::sse_data_lines(&text)
        .iter()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|chunk| chunk.pointer("/choices/0/delta/tool_calls/0/function/arguments").and_then(Value::as_str).map(str::to_owned))
        .collect();
    assert_eq!(serde_json::from_str::<Value>(&arguments).unwrap(), json!({"city":"Paris"}), "{text}");
}

#[tokio::test]
async fn chat_client_on_a_custom_base_url_stays_chat_completions() {
    // Go converts only for Anthropic's own endpoint; any other base URL gets the Chat body as is.
    let env = Env::new();
    let up = env.upstream(|_| common::chat_completion()).await;
    env.add_connection_data(
        "conn-key",
        "anthropic",
        "Anthropic",
        json!({"apiKey": API_KEY, "baseUrl": format!("{}/v1/chat/completions", up.url)}),
    );
    let res = env.post("/v1/chat/completions", &chat_body(&format!("anthropic/{MODEL}"), false)).await;
    res.assert_status(200);
    let request = up.last();
    assert_eq!(request.path, "/v1/chat/completions");
    assert!(request.json().get("system").is_none());
    assert_eq!(request.json()["messages"][0]["role"], "user");
    assert_eq!(res.json()["choices"][0]["message"]["content"], "upstream reply");
}

#[tokio::test]
async fn responses_client_gets_a_responses_reply() {
    let env = Env::new();
    let up = env.upstream(|_| Reply::json(200, TEXT_REPLY)).await;
    key_account(&env, &up);
    let body = json!({"model": format!("anthropic/{MODEL}"), "instructions": "be terse", "input": "hello"});
    let res = env.post("/v1/responses", &body).await;
    res.assert_status(200);
    let request = up.last();
    assert_key_auth(&request);
    let sent = request.json();
    assert!(sent["system"].to_string().contains("be terse"), "{sent}");
    assert_eq!(sent["messages"][0]["role"], "user", "{sent}");
    assert!(sent.get("input").is_none(), "{sent}");
    let reply = res.json();
    assert_eq!(reply["object"], "response", "{reply}");
    assert!(reply.to_string().contains("upstream reply"), "{reply}");
}

#[tokio::test]
async fn responses_client_streams_responses_events() {
    let env = Env::new();
    let up = env.upstream(|_| text_stream()).await;
    key_account(&env, &up);
    let body = json!({"model": format!("anthropic/{MODEL}"), "input": "hello", "stream": true});
    let res = env.post("/v1/responses", &body).await;
    res.assert_status(200);
    assert_eq!(up.last().json()["stream"], true);
    let text = res.text();
    assert!(text.contains("response.output_text.delta") && text.contains("streamed "), "{text}");
    assert!(text.contains("response.completed"), "{text}");
    assert!(!text.contains("message_start"), "{text}");
}

#[tokio::test]
async fn upstream_errors_keep_status_and_message() {
    for (status, kind, message) in [
        (429, "rate_limit_error", "slow down, account is rate limited"),
        (400, "invalid_request_error", "max_tokens: must be greater than 0"),
    ] {
        for (path, body) in [
            ("/v1/messages", claude_messages_body(&format!("anthropic/{MODEL}"), false)),
            ("/v1/chat/completions", chat_body(&format!("anthropic/{MODEL}"), false)),
        ] {
            let env = Env::new();
            let envelope = json!({"type":"error","error":{"type":kind,"message":message}}).to_string();
            let up = env.upstream(move |_| Reply::json(status, &envelope)).await;
            key_account(&env, &up);
            let res = env.post(path, &body).await;
            assert_eq!(res.status, status, "{path}: {}", res.trunc());
            assert!(res.text().contains(message), "{path} {status}: {}", res.trunc());
        }
    }
}

#[tokio::test]
async fn usage_records_cache_read_and_write_tokens() {
    for stream in [false, true] {
        let env = Env::new();
        let up = env.upstream(move |_| if stream { text_stream() } else { Reply::json(200, TEXT_REPLY) }).await;
        oauth_account(&env, &up, json!({}));
        let res = env.post("/v1/messages", &claude_messages_body(&format!("claude/{MODEL}"), stream)).await;
        res.assert_status(200);
        let rows = env.usage_rows().await;
        assert_eq!(rows.len(), 1, "stream={stream}");
        let row = &rows[0];
        assert_eq!(row.provider, "claude");
        // Claude reports the cached and written tokens apart from input_tokens: 10 + 5 + 3.
        assert_eq!((row.prompt_tokens, row.completion_tokens), (18, 7), "stream={stream}");
        let tokens: Value = serde_json::from_str(&row.tokens).unwrap();
        assert_eq!(tokens["cached_tokens"], 5, "{tokens}");
        assert_eq!(tokens["cache_creation_input_tokens"], 3, "{tokens}");
    }
}

#[tokio::test]
async fn chat_client_usage_keeps_the_cache_counters() {
    let env = Env::new();
    let up = env.upstream(|_| Reply::json(200, TEXT_REPLY)).await;
    key_account(&env, &up);
    let res = env.post("/v1/chat/completions", &chat_body(&format!("anthropic/{MODEL}"), false)).await;
    res.assert_status(200);
    assert_eq!(res.json()["usage"]["prompt_tokens"], 18, "{}", res.trunc());
    let rows = env.usage_rows().await;
    assert_eq!((rows[0].prompt_tokens, rows[0].completion_tokens), (18, 7));
    let tokens: Value = serde_json::from_str(&rows[0].tokens).unwrap();
    assert_eq!((tokens["cached_tokens"].as_i64(), tokens["cache_creation_input_tokens"].as_i64()), (Some(5), Some(3)));
}

fn messages_with(extra: Value) -> Value {
    let mut body = claude_messages_body(&format!("anthropic/{MODEL}"), false);
    body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    body
}

#[tokio::test]
async fn native_messages_params_anthropic_refuses_are_dropped() {
    let env = Env::new();
    let up = env.upstream(|_| Reply::json(200, TEXT_REPLY)).await;
    key_account(&env, &up);
    let body = messages_with(json!({
        "top_k": 40,
        "top_p": 0.5,
        "temperature": 0.7,
        "thinking": {"type": "enabled", "budget_tokens": 1024},
        "tool_choice": {"type": "any", "disable_parallel_tool_use": true},
        "tools": [{"name":"get_weather","description":"Weather","input_schema":{"type":"object","properties":{}}}],
    }));
    env.post("/v1/messages", &body).await.assert_status(200);
    let sent = up.last().json();
    assert!(sent.get("top_k").is_none(), "{sent}");
    assert!(sent.get("top_p").is_none(), "low top_p under thinking: {sent}");
    assert!(sent.get("temperature").is_none(), "Claude models reject temperature: {sent}");
    // A forced pin under thinking is either relaxed to auto (keeping the parallel flag) or the
    // thinking block goes; the pair never reaches Anthropic together.
    let pinned = matches!(sent["tool_choice"]["type"].as_str(), Some("any" | "tool"));
    assert!(!(pinned && sent.get("thinking").is_some()), "{sent}");
    if sent["tool_choice"]["type"] == "auto" {
        assert_eq!(sent["tool_choice"]["disable_parallel_tool_use"], true, "{sent}");
    }
}

#[tokio::test]
async fn native_messages_request_that_needs_no_cleanup_passes_unchanged() {
    let env = Env::new();
    let up = env.upstream(|_| Reply::json(200, TEXT_REPLY)).await;
    key_account(&env, &up);
    let body = messages_with(json!({
        "top_p": 0.99,
        "tool_choice": {"type": "auto"},
        "tools": [{"name":"get_weather","description":"Weather","input_schema":{"type":"object","properties":{}}}],
    }));
    env.post("/v1/messages", &body).await.assert_status(200);
    let sent = up.last().json();
    assert_eq!(sent["top_p"], 0.99, "{sent}");
    assert_eq!(sent["tool_choice"], json!({"type": "auto"}), "{sent}");
    assert!(sent.get("thinking").is_none() && sent.get("temperature").is_none(), "{sent}");
}

#[tokio::test]
async fn caller_anthropic_version_wins_over_the_default() {
    for (path, body) in [
        ("/v1/messages", claude_messages_body(&format!("anthropic/{MODEL}"), false)),
        ("/v1/chat/completions", chat_body(&format!("anthropic/{MODEL}"), false)),
    ] {
        let env = Env::new();
        let up = env.upstream(|_| Reply::json(200, TEXT_REPLY)).await;
        key_account(&env, &up);
        env.req(Method::POST, path)
            .json(&body)
            .header("anthropic-version", "2024-10-22")
            .send()
            .await
            .assert_status(200);
        assert_eq!(up.last().header("anthropic-version"), "2024-10-22", "{path}");
    }
}

#[tokio::test]
async fn count_tokens_estimates_a_claude_body() {
    let env = Env::new();
    let body = json!({"system":"abcd","messages":[{"role":"user","content":"abcdefgh"}]});
    let res = env.post("/v1/messages/count_tokens", &body).await;
    res.assert_status(200);
    // Go: (4 + 8 characters + 3) / 4.
    assert_eq!(res.json()["input_tokens"], 3);
}

#[tokio::test]
async fn cache_anchors_follow_the_configured_ttl() {
    let body = {
        let mut body = claude_messages_body(&format!("anthropic/{MODEL}"), false);
        body["tools"] = json!([{"name":"get_weather","description":"Weather","input_schema":{"type":"object","properties":{}}}]);
        body
    };
    for (setting, want) in [(None, json!({"type":"ephemeral"})), (Some("1h"), json!({"type":"ephemeral","ttl":"1h"}))] {
        let env = Env::new();
        if let Some(ttl) = setting {
            env.patch_settings(json!({"claudeCacheTtl": ttl}));
        }
        let up = env.upstream(|_| Reply::json(200, TEXT_REPLY)).await;
        key_account(&env, &up);
        env.post("/v1/messages", &body).await.assert_status(200);
        let sent = up.last().json();
        assert_eq!(sent["tools"][0]["cache_control"], want, "ttl {setting:?}: {sent}");
    }
}

/// Gemini's OpenAI-compatible wire: the empty-completion check reads the Chat reply, before it
/// is converted for a Messages or Responses client.
async fn gemini_wire(reply: &'static str) -> (Env, Upstream) {
    let env = Env::new();
    let up = env.upstream(move |_| Reply::json(200, reply)).await;
    env.add_connection_data(
        "conn-gemini",
        "gemini",
        "Gemini",
        json!({"apiKey": "sk-gemini", "baseUrl": format!("{}/v1beta/openai/chat/completions", up.url)}),
    );
    (env, up)
}

const GEMINI_MODEL: &str = "gemini/gemini-2.5-flash";

fn gemini_requests() -> [(&'static str, Value); 3] {
    [
        ("/v1/chat/completions", chat_body(GEMINI_MODEL, false)),
        ("/v1/messages", claude_messages_body(GEMINI_MODEL, false)),
        ("/v1/responses", json!({"model": GEMINI_MODEL, "input": "hello"})),
    ]
}

#[tokio::test]
async fn gemini_completion_reaches_every_client_wire() {
    let (env, _up) = gemini_wire(common::CHAT_COMPLETION_JSON).await;
    let [chat, messages, responses] = gemini_requests();
    let reply = env.post(chat.0, &chat.1).await;
    reply.assert_status(200);
    assert_eq!(reply.json()["choices"][0]["message"]["content"], "upstream reply");
    let reply = env.post(messages.0, &messages.1).await;
    reply.assert_status(200);
    assert_eq!(reply.json()["content"][0]["text"], "upstream reply", "{}", reply.trunc());
    let reply = env.post(responses.0, &responses.1).await;
    reply.assert_status(200);
    assert!(reply.text().contains("upstream reply"), "{}", reply.trunc());
}

#[tokio::test]
async fn an_empty_gemini_completion_is_a_502_for_every_client_wire() {
    let (env, _up) = gemini_wire(r#"{"id":"x","object":"chat.completion","model":"gemini-2.5-flash","choices":[]}"#).await;
    for (path, body) in gemini_requests() {
        let reply = env.post(path, &body).await;
        assert_eq!(reply.status, 502, "{path}: {}", reply.trunc());
    }
}
