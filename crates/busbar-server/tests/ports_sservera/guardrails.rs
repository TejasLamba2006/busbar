//! Guardrail masking and blocking over real chat turns, and the built-in headroom engine.
use std::time::Duration;

use busbar_db::repo::GuardrailPolicy;
use serde_json::{Value, json};

use crate::common::*;

const PII_EMAIL: &str = "billing@acme-corp.com";

fn add_pii_policy(env: &Env, action: &str) {
    env.repo
        .create_guardrail_policy(&GuardrailPolicy {
            id: "pol-integration-pii".into(),
            tenant_id: String::new(),
            scope: "global".into(),
            scope_id: String::new(),
            name: "integration pii".into(),
            enabled: 1,
            config: json!({"detectors": ["pii"], "action": action}),
            created_at: String::new(),
            updated_at: String::new(),
            extra: Default::default(),
        })
        .expect("create guardrail policy");
}

fn completion_with_email() -> String {
    format!(
        r#"{{"id":"chatcmpl-integration","object":"chat.completion","created":1700000000,"model":"upstream-model","choices":[{{"index":0,"message":{{"role":"assistant","content":"Send the invoice to {PII_EMAIL} please."}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":11,"completion_tokens":7,"total_tokens":18}}}}"#
    )
}

fn chunks(parts: &[String]) -> Reply {
    Reply::new(200, "text/event-stream", "").paced(
        parts
            .iter()
            .map(|p| (Duration::ZERO, p.clone().into_bytes()))
            .collect(),
    )
}

async fn email_env() -> (Env, Upstream) {
    let env = Env::new();
    let up = env
        .upstream(|_| Reply::json(200, &completion_with_email()))
        .await;
    env.add_connection("conn-deepseek", "deepseek", "DeepSeek Integration", &up, "sk-upstream")
        .await;
    (env, up)
}

// go: internal/integration/guardrails_test.go::TestGuardrailMasksNonStreamedResponse
#[tokio::test]
async fn guardrail_masks_non_streamed_response() {
    let (env, _up) = email_env().await;
    add_pii_policy(&env, "mask");
    let res = env
        .post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", false))
        .await;
    res.assert_status(200);
    assert!(!res.text().contains(PII_EMAIL), "address reached the client unmasked: {}", res.trunc());
    assert!(res.text().contains("[REDACTED]"), "response was not masked: {}", res.trunc());
}

// go: internal/integration/guardrails_test.go::TestGuardrailMasksStreamedResponse
#[tokio::test]
async fn guardrail_masks_streamed_response() {
    let env = Env::new();
    let up = env
        .upstream(|_| {
            chunks(&[
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Send it to billing@acme-\"},\"finish_reason\":null}]}\n\n".into(),
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"corp.com now.\"},\"finish_reason\":null}]}\n\n".into(),
                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n".into(),
                "data: [DONE]\n\n".into(),
            ])
        })
        .await;
    env.add_connection("conn-deepseek", "deepseek", "DeepSeek Integration", &up, "sk-upstream")
        .await;
    add_pii_policy(&env, "mask");
    let res = env
        .post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", true))
        .await;
    res.assert_status(200);
    let body = res.text();
    assert!(!body.contains("billing@acme-corp.com"), "split address reached the client unmasked: {}", res.trunc());
    assert!(
        !body.contains("billing@acme-") && !body.contains("corp.com now"),
        "a half of the address survived: {}",
        res.trunc()
    );
    assert!(body.contains("[REDACTED]"), "stream was not masked: {}", res.trunc());
    assert!(body.contains("data: [DONE]"), "masked stream lost its terminator: {}", res.trunc());
}

// go: internal/integration/guardrails_test.go::TestGuardrailBlockStopsTurnWithoutFailover
#[tokio::test]
async fn guardrail_block_stops_turn_without_failover() {
    let (env, _up) = email_env().await;
    let second = env
        .upstream(|_| Reply::json(200, &completion_with_email()))
        .await;
    env.add_connection("conn-qwen", "qwen", "Qwen Integration", &second, "sk-upstream")
        .await;
    env.add_combo("combo-1", "guarded combo", &["deepseek/deepseek-chat", "qwen/qwen-max"]);
    add_pii_policy(&env, "block");
    let res = env
        .post("/v1/chat/completions", &chat_body("guarded combo", false))
        .await;
    assert_eq!(second.count(), 0, "refused content was replayed to another provider");
    assert!(!res.text().contains(PII_EMAIL), "address reached the client despite block: {}", res.trunc());
    assert_ne!(res.status, 200, "blocked turn reported success: {}", res.trunc());
    let message = res.error_message();
    assert!(message.contains("guardrail"), "client was not told why: {message:?}");
}

// go: internal/integration/guardrails_test.go::TestGuardrailBlockTerminatesStream
#[tokio::test]
async fn guardrail_block_terminates_stream() {
    let env = Env::new();
    let up = env
        .upstream(|_| {
            chunks(&[
                format!("data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"Send it to {PII_EMAIL}\"}},\"finish_reason\":null}}]}}\n\n"),
                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n".into(),
                "data: [DONE]\n\n".into(),
            ])
        })
        .await;
    env.add_connection("conn-deepseek", "deepseek", "DeepSeek Integration", &up, "sk-upstream")
        .await;
    add_pii_policy(&env, "block");
    let res = env
        .post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", true))
        .await;
    let body = res.text();
    assert!(!body.contains(PII_EMAIL), "blocked address reached the client: {}", res.trunc());
    assert!(body.contains("data: [DONE]"), "blocked stream was left unterminated: {}", res.trunc());
}

// go: internal/integration/guardrails_test.go::TestGuardrailWritesAuditRow
#[tokio::test]
async fn guardrail_writes_audit_row() {
    let (env, _up) = email_env().await;
    add_pii_policy(&env, "mask");
    env.post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", false))
        .await;
    env.flush_usage().await;
    let logs = env.repo.list_guardrail_logs(50).expect("guardrail audit log");
    let outbound: Vec<_> = logs.iter().filter(|l| l.direction == "outbound").collect();
    assert!(!outbound.is_empty(), "no outbound decision was recorded in guardrail_logs");
    for log in outbound {
        assert_eq!(log.detector, "email");
        assert_eq!(log.action, "mask");
    }
}

// go: internal/integration/guardrails_test.go::TestGuardrailDisabledLeavesTrafficUntouched
#[tokio::test]
async fn guardrail_disabled_leaves_traffic_untouched() {
    let (env, _up) = email_env().await;
    let res = env
        .post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", false))
        .await;
    res.assert_status(200);
    assert!(res.text().contains(PII_EMAIL), "response was filtered with no policy configured: {}", res.trunc());
    env.flush_usage().await;
    let logs = env.repo.list_guardrail_logs(50).expect("guardrail audit log");
    assert!(logs.is_empty(), "recorded {} decisions with no policy configured", logs.len());
}

async fn enable_headroom_builtin(env: &Env) {
    let res = env
        .put("/api/settings", &json!({"headroomEnabled": true, "headroomEngine": "builtin"}))
        .await;
    res.assert_status(200);
    let settings = res.json();
    assert!(
        settings["headroomEnabled"] == true && settings["headroomEngine"] == "builtin",
        "settings did not persist: {settings}"
    );
}

fn assert_compression_recorded(env: &Env) {
    let summary = env
        .repo
        .get_compression_analytics_summary(&busbar_db::usage::UsageWindow::default(), &|_: &str, _: &str| None)
        .expect("compression summary");
    assert_ne!(summary.total_requests, 0, "no compression analytics row was recorded for a compressed request");
    assert!(summary.total_tokens_saved > 0, "compression rows recorded but total tokens saved = 0");
    for (mode, stats) in &summary.by_mode {
        assert!(
            stats.count > 0 && stats.tokens_saved > 0,
            "mode {mode:?} recorded count={} tokensSaved={}, want both > 0",
            stats.count,
            stats.tokens_saved
        );
    }
}

fn tool_history(tool: &str, arguments: &str, filler: &str, with_user: bool) -> Value {
    let mut messages = Vec::new();
    if with_user {
        messages.push(json!({"role": "user", "content": "run the build"}));
    }
    messages.push(json!({"role": "assistant", "content": "", "tool_calls": [
        {"id": "call_1", "type": "function", "function": {"name": tool, "arguments": arguments}},
    ]}));
    messages.push(json!({"role": "tool", "tool_call_id": "call_1", "content": filler}));
    json!({"model": "deepseek-chat", "messages": messages})
}

// go: internal/integration/headroom_builtin_test.go::TestHeadroomBuiltinCompressesOutboundRequest
#[tokio::test]
async fn headroom_builtin_compresses_outbound_request() {
    let (env, up) = Env::provider().await;
    enable_headroom_builtin(&env).await;
    let filler = "2024-01-01T00:00:00Z INFO build step completed ok\n".repeat(200);
    let body = tool_history("bash", r#"{"command":"go build ./..."}"#, &filler, true);
    let sent = serde_json::to_vec(&body).expect("marshal request body");
    let res = env.post("/v1/chat/completions", &body).await;
    res.assert_status(200);
    let last = up.last();
    assert_eq!(last.model(), "deepseek-chat");
    assert!(
        last.body.len() < sent.len(),
        "built-in engine did not shrink the outbound body: sent {} bytes, upstream got {}",
        sent.len(),
        last.body.len()
    );
    for want in ["call_1", "deepseek-chat", "go build ./..."] {
        assert!(last.text().contains(want), "compressed outbound body lost {want:?}");
    }
    env.flush_usage().await;
    assert_compression_recorded(&env);
}

// go: internal/integration/headroom_builtin_test.go::TestHeadroomBuiltinLeavesProtectedToolAlone
#[tokio::test]
async fn headroom_builtin_leaves_protected_tool_alone() {
    let (env, up) = Env::provider().await;
    enable_headroom_builtin(&env).await;
    let filler = "func Foo() { println(\"source line padding\") }\n".repeat(200);
    let body = tool_history("read", r#"{"path":"a.go"}"#, &filler, false);
    let sent = serde_json::to_vec(&body).expect("marshal request body");
    env.post("/v1/chat/completions", &body).await.assert_status(200);
    let last = up.last();
    assert!(last.text().contains("func Foo()"), "a protected tool's source output must reach the provider unchanged");
    assert!(
        last.body.len() >= sent.len(),
        "a protected tool's body must not be shrunk: sent {}, upstream got {}",
        sent.len(),
        last.body.len()
    );
}

// go: internal/integration/headroom_builtin_test.go::TestHeadroomBuiltinOffForwardsUnchanged
#[tokio::test]
async fn headroom_builtin_off_forwards_unchanged() {
    let (env, up) = Env::provider().await;
    let filler = "2024-01-01T00:00:00Z INFO build step completed ok\n".repeat(200);
    let body = tool_history("bash", r#"{"command":"go build ./..."}"#, &filler, false);
    env.post("/v1/chat/completions", &body).await.assert_status(200);
    assert!(
        up.last().body.len() >= 3000,
        "with compression off the body must be relayed in full, got {} bytes",
        up.last().body.len()
    );
}

// go: internal/integration/headroom_builtin_test.go::TestHeadroomStatusReportsEngine
#[tokio::test]
async fn headroom_status_reports_engine() {
    let (env, _up) = Env::provider().await;
    enable_headroom_builtin(&env).await;
    let res = env.get("/api/headroom/status").await;
    res.assert_status(200);
    assert_eq!(res.json()["engine"], "builtin", "{}", res.trunc());
}

// go: internal/integration/headroom_builtin_test.go::TestHeadroomSettingsEngineRoundTrip
#[tokio::test]
async fn headroom_settings_engine_round_trip() {
    let env = Env::new();
    async fn read_engine(env: &Env) -> Value {
        let res = env.get("/api/settings").await;
        res.assert_status(200);
        res.json()["headroomEngine"].clone()
    }
    for (stored, want) in [("builtin", "builtin"), ("external", "external"), ("typo", "typo")] {
        env.put("/api/settings", &json!({"headroomEngine": stored}))
            .await
            .assert_status(200);
        assert_eq!(read_engine(&env).await, want, "engine after storing {stored:?}");
    }
    // `NormalizeEngine` is a package function in Go; the router's view of it is the status route.
    for stored in ["typo", ""] {
        env.put("/api/settings", &json!({"headroomEngine": stored}))
            .await
            .assert_status(200);
        let status = env.get("/api/headroom/status").await;
        status.assert_status(200);
        assert_eq!(status.json()["engine"], "builtin", "engine {stored:?} must normalize to builtin");
    }
}
