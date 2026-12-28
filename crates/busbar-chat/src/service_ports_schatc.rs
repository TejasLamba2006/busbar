//! Go-test ports that need the private combo attempt.

use std::sync::Arc;
use std::time::Duration;

use busbar_db::repo::Repo;
use busbar_db::{Db, SqlExt, schema::ensure_core_schema};
use busbar_resilience::modelbreaker::{Options, breaker_for};

use super::*;
use crate::ModelAttempt;

fn request() -> ChatRequest {
    ChatRequest {
        target: crate::ModelTarget::default(),
        body: serde_json::json!({}),
        stream: false,
        client_format: busbar_core::ClientFormat::Chat,
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: false,
        lease: None,
        endpoint: "/chat/completions".into(),
        api_key_id: String::new(),
        key: None,
        key_context_limit: 0,
        session_id: String::new(),
        request_id: String::new(),
        compression: None,
        client_anthropic_beta: String::new(),
        client_anthropic_version: String::new(),
        client_fingerprint: crate::lanes::claude::ClientFingerprint::default(),
        claude_cache_ttl: String::new(),
        model_suffix: busbar_translator::thinking::Suffix::default(),
        provider_preferences: crate::provider_prefs::ProviderPreferences::default(),
        guardrails: crate::lanes::guardrails::RequestGuardrails::default(),
        request_memo: busbar_db::repo::RequestMemo::new(),
        log: crate::usage_log::LogContext::default(),
    }
}

fn state() -> (tempfile::NamedTempFile, ChatState) {
    let file = tempfile::NamedTempFile::new().expect("temp db");
    let db = Db::open(file.path()).expect("open db");
    ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(Repo::new(db.clone()));
    (file, ChatState::new(db, repo))
}

fn seed(state: &ChatState, id: &str, provider: &str, data: &str) {
    let (id, provider, data) = (id.to_owned(), provider.to_owned(), data.to_owned());
    state
        .db
        .with(move |c| {
            c.execute(
                "INSERT INTO providerConnections (id, provider, authType, name, priority, isActive, data, createdAt, updatedAt) VALUES (?, ?, 'apikey', ?, 1, 1, ?, '2026-07-18T00:00:00Z', '2026-07-18T00:00:00Z')",
                rusqlite::params![id, provider, id, data],
            )
            .db()
        })
        .expect("seed connection");
}

fn raw_data(state: &ChatState, id: &str) -> String {
    state
        .repo
        .get_provider_connection_by_id(id)
        .expect("read")
        .expect("row")
        .data
}

// go: internal/handlers/chat/model_quota_isolation_test.go::TestComboFallback_ModelScoped429_PinsLockAndPreservesUnrelatedModel
#[test]
fn a_model_scoped_429_in_a_combo_locks_that_model_only() {
    let (_file, state) = state();
    seed(
        &state,
        "conn-combo",
        "antigravity",
        r#"{"apiKey":"tok-ag","accessToken":"tok-ag","baseUrl":"http://127.0.0.1:1","projectId":"test-proj-combo","providerSpecificData":{"projectId":"test-proj-combo"}}"#,
    );
    let attempt = ComboAttempt::new(state.clone(), request());
    let failure = crate::retry::UpstreamFailure::new(
        429,
        r#"{"error":{"message":"Resource has been exhausted","details":[{"reason":"QUOTA_EXHAUSTED"}]}}"#,
    );
    attempt.record_model_failure("antigravity/claude-sonnet-4-6", &failure);

    assert!(
        state
            .repo
            .is_connection_model_locked("conn-combo", "claude-sonnet-4-6")
            .expect("lock check"),
        "claude-sonnet-4-6 must be locked"
    );
    let data = raw_data(&state, "conn-combo");
    assert!(
        busbar_db::repo::connection_cooldown_until(&data).is_none(),
        "rateLimitedUntil must not be set in a combo on a model-scoped 429: {data}"
    );
    let parsed: serde_json::Value = serde_json::from_str(&data).expect("data");
    assert_eq!(parsed["status"], "error", "{data}");
    assert!(
        !parsed["lastError"].is_null(),
        "lastError is kept for the dashboard: {data}"
    );
    let next = state
        .get_best_connection(
            "antigravity",
            "",
            &[],
            "gemini-3.8-flash-high",
            &Default::default(),
        )
        .expect("the next model must be able to select the account");
    assert_eq!(next.conn.id, "conn-combo");
}

// go: internal/handlers/chat/model_quota_isolation_test.go::TestComboFallback_ModelScoped402And401_PinsComboLock
#[test]
fn model_scoped_402_and_401_in_a_combo_lock_the_model_not_the_account() {
    let (_file, state) = state();
    seed(
        &state,
        "conn-combo-zen",
        "opencode-zen",
        r#"{"apiKey":"sk-zen-key","baseUrl":"http://127.0.0.1:55555"}"#,
    );
    let attempt = ComboAttempt::new(state.clone(), request());
    for (status, body, model) in [
        (
            402,
            r#"{"error":{"message":"Insufficient account funds"}}"#,
            "claude-3-7-sonnet",
        ),
        (
            401,
            r#"{"error":{"message":"Model mimo-v2.5-free is not supported"}}"#,
            "mimo-v2.5-free",
        ),
    ] {
        attempt.record_model_failure(
            &format!("opencode-zen/{model}"),
            &crate::retry::UpstreamFailure::new(status, body),
        );
        assert!(
            state
                .repo
                .is_connection_model_locked("conn-combo-zen", model)
                .expect("lock check"),
            "{model} must be locked in the combo on {status}"
        );
        let data = raw_data(&state, "conn-combo-zen");
        assert!(
            busbar_db::repo::connection_cooldown_until(&data).is_none(),
            "rateLimitedUntil must not be set in a combo on a model-scoped {status}: {data}"
        );
    }
}

// go: internal/handlers/chat/nvidia_degraded_cooldown_test.go::TestNVIDIModelScopedDegradedInComboLocksModelOnly
// (Go's `excludeIDs` assertion has no counterpart here: the walk owns the pass-scoped exclusion.)
#[test]
fn a_degraded_model_in_a_combo_locks_the_model_only() {
    let (_file, state) = state();
    seed(
        &state,
        "conn-nv-combo",
        "nvidia",
        r#"{"apiKey":"nvapi-test","baseUrl":"http://127.0.0.1:1"}"#,
    );
    let attempt = ComboAttempt::new(state.clone(), request());
    attempt.record_model_failure(
        "nvidia/nemotron-3-ultra-550b-a55b",
        &crate::retry::UpstreamFailure::new(400, r#"{"error":{"message":"cluster is degraded"}}"#),
    );

    assert!(
        state
            .repo
            .is_connection_model_locked("conn-nv-combo", "nemotron-3-ultra-550b-a55b")
            .expect("lock check"),
        "the degraded model must be locked"
    );
    let data = raw_data(&state, "conn-nv-combo");
    assert!(
        busbar_db::repo::connection_cooldown_until(&data).is_none(),
        "a combo must not set the account-scoped cooldown for a model-scoped verdict: {data}"
    );
}

// go: internal/handlers/chat/model_breaker_combo_test.go::TestComboEntrySendableSkipsModelBreakerOpen
#[test]
fn a_combo_entry_behind_an_open_model_breaker_is_not_sendable_except_to_a_probe() {
    let file = tempfile::NamedTempFile::new().expect("temp db");
    let db = Db::open(file.path()).expect("open db");
    ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(Repo::new(db.clone()));
    db.with(|c| {
        c.execute(
            "INSERT INTO providerConnections (id, provider, authType, name, priority, isActive, data, createdAt, updatedAt) VALUES ('conn-sendable', 'openai', 'apikey', 'oai', 1, 1, '{\"apiKey\":\"sk-x\"}', '2026-07-18T00:00:00Z', '2026-07-18T00:00:00Z')",
            [],
        )
        .db()
    })
    .expect("connection");
    let state = ChatState::new(db, repo);
    let options = Options {
        failure_threshold: 1,
        cooldown_base: Duration::from_secs(60),
        cooldown_max: Duration::from_secs(600),
        cooldowns_before_disable: 2,
    };
    let model = "openai/breaker-open-model-sendable";
    let breaker = breaker_for("openai", "breaker-open-model-sendable", options);
    assert!(breaker.allow());
    breaker.record_failure();
    assert!(!breaker.allow(), "the breaker is open");

    let attempt = ComboAttempt::new(state, request());
    assert!(
        !attempt.member_sendable(model),
        "an open breaker sends nothing"
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime");
    let probed = runtime.block_on(crate::probe::scope(async {
        attempt.member_sendable(model)
    }));
    assert!(probed, "a probe reports what the model does right now");
}
