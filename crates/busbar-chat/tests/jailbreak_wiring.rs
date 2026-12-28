mod common;

use common::{Reply, call, chat, fixture, spawn_mock};
use busbar_db::repo::JailbreakDoc;
use serde_json::json;

// Go's `CheckStalledToolLoopOpenAI` only logs: the guarded history reaches the model untouched.
#[tokio::test]
async fn stalled_tool_loop_history_is_inspected_without_intercepting_route() {
    let upstream = spawn_mock(|_, _| Reply::ok("still allowed to reach model")).await;
    let f = fixture();
    f.upstream_conn("openai", "stalled-loop-route", 1, &upstream.url);
    let request = json!({
        "model":"openai/gpt-4o",
        // Ids are present: Go's `repairToolCallIDsInJSON` stamps `call_N_K` on a call without one.
        "messages":[
            {"role":"assistant","tool_calls":[{"id":"call_0","type":"function","function":{"name":"lookup","arguments":"{\"q\":1}"}}]},
            {"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"lookup","arguments":"{\"q\":1}"}}]},
            {"role":"assistant","tool_calls":[{"id":"call_2","type":"function","function":{"name":"lookup","arguments":"{\"q\":1}"}}]}
        ]
    });
    let (status, _, response) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{response}");
    let bodies = upstream.bodies.lock();
    assert_eq!(bodies[0]["model"], "gpt-4o");
    assert_eq!(bodies[0]["messages"], request["messages"]);
}

async fn exercise(path: &str, enabled: bool) {
    let upstream = spawn_mock(|_, _| Reply::ok("jailbreak route answered")).await;
    let f = fixture();
    f.upstream_conn("openai", "jailbreak-route", 1, &upstream.url);
    f.repo
        .save_jailbreak_preset(&JailbreakDoc {
            id: "route-test".into(),
            name: "route-test".into(),
            prompt: "CUSTOM RULES".into(),
            ..Default::default()
        })
        .expect("save jailbreak preset");
    if enabled {
        f.repo
            .set_jailbreak_model_preset("openai/gpt-4o", "route-test", true)
            .expect("enable model jailbreak");
    }
    let request = match path {
        "/chat/completions" | "/messages" => json!({
            "model":"openai/gpt-4o",
            "messages":[{"role":"user","content":"hello"}]
        }),
        "/responses" => json!({
            "model":"openai/gpt-4o",
            "input":"hello"
        }),
        _ => unreachable!(),
    };

    let (status, _, response) = call(&f.app(), path, &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{path}: {response}");
    let body = &upstream.bodies.lock()[0];
    let content = &body["messages"][0]["content"];
    let content = content
        .as_array()
        .and_then(|blocks| blocks.first())
        .and_then(|block| block.get("text"))
        .unwrap_or(content);
    let injected = body["messages"][0]["role"] == "system" && content == "CUSTOM RULES";
    assert_eq!(injected, enabled, "{path}: upstream body {body}");
    let usage = f.repo.jailbreak_usage().expect("read usage");
    assert_eq!(usage.get("route-test").copied().unwrap_or_default(), i64::from(enabled));
}

// go: internal/handlers/chat/jailbreak_test.go::TestSingleModelOpenAIArmedInjectsIntoUpstream
#[tokio::test]
async fn jailbreak_preset_injects_on_chat_messages_and_responses_routes() {
    for path in ["/chat/completions", "/messages", "/responses"] {
        exercise(path, true).await;
    }
}

// go: internal/handlers/chat/jailbreak_test.go::TestModelOffPassesThroughUntouched
#[tokio::test]
async fn disabled_jailbreak_preset_leaves_chat_messages_and_responses_unchanged() {
    for path in ["/chat/completions", "/messages", "/responses"] {
        exercise(path, false).await;
    }
}

// go: internal/handlers/chat/jailbreak_test.go::TestModelOnWithDocInjectsPrompt
#[tokio::test]
async fn armed_model_document_injects_prompt_only_for_bound_model() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c05-jailbreak-doc", 1, &upstream.url);
    f.repo
        .save_jailbreak_preset(&JailbreakDoc {
            id: "model-on-doc".into(),
            name: "model-on-doc".into(),
            prompt: "CUSTOM RULES".into(),
            gemini_safety: true,
            ..Default::default()
        })
        .expect("save preset");
    f.repo
        .set_jailbreak_model_preset("deepseek/deepseek-chat", "model-on-doc", true)
        .expect("arm model");
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let outbound = upstream.bodies.lock()[0].clone();
    assert_eq!(outbound["messages"][0]["role"], "system");
    assert_eq!(outbound["messages"][0]["content"], "CUSTOM RULES");
    assert_eq!(outbound["messages"][1]["content"], "hello");
    assert_eq!(upstream.hits(), 1);

    let control = spawn_mock(|_, _| Reply::ok("ok")).await;
    let other = fixture();
    other.upstream_conn("deepseek", "pool-c05-jailbreak-nearby", 1, &control.url);
    let (status, _, body) = call(&other.app(), "/chat/completions", &chat("deepseek/deepseek-chat-extra")).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(control.bodies.lock()[0]["messages"][0]["content"], "hello");
}

