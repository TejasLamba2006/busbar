mod common;

use common::{Fixture, Reply, call, chat, fixture, spawn_mock};
use busbar_chat::attempt_recorder::{FallbackAttemptRecorder, record_attempt};
use busbar_core::Error;
use serde_json::{Value, json};

fn claude_request(model: &str) -> Value {
    json!({"model": model, "max_tokens": 64, "messages": [{"role": "user", "content": "hello"}]})
}

const SECOND_MEMBER: &str =
    r#"{"choices":[{"message":{"role":"assistant","content":"second member answered"}}]}"#;

/// Four stalled deepseek accounts, one healthy groq account, and a two-member combo over them.
async fn cap_fixture(
    stalled_accounts: usize,
    combo: &str,
) -> (Fixture, common::Mock, common::Mock) {
    let stalled = spawn_mock(|_, _| {
        Reply::json(
            429,
            r#"{"error":{"message":"rate limited","type":"rate_limit_error"}}"#,
        )
    })
    .await;
    let healthy = spawn_mock(|_, _| Reply::json(200, SECOND_MEMBER)).await;
    let f = fixture();
    for i in 1..=stalled_accounts {
        f.upstream_conn("deepseek", &format!("conn-ds-{i}"), 0, &stalled.url);
    }
    f.upstream_conn("openai-compatible-ok", "conn-gq", 0, &healthy.url);
    f.combo(
        combo,
        &["deepseek/deepseek-chat", "openai-compatible-ok/gpt-4o"],
        "llm",
    );
    (f, stalled, healthy)
}

// go: internal/handlers/chat/combo_attempt_cap_test.go::TestComboMemberAttemptCapStopsGrindingThePool
#[tokio::test]
async fn combo_member_attempt_cap_stops_grinding_the_pool() {
    for (cap, want_calls) in [(2, 2), (0, 4)] {
        let (f, stalled, _healthy) = cap_fixture(4, "cap-combo").await;
        if cap > 0 {
            f.raw_settings(&format!(r#"{{"comboMemberAttemptCap":{cap}}}"#));
        }
        let (status, _, body) = call(&f.app(), "/chat/completions", &chat("cap-combo")).await;
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("second member answered"), "{body}");
        assert_eq!(stalled.hits(), want_calls, "cap {cap}");
    }
}

// go: internal/handlers/chat/combo_attempt_cap_test.go::TestComboMemberAttemptCapProviderOverrideWins
#[tokio::test]
async fn combo_member_attempt_cap_provider_override_wins() {
    let (f, stalled, _healthy) = cap_fixture(3, "ov-combo").await;
    f.raw_settings(r#"{"comboMemberAttemptCap":3,"providerOverrides":{"deepseek":{"comboMemberAttemptCap":1}}}"#);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("ov-combo")).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(stalled.hits(), 1, "the provider override");
}

// go: internal/handlers/chat/combo_attempt_cap_test.go::TestComboMemberAttemptCapStopsGrindingThePoolForMessages
#[tokio::test]
async fn combo_member_attempt_cap_stops_grinding_the_pool_for_messages() {
    for (cap, want_calls) in [(2, 2), (0, 4)] {
        let (f, stalled, _healthy) = cap_fixture(4, "cap-combo-msg").await;
        if cap > 0 {
            f.raw_settings(&format!(r#"{{"comboMemberAttemptCap":{cap}}}"#));
        }
        let (status, _, body) = call(&f.app(), "/messages", &claude_request("cap-combo-msg")).await;
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("second member answered"), "{body}");
        assert_eq!(stalled.hits(), want_calls, "cap {cap}");
    }
}

// go: internal/handlers/chat/combo_attempt_test.go::TestComboFallback_RecordsAttemptTrail
#[test]
fn combo_fallback_records_attempt_trail() {
    let recorder = FallbackAttemptRecorder::new();
    let r = Some(&recorder);
    record_attempt(
        r,
        "conn-1",
        "Account 1",
        "opencode-zen",
        "deepseek-v4.1-flash",
        429,
        Some(&Error::Internal("rate limited".into())),
        120,
    );
    record_attempt(
        r,
        "conn-2",
        "Account 2",
        "opencode-zen",
        "deepseek-v4.1-flash",
        200,
        None,
        650,
    );
    let snapshot = recorder.snapshot().expect("two attempts");
    assert_eq!(snapshot.len(), 2);
    assert_eq!(
        (
            snapshot[0].connection_id.as_str(),
            snapshot[0].status_code,
            snapshot[0].latency_ms
        ),
        ("conn-1", 429, 120)
    );
    assert_eq!(
        (
            snapshot[1].connection_id.as_str(),
            snapshot[1].status_code,
            snapshot[1].latency_ms
        ),
        ("conn-2", 200, 650)
    );
    let raw = serde_json::to_string(&snapshot[0]).expect("marshal");
    for want in [
        r#""connectionId":"conn-1""#,
        r#""statusCode":429"#,
        r#""latencyMs":120"#,
    ] {
        assert!(raw.contains(want), "expected {want} in json, got {raw}");
    }
}

// go: internal/handlers/chat/combo_nonretryable_test.go::TestComboNonRetryableErrorTriesEachConnectionOnce
#[tokio::test]
async fn combo_non_retryable_error_tries_each_connection_once() {
    let cases = [
        (
            400,
            r#"{"error":{"message":"The requested model is not supported.","code":"model_not_supported","type":"invalid_request_error"}}"#,
        ),
        (
            422,
            r#"{"error":{"message":"unprocessable","type":"invalid_request_error"}}"#,
        ),
        (
            500,
            r#"{"error":{"message":"internal error","type":"server_error"}}"#,
        ),
    ];
    for (status, body) in cases {
        for messages in [false, true] {
            let failing = spawn_mock(move |_, _| Reply::json(status, body)).await;
            let healthy = spawn_mock(|_, _| Reply::json(200, r#"{"choices":[{"message":{"role":"assistant","content":"healthy response"}}]}"#)).await;
            let f = fixture();
            f.upstream_conn("deepseek", "conn-ds", 1, &failing.url);
            f.upstream_conn("openai-compatible-ok", "conn-gq", 1, &healthy.url);
            f.combo(
                "nonretry-test",
                &["deepseek/deepseek-chat", "openai-compatible-ok/gpt-4o"],
                "fallback",
            );
            let (code, _, text) = if messages {
                call(&f.app(), "/messages", &claude_request("nonretry-test")).await
            } else {
                call(&f.app(), "/chat/completions", &chat("nonretry-test")).await
            };
            assert!(
                code == 200 && text.contains("healthy response"),
                "{status} messages={messages}: {code} {text}"
            );
            assert_eq!(
                failing.hits(),
                1,
                "{status} messages={messages}: failing connection hits"
            );
            assert_eq!(
                healthy.hits(),
                1,
                "{status} messages={messages}: healthy connection hits"
            );
        }
    }
}

// go: internal/handlers/chat/combo_availability_test.go::TestComboAvailability_DisabledModelsAndProvidersSkippedAndRestored
#[tokio::test]
async fn combo_availability_disabled_models_and_providers_skipped_and_restored() {
    let first = spawn_mock(|_, _| {
        Reply::json(
            200,
            r#"{"choices":[{"message":{"role":"assistant","content":"from-first"}}]}"#,
        )
    })
    .await;
    let second = spawn_mock(|_, _| {
        Reply::json(
            200,
            r#"{"choices":[{"message":{"role":"assistant","content":"from-second"}}]}"#,
        )
    })
    .await;
    let f = fixture();
    f.upstream_conn("openai-compatible-a", "conn-a", 1, &first.url);
    f.upstream_conn("deepseek", "conn-ds", 1, &second.url);
    f.combo(
        "c-avail",
        &["openai-compatible-a/gpt-4o", "deepseek/deepseek-chat"],
        "fallback",
    );
    let hit = |_: ()| async { call(&f.app(), "/chat/completions", &chat("c-avail")).await };
    f.repo
        .set_kv("disabledModels", "openai-compatible-a", r#"["gpt-4o"]"#)
        .expect("kv");
    assert_eq!(hit(()).await.0, 200);
    assert_eq!((first.hits(), second.hits()), (0, 1));
    f.repo
        .set_kv("disabledModels", "openai-compatible-a", "[]")
        .expect("kv");
    assert_eq!(hit(()).await.0, 200);
    assert_eq!(first.hits(), 1);
    f.exec(
        "UPDATE providerConnections SET isActive=0 WHERE id='conn-a'",
        vec![],
    );
    assert_eq!(hit(()).await.0, 200);
    assert_eq!((first.hits(), second.hits()), (1, 2));
    f.exec(
        "UPDATE providerConnections SET isActive=1 WHERE id='conn-a'",
        vec![],
    );
    assert_eq!(hit(()).await.0, 200);
    assert_eq!(first.hits(), 2);
}

// go: internal/handlers/chat/combo_availability_test.go::TestComboAvailability_InactiveProviderGateExcludesProvider
#[test]
fn combo_availability_inactive_provider_gate_excludes_provider() {
    let f = fixture();
    f.exec("DELETE FROM providerConnections", vec![]);
    f.upstream_conn("openai", "conn-oai", 0, "http://127.0.0.1:1");
    f.exec(
        "UPDATE providerConnections SET isActive=0 WHERE id='conn-oai'",
        vec![],
    );
    f.upstream_conn("deepseek", "conn-ds", 1, "http://127.0.0.1:2");
    let avail = busbar_chat::combo::availability::ComboAvailability::load(&f.repo, None);
    assert_eq!(
        avail.provider_active.as_ref().and_then(|m| m.get("openai")),
        Some(&false)
    );
    assert_eq!(
        avail
            .provider_active
            .as_ref()
            .and_then(|m| m.get("deepseek")),
        Some(&true)
    );
    assert!(!avail.is_entry_available("openai/gpt-4o"));
    assert!(avail.is_entry_available("deepseek/deepseek-chat"));
}
