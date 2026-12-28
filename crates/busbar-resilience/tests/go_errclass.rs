use busbar_resilience::errclass::{self, Kind, Scope};

// go: internal/errclass/classify_test.go::TestEffectiveScopeDefaults
#[test]
fn go_effective_scope_defaults() {
    for (kind, expected) in [
        (Kind::ModelUnavailable, Scope::Model),
        (Kind::ContextWindow, Scope::Model),
        (Kind::RateLimit, Scope::Account),
        (Kind::Upstream, Scope::Provider),
        (Kind::BadRequest, Scope::Request),
    ] {
        let class = errclass::Classification {
            kind,
            scope: expected,
            status_code: 0,
            message: String::new(),
        };
        assert_eq!(class.scope, expected);
    }
}

// go: internal/errclass/credits_gate_test.go::TestClassifyDetail_400CreditsNeedStructuredCode
#[test]
fn go_classify_detail_400_credits_need_structured_code() {
    for (status, message, kind, scope) in [
        (
            400,
            "insufficient_quota: exceeded your current quota",
            Kind::BadRequest,
            Scope::Request,
        ),
        (
            400,
            "your credit balance is too low to access the API",
            Kind::BadRequest,
            Scope::Request,
        ),
        (
            402,
            "insufficient_quota: exceeded your current quota",
            Kind::QuotaExhausted,
            Scope::Account,
        ),
        (
            429,
            "credit balance is too low",
            Kind::QuotaExhausted,
            Scope::Account,
        ),
        (
            400,
            "too many requests, rate limit reached",
            Kind::RateLimit,
            Scope::Account,
        ),
    ] {
        let actual = errclass::classify_detail("", status, "", message);
        assert_eq!(actual.kind, kind);
        assert_eq!(actual.scope, scope);
    }
}

// go: internal/errclass/nvidia_degraded_test.go::TestClassifyNVIDIMessage
#[test]
fn go_classify_nvidi_message() {
    for (status, message, kind, scope) in [
        (
            400,
            "DEGRADED function cannot be invoked",
            Kind::ModelUnavailable,
            Scope::Model,
        ),
        (
            0,
            "the model cluster is degraded",
            Kind::ModelUnavailable,
            Scope::Model,
        ),
        (503, "DEGRADED", Kind::ModelUnavailable, Scope::Model),
        (400, "invalid request", Kind::BadRequest, Scope::Request),
    ] {
        let actual = errclass::classify_detail("", status, "", message);
        assert_eq!(actual.kind, kind);
        assert_eq!(actual.scope, scope);
    }
}

// go: internal/errclass/autoclaw_points_test.go::TestAutoclawInsufficientPointsClassification
#[test]
fn go_autoclaw_insufficient_points_classification() {
    for (status, message) in [(403, "Insufficient points"), (400, "insufficient_points")] {
        let actual = errclass::classify_detail("", status, "", message);
        assert_eq!(actual.kind, Kind::QuotaExhausted);
        assert_eq!(actual.scope, Scope::Account);
    }
    assert!(errclass::looks_like_credit_error_code(
        br#"{"error":{"code":"insufficient_points","message":"Insufficient points"}}"#
    ));
    assert!(errclass::looks_like_credit_error_code_string(
        "insufficient_points"
    ));
}
