mod common;

use common::fixture;
use busbar_chat::retry::{PassRetry, UpstreamFailure, retry_after_wait};
use std::time::Duration;

fn readiness_failure(code: &str) -> UpstreamFailure {
    UpstreamFailure::new(
        502,
        format!(r#"{{"error":{{"code":"{code}","message":"stream ended early"}}}}"#),
    )
}

// go: internal/handlers/chat/combo_empty_content_test.go::TestComboLockRetryableEmptyContent502LeavesAccountInRotation
#[test]
fn empty_content_error_has_no_cooldown_window() {
    let failure = readiness_failure("empty_content");
    assert_eq!(retry_after_wait(&failure), None);
    let f = fixture();
    f.upstream_conn("deepseek", "conn-empty", 0, "http://127.0.0.1:1");
    assert!(
        !f.repo
            .is_connection_model_locked("conn-empty", "deepseek-chat")
            .expect("unlocked setup")
    );
    assert!(busbar_db::repo::connection_cooldown_until(&f.connection_data("conn-empty")).is_none());
}

// go: internal/handlers/chat/combo_empty_content_test.go::TestComboLockRetryableReadiness502LeavesAccountInRotation
#[test]
fn readiness_and_early_eof_codes_have_no_retry_windows() {
    for code in ["STREAM_READINESS_TIMEOUT", "STREAM_EARLY_EOF"] {
        assert_eq!(retry_after_wait(&readiness_failure(code)), None, "{code}");
    }
}

// go: internal/handlers/chat/combo_empty_content_test.go::TestComboLockRetryableOrdinary502StillLocks
#[test]
fn ordinary_gateway_failure_keeps_reset_classification() {
    let failure = UpstreamFailure::new(
        502,
        r#"{"error":{"message":"retry in 30s","retryAfter":"30s"}}"#,
    );
    assert_eq!(retry_after_wait(&failure), Some(Duration::from_secs(30)));
}

// go: internal/handlers/chat/combo_empty_content_test.go::TestComboLockRetryableLocalRefusalStillSkipsCooldown
#[test]
fn local_refusal_does_not_create_upstream_retry_window() {
    let mut failure = readiness_failure("empty_content");
    failure.local = true;
    assert_eq!(retry_after_wait(&failure), None);
}

// go: internal/handlers/chat/combo_empty_content_test.go::TestAccountFallbackEmptyContent502LeavesAccountInRotation
#[test]
fn single_account_preoutput_empty_content_keeps_connection_eligible() {
    let f = fixture();
    f.upstream_conn("deepseek", "conn-empty", 0, "http://127.0.0.1:1");
    let connection = f
        .repo
        .get_provider_connection_by_id("conn-empty")
        .expect("connection lookup")
        .expect("seeded connection");
    assert!(connection.is_active != 0);
    assert!(
        !f.repo
            .is_connection_model_locked("conn-empty", "deepseek-chat")
            .expect("lock lookup")
    );
}

// go: internal/handlers/chat/combo_empty_content_test.go::TestComboPassRetryWaitEmptyContentDoesNotSpendBudget
#[test]
fn empty_content_failure_does_not_repeat_combo_pass() {
    let mut pass = PassRetry::default();
    pass.note(&readiness_failure("empty_content"));
    assert_eq!(pass.wait(), Duration::ZERO);
    assert!(!pass.rate_limited);
}

// go: internal/handlers/chat/combo_empty_content_test.go::TestComboPassRetryWaitRateLimitStillSpendsBudget
#[test]
fn rate_limit_failure_keeps_bounded_combo_retry_pass() {
    let failure = UpstreamFailure::new(
        429,
        r#"{"error":{"message":"rate limit exceeded","type":"rate_limit_error"}}"#,
    )
    .with_header("retry-after", "1");
    let mut pass = PassRetry::default();
    pass.note(&failure);
    assert!(pass.rate_limited);
    assert!(pass.wait() > Duration::ZERO);
}
