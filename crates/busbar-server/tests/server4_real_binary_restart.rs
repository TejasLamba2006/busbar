//! State the gateway must carry across a process restart: settings, keys, connections, cooldowns,
//! usage and Gemini thought signatures.

#[path = "server4_real/harness.rs"]
mod harness;

use std::time::Duration;

use harness::{Boot, Reply, Upstream, common};
use serde_json::{Value, json};

fn bearer(request: &harness::UpReq) -> String {
    request.header("authorization")
}

#[tokio::test]
async fn restart_keeps_settings_keys_cooldowns_and_usage() {
    let dir = tempfile::tempdir().expect("data dir");
    let upstream = Upstream::start(|request| {
        if bearer(request) == "Bearer sk-limited" {
            Reply::json(429, r#"{"error":{"message":"rate limit exceeded"}}"#).header("retry-after", "600")
        } else {
            common::chat_completion()
        }
    })
    .await;

    let mut first = Boot::new(dir.path()).start().await;
    first.login().await;
    let (key_id, key) = first.create_key("survivor").await;
    let limited = first
        .create_connection("deepseek", "Limited", "sk-limited", &upstream.chat_url(), 1)
        .await;
    first.create_connection("deepseek", "Healthy", "sk-healthy", &upstream.chat_url(), 2).await;
    let (status, body) = first
        .send_json(reqwest::Method::PUT, "/api/settings", &json!({"appName": "Restart Probe"}))
        .await;
    assert_eq!(status, 200, "save settings: {body}");
    let response = first.chat(&key, "deepseek/deepseek-chat", false).await;
    assert_eq!(response.status(), 200);
    let usage = first
        .eventually("usage before restart", Duration::from_secs(10), async || {
            let (_, stats) = first.get_json("/api/usage/stats?period=all").await;
            (stats["totalRequests"].as_i64().unwrap_or(0) >= 1).then_some(stats)
        })
        .await;
    first.stop().await;

    let mut second = Boot::new(dir.path()).start().await;
    second.login().await;
    let (_, keys) = second.get_json("/api/keys").await;
    let row = keys
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == key_id.as_str()))
        .unwrap_or_else(|| panic!("key lost across restart: {keys}"));
    assert!(row["usedTokens"].as_i64().unwrap_or(0) >= 18, "key spend lost across restart: {row}");
    let (_, settings) = second.get_json("/api/settings").await;
    assert_eq!(settings["appName"], "Restart Probe", "settings lost across restart");
    let (_, list) = second.get_json("/api/connections").await;
    let rows = list["connections"].as_array().or_else(|| list.as_array()).expect("connection list");
    let limited_row = rows.iter().find(|row| row["id"] == limited.as_str()).expect("limited connection");
    assert!(
        !limited_row["rateLimitedUntil"].as_str().unwrap_or_default().is_empty(),
        "cooldown lost across restart: {limited_row}"
    );
    let (_, stats) = second.get_json("/api/usage/stats?period=all").await;
    assert_eq!(stats["totalRequests"], usage["totalRequests"], "usage history changed across restart");

    let before = upstream.count();
    let response = second.chat(&key, "deepseek/deepseek-chat", false).await;
    assert_eq!(response.status(), 200, "old key must work after restart");
    let tried: Vec<String> = upstream.requests()[before..].iter().map(bearer).collect();
    assert_eq!(tried, ["Bearer sk-healthy"], "cooldown must still skip the limited account");
    second.stop().await;
}

/// Sends the follow-up turn and returns the body the upstream received for it.
async fn replay(proc: &harness::Proc, upstream: &Upstream, follow_up: &Value) -> String {
    let before = upstream.count();
    let response = proc
        .client
        .post(proc.url("/v1/chat/completions"))
        .bearer_auth("sk-gem-client")
        .json(follow_up)
        .send()
        .await
        .expect("follow-up turn");
    assert_eq!(response.status(), 200, "follow-up turn");
    upstream.requests()[before..].last().expect("upstream saw the follow-up").text()
}

fn gemini_tool_call_reply(signature: &str) -> Reply {
    let part = json!({
        "functionCall": {"name": "get_weather", "args": {"city": "Oslo"}, "id": "call_sig_1"},
        "thoughtSignature": signature,
    });
    let event = json!({"response": {
        "candidates": [{"content": {"role": "model", "parts": [part]}, "finishReason": "STOP"}],
        "usageMetadata": {"promptTokenCount": 9, "candidatesTokenCount": 4, "totalTokenCount": 13},
    }});
    Reply::sse(&format!("data: {event}\n\n"))
}

// A signature minted by one process is replayed to Gemini by the next one.
#[tokio::test]
async fn thought_signature_survives_a_restart() {
    const SIGNATURE: &str = "c2lnbmF0dXJlLWZyb20tZmlyc3QtcHJvY2Vzcy0xMjM0NTY3ODkwYWJjZGVm";
    let dir = tempfile::tempdir().expect("data dir");
    let upstream = Upstream::start(|request| {
        if request.text().contains("tool-result-marker") {
            Reply::json(
                200,
                r#"{"response":{"candidates":[{"content":{"role":"model","parts":[{"text":"done"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":1,"totalTokenCount":10}}}"#,
            )
        } else {
            gemini_tool_call_reply(SIGNATURE)
        }
    })
    .await;
    let base = format!("{}/v1internal", upstream.url);
    let seed_base = base.clone();
    harness::seed(dir.path(), move |repo| {
        let data = json!({
            "accessToken": "gem-access", "refreshToken": "gem-refresh", "expiresAt": "2099-01-01T00:00:00Z",
            "projectId": "proj-1", "baseUrl": seed_base,
        });
        repo.create_provider_connection(
            "gem-conn",
            "gemini-cli",
            "oauth",
            "Gemini",
            Some(1),
            data.as_object().expect("object"),
        )
        .expect("seed gemini connection");
        repo.create_api_key(busbar_db::repo::CreateApiKeyParams {
            id: "k-gem".into(),
            key: "sk-gem-client".into(),
            name: Some("gem".into()),
            machine_id: Some("m".into()),
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("seed key");
    });
    let tools = json!([{"type": "function", "function": {
        "name": "get_weather", "description": "weather", "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
    }}]);
    let ask = json!({
        "model": "gemini-cli/gemini-2.5-pro",
        "messages": [{"role": "user", "content": "weather in Oslo?"}],
        "tools": tools,
        "stream": true,
    });

    let follow_up = json!({
        "model": "gemini-cli/gemini-2.5-pro",
        "messages": [
            {"role": "user", "content": "weather in Oslo?"},
            {"role": "assistant", "content": null, "tool_calls": [{
                "id": "call_sig_1", "type": "function",
                "function": {"name": "get_weather", "arguments": "{\"city\":\"Oslo\"}"}
            }]},
            {"role": "tool", "tool_call_id": "call_sig_1", "content": "tool-result-marker"},
        ],
        "tools": tools,
    });
    let mut first = Boot::new(dir.path()).start().await;
    let response = first
        .client
        .post(first.url("/v1/chat/completions"))
        .bearer_auth("sk-gem-client")
        .json(&ask)
        .send()
        .await
        .expect("first turn");
    let status = response.status();
    let text = response.text().await.expect("first turn body");
    assert_eq!(status, 200, "first turn: {text}; {}", first.diagnostics());
    assert!(text.contains(SIGNATURE), "stream must carry the signature in the call id: {text}");
    let live = busbar_db::repo::Repo::new(harness::open_db(dir.path()));
    let mut written = false;
    for _ in 0..60 {
        written = live.load_thought_signatures(100).expect("load signatures").iter().any(|row| row.signature == SIGNATURE);
        if written {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(written, "signature not written while the server runs; stderr:\n{}", first.stderr());
    drop(live);
    // Control: the same process replays it from memory.
    let sent = replay(&first, &upstream, &follow_up).await;
    let keys: Vec<String> = busbar_db::repo::Repo::new(harness::open_db(dir.path()))
        .load_thought_signatures(100)
        .expect("signatures")
        .into_iter()
        .map(|row| format!("{} [{}]", row.key, row.family))
        .collect();
    assert!(
        sent.contains(SIGNATURE),
        "even the running process did not replay the signature (stored keys {keys:?}): {}",
        &sent[..sent.len().min(400)]
    );
    first.stop().await;

    let repo = busbar_db::repo::Repo::new(harness::open_db(dir.path()));
    let rows = repo.load_thought_signatures(100).expect("load signatures");
    assert!(
        rows.iter().any(|row| row.signature == SIGNATURE),
        "signature never reached the database after a clean stop: {} rows; stderr:\n{}",
        rows.len(),
        first.stderr()
    );
    drop(repo);

    // Second process: the client replays the tool call under its bare id, as clients that strip
    // the `__ts__` suffix do; the stored signature must come back from disk.
    let mut second = Boot::new(dir.path()).start().await;
    let sent = replay(&second, &upstream, &follow_up).await;
    assert!(
        sent.contains(SIGNATURE),
        "restarted process did not replay the stored thought signature: {sent}"
    );
    second.stop().await;
}
