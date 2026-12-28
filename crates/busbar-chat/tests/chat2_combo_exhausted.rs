use busbar_chat::retry::{PassRetry, UpstreamFailure};
use std::time::Duration;

const RATE_LIMIT_BODY: &[u8] =
    br#"{"error":{"message":"quota exceeded","type":"rate_limit_error","code":429}}"#;

// go: internal/handlers/chat/combo_exhausted_test.go::TestComboExhaustedCarriesResetTiming
#[test]
fn combo_pass_publishes_earliest_reset_in_error_body() {
    let mut pass = PassRetry::default();
    pass.note(&UpstreamFailure::new(
        429,
        br#"{"error":{"message":"first","retryAfter":"150s"}}"#,
    ));
    pass.note(&UpstreamFailure::new(
        429,
        br#"{"error":{"message":"second","retryAfter":"900s"}}"#,
    ));
    let (body, header) = pass.error_body(&UpstreamFailure::new(429, RATE_LIMIT_BODY));
    assert_eq!(header, Some(150));
    let value: serde_json::Value = serde_json::from_slice(&body).expect("JSON error envelope");
    assert_eq!(value["error"]["retry_after"], 150);
    assert!(
        value["error"]["reset_at"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    assert!(
        value["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("reset after")
    );
}

// go: internal/handlers/chat/combo_exhausted_test.go::TestPassRetryWriteError_ResetFieldBoundaries
#[test]
fn combo_pass_reset_fields_obey_boundary_inputs() {
    for (wait, body, expected_header, unchanged) in [
        (Duration::ZERO, RATE_LIMIT_BODY, None, true),
        (
            Duration::from_secs(120),
            b"<html>gateway timeout</html>".as_slice(),
            Some(120),
            true,
        ),
        (
            Duration::from_secs(120),
            br#"{"error":{"type":"rate_limit_error"}}"#.as_slice(),
            Some(120),
            true,
        ),
        (Duration::from_millis(100), RATE_LIMIT_BODY, Some(1), false),
    ] {
        let pass = PassRetry {
            earliest: wait,
            rate_limited: false,
        };
        let failure = UpstreamFailure::new(429, body);
        let (encoded, header) = pass.error_body(&failure);
        assert_eq!(header, expected_header);
        if unchanged {
            assert_eq!(encoded, body);
        } else {
            let value: serde_json::Value =
                serde_json::from_slice(&encoded).expect("error envelope");
            assert_eq!(value["error"]["retry_after"], 1);
            assert!(
                value["error"]["reset_at"]
                    .as_str()
                    .is_some_and(|value| !value.is_empty())
            );
        }
    }
}

// go: internal/handlers/chat/combo_exhausted_test.go::TestComboFinalNonRateLimitErrorHasNoBorrowedReset
#[test]
fn combo_pass_does_not_attach_rate_limit_reset_to_config_error() {
    let mut pass = PassRetry::default();
    pass.note(&UpstreamFailure::new(
        429,
        br#"{"error":{"message":"quota","retryAfter":"150s"}}"#,
    ));
    let config_body =
        br#"{"error":{"message":"missing_project_id","type":"invalid_request_error","code":422}}"#;
    let failure = UpstreamFailure::new(422, config_body);
    let (body, header) = pass.error_body(&failure);
    assert_eq!(header, None);
    assert_eq!(body, config_body);
}

// go: internal/handlers/chat/combo_exhausted_test.go::TestComboFinalRateLimitErrorKeepsReset
#[test]
fn combo_pass_keeps_earliest_reset_for_rate_limit_terminal() {
    let mut pass = PassRetry::default();
    pass.note(&UpstreamFailure::new(
        503,
        br#"{"error":{"message":"unavailable","retryAfter":"900s"}}"#,
    ));
    pass.note(&UpstreamFailure::new(
        429,
        br#"{"error":{"message":"quota","retryAfter":"150s"}}"#,
    ));
    let (body, header) = pass.error_body(&UpstreamFailure::new(429, RATE_LIMIT_BODY));
    assert_eq!(header, Some(150));
    let value: serde_json::Value = serde_json::from_slice(&body).expect("error envelope");
    assert_eq!(value["error"]["retry_after"], 150);
}
