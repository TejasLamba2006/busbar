mod common;

use common::{Reply, call, fixture, spawn_mock};
use serde_json::json;
use std::time::Duration;

fn first_token_timeout(f: &common::Fixture, name: &str) {
    f.raw_settings(&serde_json::json!({"comboStrategies": {name: {"strategy": "fallback", "firstTokenTimeoutMs": 50}}}).to_string());
}

// go: internal/handlers/chat/combo_last_tried_test.go::TestComboTimeoutSparesLastTriedCandidate
#[tokio::test]
async fn timeout_does_not_abandon_last_reachable_member() {
    let fast_fail = spawn_mock(|_, _| Reply::json(503, r#"{"error":{"message":"busy"}}"#)).await;
    let slow =
        spawn_mock(|_, _| Reply::ok("slow healthy answer").after(Duration::from_millis(130))).await;
    let locked = spawn_mock(|_, _| Reply::ok("should stay locked")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-fast", 0, &fast_fail.url);
    f.upstream_conn("groq", "conn-slow", 0, &slow.url);
    f.upstream_conn("xai", "conn-locked", 0, &locked.url);
    f.repo
        .lock_connection_model("conn-locked", "grok-2", 600, 0)
        .expect("lock last candidate");
    f.combo(
        "last-tried",
        &["deepseek/deepseek-chat", "groq/qwen3-32b", "xai/grok-2"],
        "fallback",
    );
    first_token_timeout(&f, "last-tried");
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"last-tried","stream":true,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("slow healthy answer"), "{body}");
    assert_eq!(locked.hits(), 0);
}

// go: internal/handlers/chat/combo_last_tried_test.go::TestComboTimeoutTracksMembersThePassPutsOutOfReach
#[tokio::test]
async fn timeout_tracks_members_excluded_or_unavailable_later_in_pass() {
    // A: a later member on a provider the pass just locked. B: a later member whose provider
    // has no connection at all.
    let cases = [
        ["deepseek/deepseek-chat", "groq/qwen3-32b", "deepseek/deepseek-reasoner"],
        ["deepseek/deepseek-chat", "groq/qwen3-32b", "openai/gpt-4o"],
    ];
    for (case, models) in cases.iter().enumerate() {
        for timeout_ms in [100, 0] {
            let limited = spawn_mock(|_, _| {
                Reply::json(429, r#"{"error":{"message":"quota","type":"rate_limit_error"}}"#)
            })
            .await;
            let slow = spawn_mock(|_, _| {
                Reply::ok("slow but fine").after(Duration::from_millis(300))
            })
            .await;
            let f = fixture();
            f.upstream_conn("deepseek", "conn-limited", 0, &limited.url);
            f.upstream_conn("groq", "conn-slow", 0, &slow.url);
            let name = format!("reach-{case}-{timeout_ms}");
            f.combo(&name, models, "fallback");
            if timeout_ms > 0 {
                f.raw_settings(&json!({"comboStrategies": {&name: {"strategy": "fallback", "firstTokenTimeoutMs": timeout_ms, "respectStoredOrder": true}}}).to_string());
            }
            let (status, _, body) = call(
                &f.app(),
                "/chat/completions",
                &json!({"model":name,"stream":false,"messages":[{"role":"user","content":"hi"}]}),
            )
            .await;
            assert_eq!(status.as_u16(), 200, "case {case} timeout {timeout_ms}: {body}");
            assert!(body.contains("slow but fine"), "case {case} timeout {timeout_ms}: {body}");
            assert_eq!(slow.hits(), 1, "case {case} timeout {timeout_ms}");
        }
    }
}
