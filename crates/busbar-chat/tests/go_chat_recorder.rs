use busbar_chat::attempt_recorder::*;
use busbar_chat::smart_router::SmartRouteState;
use busbar_core::Error;

fn attempt(conn: &str, status: i64) -> FallbackAttempt {
    FallbackAttempt {
        connection_id: conn.into(),
        status_code: status,
        ..FallbackAttempt::default()
    }
}

// go: internal/handlers/chat/attempt_recorder_lazy_test.go::TestFallbackAttemptRecorder_EmptyRecorderSnapshotsNil
#[test]
fn empty_recorder_snapshots_nil() {
    let recorder = FallbackAttemptRecorder::new();
    assert_eq!(recorder.snapshot(), None);
    recorder.record(attempt("c1", 500));
    recorder.record(attempt("c2", 503));
    let got = recorder.snapshot().expect("two attempts");
    assert_eq!(got.len(), 2);
    assert_eq!(
        (got[0].connection_id.as_str(), got[1].connection_id.as_str()),
        ("c1", "c2")
    );
    for _ in 0..MAX_FALLBACK_ATTEMPTS + 5 {
        recorder.record(attempt("filler", 0));
    }
    assert_eq!(
        recorder.snapshot().expect("bounded").len(),
        MAX_FALLBACK_ATTEMPTS
    );
}

// go: internal/handlers/chat/attempt_recorder_test.go::TestFallbackAttemptRecorder_RecordAndSnapshot
#[test]
fn recorder_records_and_snapshots_in_order() {
    let recorder = FallbackAttemptRecorder::new();
    recorder.record(FallbackAttempt {
        connection_id: "c1".into(),
        account: "a1".into(),
        provider: "p1".into(),
        model: "m1".into(),
        status_code: 500,
        error: "boom".into(),
        latency_ms: 12,
    });
    recorder.record(FallbackAttempt {
        connection_id: "c2".into(),
        account: "a2".into(),
        provider: "p2".into(),
        model: "m2".into(),
        status_code: 503,
        error: String::new(),
        latency_ms: 34,
    });
    let got = recorder.snapshot().expect("snapshot");
    assert_eq!(got.len(), 2);
    assert_eq!(
        (got[0].connection_id.as_str(), got[1].connection_id.as_str()),
        ("c1", "c2")
    );
    assert_eq!(got[0].error, "boom");
}

// go: internal/handlers/chat/attempt_recorder_test.go::TestFallbackAttemptRecorder_CapacityLimit
#[test]
fn recorder_capacity_limit() {
    let recorder = FallbackAttemptRecorder::new();
    for _ in 0..MAX_FALLBACK_ATTEMPTS + 5 {
        recorder.record(attempt("c", 0));
    }
    assert_eq!(
        recorder.snapshot().expect("snapshot").len(),
        MAX_FALLBACK_ATTEMPTS
    );
}

// go: internal/handlers/chat/attempt_recorder_test.go::TestFallbackAttemptRecorder_NilSafety
#[test]
fn recording_without_a_recorder_is_a_no_op() {
    // A request with no recorder installed records nothing and reads nothing.
    record_attempt(None, "c", "a", "p", "m", 500, None, 1);
    assert_eq!(attempt_count(None), 1);
}

// go: internal/handlers/chat/attempt_recorder_test.go::TestFallbackAttemptRecorder_ContextPropagation
#[test]
fn recorder_clones_share_one_trail() {
    // The request context hands every stage the same recorder: a clone writes to one trail.
    let recorder = FallbackAttemptRecorder::new();
    let carried = recorder.clone();
    carried.record(attempt("c", 500));
    assert_eq!(recorder.snapshot().expect("shared").len(), 1);
    assert_eq!(FallbackAttemptRecorder::new().snapshot(), None);
}

// go: internal/handlers/chat/attempt_recorder_test.go::TestRecordAttemptFromContext
#[test]
fn record_attempt_from_context() {
    let recorder = FallbackAttemptRecorder::new();
    record_attempt(
        None,
        "ignored",
        "ignored",
        "ignored",
        "ignored",
        200,
        Some(&Error::Transport("ignored".into())),
        1,
    );
    assert_eq!(recorder.snapshot(), None);
    let r = Some(&recorder);
    record_attempt(
        r,
        "c1",
        "a1",
        "p1",
        "m1",
        0,
        Some(&Error::Upstream {
            status: 429,
            body: String::new(),
        }),
        10,
    );
    record_attempt(
        r,
        "c2",
        "a2",
        "p2",
        "m2",
        503,
        Some(&Error::Internal("plain failure".into())),
        20,
    );
    record_attempt(
        r,
        "c3",
        "a3",
        "p3",
        "m3",
        0,
        Some(&Error::Internal("unknown failure".into())),
        30,
    );
    record_attempt(r, "c4", "a4", "p4", "m4", 204, None, 40);
    let got = recorder.snapshot().expect("four attempts");
    assert_eq!(got.len(), 4);
    assert_eq!(
        got.iter().map(|a| a.status_code).collect::<Vec<_>>(),
        vec![429, 503, 500, 204]
    );
    assert_eq!(got[3].error, "");
    let max = MAX_PERSISTED_ERROR_LEN + "...[truncated]".len();
    for attempt in &got[..3] {
        assert!(
            !attempt.error.is_empty() && attempt.error.len() <= max,
            "{attempt:?}"
        );
    }
}

// go: internal/handlers/chat/attempt_recorder_test.go::TestRecordAttemptFromContext_KeepsUnrecognisedUpstreamBody
#[test]
fn record_attempt_keeps_unrecognised_upstream_body() {
    let recorder = FallbackAttemptRecorder::new();
    let body =
        r#"{"success":false,"errors":[{"code":7003,"message":"cf tool round-trip rejected"}]}"#;
    record_attempt(
        Some(&recorder),
        "cf",
        "a",
        "cloudflare-ai",
        "@cf/meta/llama-3.1-8b-instruct-fp8-fast",
        0,
        Some(&Error::Upstream {
            status: 400,
            body: body.into(),
        }),
        1,
    );
    let got = recorder.snapshot().expect("one attempt");
    assert_eq!(got.len(), 1);
    assert!(
        got[0].error.contains("cf tool round-trip rejected"),
        "{}",
        got[0].error
    );
    assert_eq!(got[0].status_code, 400);
}

// go: internal/handlers/chat/attempt_recorder_test.go::TestRecordAttemptFromContext_TruncatesLongUpstreamBody
#[test]
fn record_attempt_truncates_long_upstream_body() {
    let recorder = FallbackAttemptRecorder::new();
    let long = "x".repeat(MAX_PERSISTED_ERROR_LEN + 100);
    record_attempt(
        Some(&recorder),
        "cf",
        "a",
        "p",
        "m",
        0,
        Some(&Error::Upstream {
            status: 400,
            body: long,
        }),
        1,
    );
    let got = recorder.snapshot().expect("one attempt");
    assert!(got[0].error.ends_with("...[truncated]"), "{}", got[0].error);
    assert!(got[0].error.len() <= MAX_PERSISTED_ERROR_LEN + "...[truncated]".len());
}

fn smart_state() -> SmartRouteState {
    SmartRouteState {
        combo_name: "fast".into(),
        session_id: "s1".into(),
        active_model: "provider-a/model-x".into(),
        via: "smart-choice".into(),
        confidence: 0.87,
    }
}

fn names(factors: &[RouteDecisionFactor]) -> Vec<&str> {
    factors.iter().map(|f| f.name.as_str()).collect()
}

// go: internal/handlers/chat/route_decision_test.go::TestRecordRouteDecisionCapturesComboRouting
#[test]
fn record_route_decision_captures_combo_routing() {
    let recorder = FallbackAttemptRecorder::new();
    let both = [
        "provider-a/model-x".to_owned(),
        "provider-b/model-y".to_owned(),
    ];
    record_route_decision(
        Some(&recorder),
        "fast",
        "smart",
        &both,
        &both,
        Some(&smart_state()),
        false,
    );
    let factors = recorder.route_decision_snapshot();
    assert_eq!(factors.len(), 2, "{factors:?}");
    let combo = &factors[0];
    assert_eq!(
        (combo.name.as_str(), combo.status.as_str()),
        ("Combo routing", "positive")
    );
    assert_eq!((combo.weight, combo.contribution), (0.25, 0.25));
    for want in [
        "fast",
        "strategy=smart",
        "candidates=2",
        "provider-a/model-x",
    ] {
        assert!(combo.value.contains(want), "{} missing {want}", combo.value);
    }
    let smart = &factors[1];
    assert_eq!(smart.name, "Smart router");
    assert!(
        smart.value.contains("0.87") && smart.value.contains("provider-a/model-x"),
        "{}",
        smart.value
    );
    assert_eq!(smart.contribution, 0.87);
}

// go: internal/handlers/chat/route_decision_test.go::TestRecordRouteDecisionWithoutSmartState
#[test]
fn record_route_decision_without_smart_state() {
    let recorder = FallbackAttemptRecorder::new();
    let candidates = ["a".to_owned(), "b".to_owned()];
    let ordered = ["b".to_owned(), "a".to_owned()];
    record_route_decision(
        Some(&recorder),
        "mixed",
        "cascade",
        &candidates,
        &ordered,
        None,
        false,
    );
    let factors = recorder.route_decision_snapshot();
    assert_eq!(factors.len(), 1, "{factors:?}");
    assert!(
        factors[0].value.contains("strategy=cascade") && factors[0].value.contains("order=b,a")
    );
}

// go: internal/handlers/chat/route_decision_test.go::TestDirectRouteDecisionRecordsFactor
#[test]
fn direct_route_decision_records_factor() {
    let recorder = FallbackAttemptRecorder::new();
    record_direct_route_decision(Some(&recorder), "openai", "gpt-5");
    let factors = recorder.route_decision_snapshot();
    assert_eq!(factors.len(), 1);
    let f = &factors[0];
    assert_eq!(
        (f.name.as_str(), f.status.as_str(), f.weight, f.contribution),
        ("Direct routing", "neutral", 0.25, 0.15)
    );
    assert!(f.value.contains("openai/gpt-5"));
}

// go: internal/handlers/chat/route_decision_test.go::TestRouteDecisionAppendsOutcomeFactors
#[test]
fn route_decision_appends_outcome_factors() {
    let recorder = FallbackAttemptRecorder::new();
    recorder.record(FallbackAttempt {
        provider: "other".into(),
        model: "m1".into(),
        status_code: 429,
        error: "rate limited".into(),
        latency_ms: 90,
        ..FallbackAttempt::default()
    });
    let target = DecisionTarget {
        provider: "openai",
        model: "gpt-5",
        cache_source: "semantic",
    };
    let factors = recorder.route_decision(Some(&target), "success", 200, 1200);
    assert_eq!(
        names(&factors),
        [
            "Provider target",
            "Request outcome",
            "Latency",
            "Cache",
            "Failover"
        ]
    );
    let outcome = &factors[1];
    assert_eq!(
        (
            outcome.status.as_str(),
            outcome.weight,
            outcome.contribution
        ),
        ("positive", 0.2, 0.2)
    );
    assert!(factors[2].status == "positive" && factors[2].value.contains("1200ms"));
    assert!(factors[3].status == "positive" && factors[3].value.contains("semantic"));
    let failover = &factors[4];
    assert!(
        failover.status == "warning"
            && failover.value.contains("429")
            && failover.value.contains("other/m1")
    );
}

// go: internal/handlers/chat/route_decision_test.go::TestRouteDecisionFailureOutcomeIsNegative
#[test]
fn route_decision_failure_outcome_is_negative() {
    let recorder = FallbackAttemptRecorder::new();
    let target = DecisionTarget {
        provider: "openai",
        model: "gpt-5",
        cache_source: "",
    };
    let factors = recorder.route_decision(Some(&target), "error", 502, 20_000);
    assert!(
        factors[1].status == "negative" && factors[1].contribution == 0.0,
        "{:?}",
        factors[1]
    );
    assert_eq!(factors[2].status, "negative");
}

// go: internal/handlers/chat/route_decision_test.go::TestRequestDetailRowCarriesRouteDecision
#[test]
fn request_detail_row_carries_route_decision() {
    let factors = vec![RouteDecisionFactor {
        name: "Combo routing".into(),
        value: "fast".into(),
        status: "positive".into(),
        weight: 0.25,
        contribution: 0.25,
    }];
    let input = busbar_chat::usage_log::DetailRowInput {
        id: "1750000000-gpt-5".into(),
        decision: factors,
        ..Default::default()
    };
    let text =
        serde_json::to_string(&busbar_chat::usage_log::request_detail_row(&input)).expect("marshal");
    assert!(
        text.contains(r#""routeDecision":[{"name":"Combo routing","value":"fast","status":"positive","weight":0.25,"contribution":0.25}]"#),
        "{text}"
    );
    let bare = busbar_chat::usage_log::DetailRowInput {
        id: "x".into(),
        ..Default::default()
    };
    let empty =
        serde_json::to_string(&busbar_chat::usage_log::request_detail_row(&bare)).expect("marshal");
    assert!(!empty.contains("routeDecision"));
}

// go: internal/handlers/chat/route_headers_test.go::TestRouteHeaders_SingleModel
#[test]
fn route_headers_single_model() {
    let mut headers = http::HeaderMap::new();
    inject_route_headers(
        &mut headers,
        route_headers_enabled(None),
        "anthropic",
        "claude-3.5-sonnet",
        "",
        1,
    );
    assert_eq!(headers["x-busbar-provider"], "anthropic");
    assert_eq!(headers["x-busbar-model"], "claude-3.5-sonnet");
    assert!(headers.get("x-busbar-combo").is_none());
    assert_eq!(headers["x-busbar-attempts"], "1");
}

// go: internal/handlers/chat/route_headers_test.go::TestRouteHeaders_ComboAndAttempts
#[test]
fn route_headers_combo_and_attempts() {
    let mut headers = http::HeaderMap::new();
    inject_route_headers(
        &mut headers,
        route_headers_enabled(None),
        "openai",
        "gpt-4o",
        "my-combo",
        3,
    );
    assert_eq!(headers["x-busbar-provider"], "openai");
    assert_eq!(headers["x-busbar-model"], "gpt-4o");
    assert_eq!(headers["x-busbar-combo"], "my-combo");
    assert_eq!(headers["x-busbar-attempts"], "3");
}

// go: internal/handlers/chat/route_headers_test.go::TestRouteHeaders_Disabled
#[test]
fn route_headers_disabled() {
    for value in ["0", "false", "FALSE"] {
        let mut headers = http::HeaderMap::new();
        inject_route_headers(
            &mut headers,
            route_headers_enabled(Some(value)),
            "anthropic",
            "claude-3",
            "combo",
            1,
        );
        assert!(headers.get("x-busbar-provider").is_none(), "{value}");
    }
}

