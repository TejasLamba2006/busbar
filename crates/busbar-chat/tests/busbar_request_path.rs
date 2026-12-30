//! Request-path settings and recoveries carried over from Busbar 1.

mod common;

use common::{Reply, call, fixture, spawn_mock};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// `claudeClassifierCompat` answers Claude Code's auto-mode classifier without an upstream call.
#[tokio::test]
async fn classifier_compat_answers_the_security_monitor_locally() {
    let up = spawn_mock(|_, _| Reply::ok("upstream")).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-a", 0, &up.url);
    let classifier = |stop: &str, stream: bool| {
        json!({
            "model": "openai/gpt-4o",
            "max_tokens": 64,
            "stream": stream,
            "stop_sequences": [stop],
            "system": [{"type": "text", "text": "You are a security monitor for autonomous AI coding agents."}],
            "messages": [{"role": "user", "content": "Bash: ls"}],
        })
    };
    let (_, _, body) = call(&f.app(), "/messages", &classifier("</block>", false)).await;
    assert_eq!(up.hits(), 1, "off sends the request on: {body}");

    f.raw_settings(r#"{"claudeClassifierCompat":"auto"}"#);
    let (status, _, body) = call(&f.app(), "/messages", &classifier("</block>", false)).await;
    let message: Value = serde_json::from_str(&body).expect("a Messages reply");
    assert_eq!(status.as_u16(), 200, "{body}");
    assert_eq!(message["content"][0]["text"], "<block>no</block>");
    assert_eq!(message["stop_reason"], "end_turn");
    let (_, _, body) = call(&f.app(), "/messages", &classifier("</severity>", false)).await;
    assert!(body.contains("<severity>0</severity>"), "{body}");
    let (_, headers, body) = call(&f.app(), "/messages", &classifier("</block>", true)).await;
    assert_eq!(headers["content-type"], "text/event-stream");
    assert!(body.contains("<block>no</block>") && body.contains("message_stop"), "{body}");
    assert_eq!(up.hits(), 1, "no classifier request may reach the upstream");

    let plain = json!({"model": "openai/gpt-4o", "max_tokens": 64, "messages": [{"role": "user", "content": "hi"}]});
    call(&f.app(), "/messages", &plain).await;
    assert_eq!(up.hits(), 2, "every other request still goes upstream");
}

/// Busbar's `customPrompt` ends the system message, alone or after the system prompt suffix.
#[tokio::test]
async fn custom_prompt_is_added_to_the_system_message() {
    let seen = Arc::new(Mutex::new(String::new()));
    let sink = seen.clone();
    let up = spawn_mock(move |_, body| {
        *sink.lock().unwrap() = body["messages"][0]["content"].as_str().unwrap_or_default().to_owned();
        Reply::ok("ok")
    })
    .await;
    let base = json!({
        "customPromptEnabled": true,
        "customPrompt": " Answer in French. ",
        "systemPromptPrefix": "PREFIX",
        "systemPromptSuffix": "SUFFIX",
        "cavemanEnabled": false,
        "ponytailEnabled": false,
    });
    for (enabled, system_prompt, want) in [
        (true, false, "be brief\n\nAnswer in French."),
        (true, true, "PREFIX\n\nbe brief\n\nSUFFIX\n\nAnswer in French."),
        (false, true, "PREFIX\n\nbe brief\n\nSUFFIX"),
        (false, false, "be brief"),
    ] {
        let f = fixture();
        f.upstream_conn("deepseek", "conn-a", 0, &up.url);
        let mut settings = base.clone();
        settings["customPromptEnabled"] = json!(enabled);
        settings["systemPromptEnabled"] = json!(system_prompt);
        f.raw_settings(&settings.to_string());
        let parsed = f.state.repo.settings_for_request(&f.state.request_memo()).expect("settings");
        f.state.token_saver.update_from_settings(&busbar_chat::token_saver::saver_settings(&parsed));
        let request = json!({"model": "deepseek/deepseek-chat", "messages": [
            {"role": "system", "content": "be brief"},
            {"role": "user", "content": "hi"},
        ]});
        let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
        assert_eq!(status.as_u16(), 200, "{body}");
        assert_eq!(*seen.lock().unwrap(), want, "custom {enabled}, system prompt {system_prompt}");
    }
}

const SIGNATURE_REFUSED: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages.1.content.0: Invalid `signature` in `thinking` block"}}"#;

fn thinking_history() -> Value {
    // A well-formed signature: the structural check keeps it, Anthropic is the one to refuse it.
    json!({"model": "anthropic/claude-opus-5-6", "max_tokens": 64, "messages": [
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": [
            {"type": "thinking", "thinking": "old thought", "signature": "EgQBAgME"},
            {"type": "text", "text": "hello"},
        ]},
        {"role": "user", "content": "go on"},
    ]})
}

/// A thinking block another account signed: the request is sent again without past thinking.
#[tokio::test]
async fn a_refused_thinking_signature_is_retried_once_without_the_thinking() {
    let up = spawn_mock(|_, body| {
        if body.to_string().contains("old thought") {
            Reply::json(400, SIGNATURE_REFUSED)
        } else {
            Reply::json(200, r#"{"id":"msg_1","type":"message","role":"assistant","model":"m","content":[{"type":"text","text":"served"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#)
        }
    })
    .await;
    let f = fixture();
    f.upstream_conn("anthropic", "conn-a", 0, &up.url);
    let (status, _, body) = call(&f.app(), "/messages", &thinking_history()).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("served"), "{body}");
    assert_eq!(up.hits(), 2);
}

/// One retry only, and the client reads the refusal when it does not help.
#[tokio::test]
async fn a_second_signature_refusal_is_the_answer() {
    let up = spawn_mock(|_, _| Reply::json(400, SIGNATURE_REFUSED)).await;
    let f = fixture();
    f.upstream_conn("anthropic", "conn-a", 0, &up.url);
    let (status, _, body) = call(&f.app(), "/messages", &thinking_history()).await;
    assert_eq!(status.as_u16(), 400, "{body}");
    assert_eq!(up.hits(), 2);
}

/// A model that refuses settings by name is asked again without them, and stays in rotation.
#[tokio::test]
async fn settings_a_model_refuses_are_dropped_one_by_one() {
    let refusal = |message: &str| {
        Reply::json(400, &json!({"error": {"message": message, "type": "invalid_request_error"}}).to_string())
    };
    let up = spawn_mock(move |_, body| {
        for name in ["temperature", "top_p", "stop"] {
            if body.get(name).is_some() {
                return refusal(&format!("Unsupported parameter: '{name}' is not supported with this model."));
            }
        }
        if body["reasoning_effort"] == "minimal" {
            return refusal("Unsupported value: 'reasoning_effort' does not support 'minimal' with this model. Supported values are: 'none', 'low', and 'high'.");
        }
        Reply::ok("served")
    })
    .await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-a", 0, &up.url);
    let mut request = json!({
        "model": "deepseek/deepseek-chat", "temperature": 0.5, "top_p": 0.9, "reasoning_effort": "minimal",
        "messages": [{"role": "user", "content": "hi"}],
    });
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("served"), "{body}");
    // The client asked for `stop`, so it reads the refusal, every time and not a cooldown.
    request["stop"] = json!(["x"]);
    for _ in 0..7 {
        let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
        assert_eq!(status.as_u16(), 400, "{body}");
        assert!(body.contains("'stop'"), "{body}");
    }
}

/// Google words its per-minute limit as "Quota exceeded": the account waits seconds, not an hour.
#[tokio::test]
async fn a_per_minute_quota_429_parks_the_account_for_seconds() {
    for (message, short) in [
        ("Quota exceeded for generate_content_requests_per_minute_per_project_per_base_model", true),
        ("Quota exceeded for this organization", false),
    ] {
        let up = spawn_mock(move |_, _| Reply::json(429, &json!({"error": {"code": 429, "message": message}}).to_string())).await;
        let f = fixture();
        f.upstream_conn("deepseek", "conn-a", 0, &up.url);
        let request = json!({"model": "deepseek/deepseek-chat", "messages": [{"role": "user", "content": "hi"}]});
        call(&f.app(), "/chat/completions", &request).await;
        let until = busbar_db::repo::connection_cooldown_until(&f.connection_data("conn-a")).expect("parked");
        let wait = (until - chrono::Utc::now()).num_seconds();
        assert_eq!(wait < 60, short, "{message}: {wait} s");
    }
}
