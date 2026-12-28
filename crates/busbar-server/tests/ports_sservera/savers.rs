//! Token-saver wiring through the real router: tool dedup, compaction, exact prompt cache,
//! the global system prompt.
use crate::common::*;
use crate::util::*;
use serde_json::{Value, json};

fn dedup_body() -> Value {
    let content: String = (0..60)
        .map(|i| format!("build step {i} completed with detailed diagnostic output line\n"))
        .collect();
    let call = |id: &str| {
        json!({"role": "assistant", "tool_calls": [{
            "id": id, "type": "function",
            "function": {"name": "bash", "arguments": "{\"command\":\"make build\"}"},
        }]})
    };
    json!({
        "model": "deepseek/deepseek-chat",
        "stream": false,
        "messages": [
            {"role": "user", "content": "run the build twice"},
            call("call_1"),
            {"role": "tool", "tool_call_id": "call_1", "name": "bash", "content": content},
            call("call_2"),
            {"role": "tool", "tool_call_id": "call_2", "name": "bash", "content": content},
        ],
    })
}

// go: internal/integration/tool_dedup_test.go::TestChatWithoutToolDedupForwardsRepeatsIntact
#[tokio::test]
async fn chat_without_tool_dedup_forwards_repeats_intact() {
    let (env, up) = Env::provider().await;
    env.post("/v1/chat/completions", &dedup_body())
        .await
        .assert_status(200);
    let sent = up.last();
    assert_eq!(sent.path, "/chat/completions");
    let contents = tool_contents(&sent.body);
    assert_eq!(contents.len(), 2, "tool messages: {}", sent.text());
    assert_eq!(contents[0], contents[1], "with the saver off both repeats must reach the upstream intact");
    assert!(
        !sent.text().contains("duplicate tool output"),
        "no stub may appear with the saver off"
    );
}

// go: internal/integration/tool_dedup_test.go::TestChatWithToolDedupFoldsRepeats
#[tokio::test]
async fn chat_with_tool_dedup_folds_repeats() {
    let (env, up) = Env::provider().await;
    env.patch_settings(json!({"toolDedupEnabled": true}));
    let res = env.post("/v1/chat/completions", &dedup_body()).await;
    res.assert_status(200);
    let sent = up.last();
    let contents = tool_contents(&sent.body);
    assert_eq!(contents.len(), 2, "tool messages: {}", sent.text());
    assert!(
        !contents[0].contains("duplicate tool output"),
        "the first occurrence must stay intact"
    );
    assert!(
        contents[1].contains("duplicate tool output") && contents[1].contains("sha256 "),
        "the repeat was not replaced by a reference: {}",
        &contents[1][..contents[1].len().min(160)]
    );
    assert!(
        contents[1].len() < contents[0].len() / 2,
        "the reference must be meaningfully smaller than the payload it replaces: {} vs {}",
        contents[1].len(),
        contents[0].len()
    );
    assert_eq!(
        sent.json()["messages"].as_array().map_or(0, Vec::len),
        5,
        "upstream must receive the original 5 messages"
    );
    assert!(res.text().contains("upstream reply"), "{}", res.trunc());
}

const COMPACT_WINDOW: i64 = 8000;

async fn compact_fixture() -> (Env, Upstream) {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_node(
        "node-compact",
        "openai-compatible",
        "Compact Node",
        json!({"prefix": "cmp", "apiType": "openai-compatible"}),
    );
    env.add_connection_data(
        "conn-compact",
        "node-compact",
        "Compact",
        json!({"apiKey": "sk-compact", "baseUrl": up.chat_url()}),
    );
    let declared = json!({
        "providerAlias": "node-compact", "id": "small-window", "type": "llm",
        "name": "small-window", "contextWindow": COMPACT_WINDOW, "maxOutput": 1024,
    });
    env.repo
        .set_kv("customModels", "node-compact|small-window|llm", &declared.to_string())
        .expect("declare custom model");
    env.get("/v1/models").await.assert_status(200);
    (env, up)
}

fn compact_body() -> Value {
    let big = "diagnostic line from the old build log, padded to be a real payload\n".repeat(700);
    let call = |id: &str| {
        json!({"role": "assistant", "tool_calls": [{
            "id": id, "type": "function",
            "function": {"name": "bash", "arguments": "{\"command\":\"make build\"}"},
        }]})
    };
    json!({
        "model": "cmp/small-window",
        "stream": false,
        "messages": [
            {"role": "user", "content": "run the build twice and compare"},
            call("c1"),
            {"role": "tool", "tool_call_id": "c1", "name": "bash", "content": big},
            call("c2"),
            {"role": "tool", "tool_call_id": "c2", "name": "bash", "content": big},
            {"role": "user", "content": "compare the two runs"},
        ],
    })
}

// go: internal/integration/token_saver_wiring_test.go::TestChatWithoutCompactForwardsAgedHistoryIntact
#[tokio::test]
async fn chat_without_compact_forwards_aged_history_intact() {
    let (env, up) = compact_fixture().await;
    env.post("/v1/chat/completions", &compact_body())
        .await
        .assert_status(200);
    let contents = tool_contents(&up.last().body);
    assert_eq!(contents.len(), 2);
    assert!(
        !contents[0].contains("output compacted"),
        "no stub may appear with the saver off"
    );
}

// go: internal/integration/token_saver_wiring_test.go::TestChatWithCompactFoldsAgedHistory
#[tokio::test]
async fn chat_with_compact_folds_aged_history() {
    let (env, up) = compact_fixture().await;
    env.patch_settings(json!({"compactEnabled": true}));
    env.post("/v1/chat/completions", &compact_body())
        .await
        .assert_status(200);
    let contents = tool_contents(&up.last().body);
    assert_eq!(contents.len(), 2);
    assert!(
        contents[0].contains("output compacted"),
        "the aged tool output must reach the upstream folded: {}",
        &contents[0][..contents[0].len().min(200)]
    );
    assert_ne!(contents[1], contents[0], "the protected tail must stay byte-for-byte what the client sent");
    assert!(
        !contents[1].contains("output compacted"),
        "the recent turn must never be folded"
    );
}

fn capital_body(country: &str) -> Value {
    json!({
        "model": "deepseek/deepseek-chat",
        "stream": false,
        "messages": [{"role": "user", "content": format!("what is the capital of {country}?")}],
    })
}

// go: internal/integration/token_saver_wiring_test.go::TestExactPromptCacheServesRepeatWithoutSemanticCache
#[tokio::test]
async fn exact_prompt_cache_serves_repeat_without_semantic_cache() {
    let (env, up) = Env::provider().await;
    env.patch_settings(json!({"promptCacheEnabled": true}));
    let first = env.post("/v1/chat/completions", &capital_body("France")).await;
    first.assert_status(200);
    assert_ne!(first.header("x-prompt-cache"), "exact", "the first request cannot be a cache hit");

    let second = env.post("/v1/chat/completions", &capital_body("France")).await;
    second.assert_status(200);
    assert_eq!(second.header("x-prompt-cache"), "exact", "identical repeat");
    assert_eq!(up.count(), 1, "the identical repeat was not served from the cache");

    let third = env.post("/v1/chat/completions", &capital_body("Germany")).await;
    third.assert_status(200);
    assert_ne!(third.header("x-prompt-cache"), "exact", "a different request must not hit the exact cache");
    assert_eq!(up.count(), 2, "the changed request never reached the provider");
}

// go: internal/integration/token_saver_wiring_test.go::TestNoResponseCacheByDefault
#[tokio::test]
async fn no_response_cache_by_default() {
    let (env, up) = Env::provider().await;
    let body = json!({
        "model": "deepseek/deepseek-chat",
        "stream": false,
        "messages": [{"role": "user", "content": "ping"}],
    });
    for _ in 0..2 {
        let res = env.post("/v1/chat/completions", &body).await;
        res.assert_status(200);
        assert_eq!(res.header("x-prompt-cache"), "", "both caches off");
    }
    assert_eq!(up.count(), 2, "no caching by default");
}

// go: internal/integration/token_saver_wiring_test.go::TestExactPromptCacheActivatesFromDashboardWithoutRestart
#[tokio::test]
async fn exact_prompt_cache_activates_from_dashboard_without_restart() {
    let (env, up) = Env::provider().await;
    env.put("/api/settings", &json!({"promptCacheEnabled": true}))
        .await
        .assert_status(200);
    let body = json!({
        "model": "deepseek/deepseek-chat",
        "stream": false,
        "messages": [{"role": "user", "content": "toggle me on, then repeat me"}],
    });
    env.post("/v1/chat/completions", &body).await.assert_status(200);
    let second = env.post("/v1/chat/completions", &body).await;
    second.assert_status(200);
    assert_eq!(
        second.header("x-prompt-cache"),
        "exact",
        "the switch flipped through the dashboard must arm the cache in the running process"
    );
    assert_eq!(up.count(), 1, "the identical repeat was not served from the cache");
}

// go: internal/integration/system_prompt_test.go::TestSystemPromptSettingsAndOrdering
#[tokio::test]
async fn system_prompt_settings_and_ordering() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-sys", "deepseek", "System Prompt Test", &up, "sk-sys")
        .await;
    env.put(
        "/api/settings",
        &json!({
            "systemPromptEnabled": true,
            "systemPromptPrefix": "INTEGRATION_PREFIX",
            "systemPromptSuffix": "INTEGRATION_SUFFIX",
        }),
    )
    .await
    .assert_status(200);
    env.post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", false))
        .await
        .assert_status(200);
    let req = up.last().json();
    let messages = req["messages"].as_array().expect("upstream messages");
    assert!(!messages.is_empty(), "upstream messages empty: {req}");
    let content = messages[0]["content"].as_str().unwrap_or_default();
    assert!(content.starts_with("INTEGRATION_PREFIX"), "system prompt {content:?} must start with the prefix");
    assert!(content.ends_with("INTEGRATION_SUFFIX"), "system prompt {content:?} must end with the suffix");
}
