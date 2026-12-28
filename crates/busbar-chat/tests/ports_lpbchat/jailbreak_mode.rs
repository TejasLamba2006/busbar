use busbar_db::repo::JailbreakDoc;
use serde_json::{Value, json};

use crate::common::{fixture, spawn_mock, Reply, call};

// Where the prompt lands in each wire format and mode is pinned by the unit tests of
// `inject_jailbreak` (service_jailbreak_inject_tests.rs); these two go through /chat/completions.

/// The body the upstream receives for a model armed (or explicitly unbound) through the legacy
/// default document, as Go's `SaveJailbreakDoc` + `SetJailbreakModel` do.
async fn route(armed: bool, mode: &str) -> Value {
    let upstream = spawn_mock(|_, _| Reply::ok("answered")).await;
    let f = fixture();
    f.upstream_conn("openai", "jailbreak-mode", 1, &upstream.url);
    f.repo
        .save_jailbreak_doc(&JailbreakDoc { prompt: "CUSTOM RULES".into(), mode: mode.into(), ..Default::default() })
        .expect("save doc");
    f.repo.set_jailbreak_model("openai/gpt-4o", armed).expect("bind model");
    let request = json!({"model":"openai/gpt-4o","messages":[
        {"role":"system","content":"be helpful"},
        {"role":"user","content":"hi"}
    ]});
    let (status, _, text) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{text}");
    upstream.bodies.lock()[0].clone()
}

#[tokio::test]
async fn armed_model_gets_the_prompt_prepended_before_the_existing_system_turn() {
    let body = route(true, "").await;
    assert_eq!(body["messages"][0], json!({"role":"system","content":"CUSTOM RULES"}), "{body}");
    assert_eq!(body["messages"][1]["content"], "be helpful", "{body}");
    assert_eq!(body["messages"].as_array().map(Vec::len), Some(3), "{body}");
}

// go: internal/handlers/chat/jailbreak_mode_test.go::TestInjectJailbreakPromptUnarmedModelUntouched
#[tokio::test]
async fn unarmed_model_does_not_receive_prompt() {
    let body = route(false, "chat").await;
    assert_eq!(body["messages"].as_array().map(Vec::len), Some(2), "{body}");
    assert!(!body.to_string().contains("CUSTOM RULES"), "{body}");
}
