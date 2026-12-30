use std::time::Duration;

use super::*;

#[test]
fn context_window_phrases() {
    let positive = [
        r#"{"error":{"message":"This model's maximum context length is 128000 tokens. However, your messages resulted in 130000 tokens.","code":"context_length_exceeded"}}"#,
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 210000 tokens > 200000 maximum"}}"#,
        r#"{"error":{"code":400,"message":"The input token count (1200000) exceeds the maximum number of tokens allowed (1048576)."}}"#,
        "Input is too long for requested model.",
        r#"{"error":{"message":"current length is 300000 while limit is 200000"}}"#,
        r#"{"error":{"message":"maximum input length is 5120 tokens, but you requested 6000"}}"#,
    ];
    for body in positive {
        assert!(looks_like_context_window(body), "{body}");
    }
    let negative = [
        "Rate limit reached for gpt-5-codex: too many tokens per min. Limit 30000, Requested 31000.",
        r#"{"error":{"message":"Invalid 'user': string too long. Expected a string with maximum length 256"}}"#,
        r#"{"error":{"message":"string_above_max_length"}}"#,
        r#"{"error":{"message":"Incorrect API key provided"}}"#,
        "",
    ];
    for body in negative {
        assert!(!looks_like_context_window(body), "{body}");
    }
}

#[test]
fn auth_phrases() {
    for body in [
        r#"{"errors":[{"code":9106,"message":"Authentication failed"}]}"#,
        r#"{"error":"invalid api key"}"#,
        "Incorrect API key provided",
        r#"{"error":{"message":"Invalid x-api-key"}}"#,
        r#"{"error":{"message":"Authorization: invalid token"}}"#,
    ] {
        assert!(looks_like_auth_error(body), "{body}");
    }
    for body in [r#"{"error":{"message":"internal server error"}}"#, ""] {
        assert!(!looks_like_auth_error(body), "{body}");
    }
}

#[test]
fn content_filter_phrases() {
    for body in [
        r#"{"error":{"code":"content_policy_violation","message":"Your request was rejected"}}"#,
        "The response was filtered due to the prompt triggering Azure OpenAI's content management policy.",
        r#"{"error":{"message":"The response was blocked"}}"#,
    ] {
        assert!(looks_like_content_filter(body), "{body}");
    }
    for body in [r#"{"error":{"message":"model not found"}}"#, ""] {
        assert!(!looks_like_content_filter(body), "{body}");
    }
}

#[test]
fn body_error_code_cases() {
    let cases = [
        (
            r#"{"error":{"code":429,"message":"Resource exhausted","status":"RESOURCE_EXHAUSTED"}}"#,
            429,
        ),
        (r#"{"error":{"code":"429","message":"x"}}"#, 429),
        (
            r#"{"error":{"status":"RESOURCE_EXHAUSTED","message":"x"}}"#,
            429,
        ),
        (r#"{"error":{"status":"UNAVAILABLE"}}"#, 503),
        (r#"{"error":{"status":"DEADLINE_EXCEEDED"}}"#, 504),
        (r#"{"code":503}"#, 503),
        (r#"{"error":{"code":"insufficient_quota"}}"#, 0),
        (r#"{"error":{"code":6000}}"#, 0),
        ("not json", 0),
        ("", 0),
    ];
    for (body, want) in cases {
        assert_eq!(body_error_code(body.as_bytes()), want, "{body}");
    }
}

#[test]
fn rate_limit_wrapped() {
    for body in [
        r#"{"error":{"code":429,"message":"Resource exhausted"}}"#,
        r#"{"error":{"message":"Request too large for gpt-4o on tokens per min (TPM)"}}"#,
        r#"{"error":{"message":"service tier capacity exceeded"}}"#,
        r#"{"error":{"message":"quota exceeded"}}"#,
        r#"{"error":{"status":"RESOURCE_EXHAUSTED"}}"#,
    ] {
        assert!(looks_like_rate_limit_wrapped(body.as_bytes()), "{body}");
    }
    for body in [
        r#"{"error":{"message":"internal error"}}"#,
        r#"{"error":{"message":"not found"}}"#,
    ] {
        assert!(!looks_like_rate_limit_wrapped(body.as_bytes()), "{body}");
    }
}

#[test]
fn retry_after_cap() {
    let h = Duration::from_secs;
    assert_eq!(cap_retry_after(h(30)), h(30));
    assert_eq!(
        cap_retry_after(MAX_RETRY_AFTER_HEADER),
        MAX_RETRY_AFTER_HEADER
    );
    assert_eq!(cap_retry_after(h(86_400)), MAX_RETRY_AFTER_HEADER);
    assert_eq!(cap_retry_after(Duration::ZERO), Duration::ZERO);
}

#[test]
fn stream_error_frames() {
    use Kind::*;
    use Scope::*;
    let cases = [
        (
            r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
            Upstream,
            Provider,
            529,
        ),
        (
            r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#,
            RateLimit,
            Account,
            429,
        ),
        (
            r#"{"error":{"message":"Rate limit reached","type":"tokens","code":"429"}}"#,
            RateLimit,
            Account,
            429,
        ),
        (
            r#"{"error":{"message":"This model's maximum context length is 8192 tokens","type":"invalid_request_error","code":"context_length_exceeded"}}"#,
            ContextWindow,
            Model,
            0,
        ),
        (
            r#"{"error":{"code":429,"message":"Resource has been exhausted","status":"RESOURCE_EXHAUSTED"}}"#,
            RateLimit,
            Account,
            429,
        ),
        (
            r#"{"error":{"code":503,"message":"The model is overloaded.","status":"UNAVAILABLE"}}"#,
            Upstream,
            Provider,
            503,
        ),
        (
            r#"{"error":"model not found: foo"}"#,
            ModelUnavailable,
            Model,
            0,
        ),
        (
            r#"{"error":{"message":"invalid x-api-key","type":"authentication_error"}}"#,
            Auth,
            Account,
            0,
        ),
        (
            r#"{"error":{"message":"Invalid API key provided."}}"#,
            Auth,
            Account,
            0,
        ),
        (
            r#"{"error":{"message":"Your request was rejected as a result of our safety system"}}"#,
            ContentFilter,
            Request,
            0,
        ),
    ];
    for (payload, kind, scope, status) in cases {
        let c = stream_error_frame(payload.as_bytes()).unwrap_or_else(|| panic!("{payload}"));
        assert_eq!(
            (c.kind, c.scope, c.status_code),
            (kind, scope, status),
            "{payload}"
        );
    }
    for payload in [
        r#"{"choices":[{"delta":{"content":"no error here"}}]}"#,
        r#"{"type":"message_start","message":{"usage":{"input_tokens":1}}}"#,
        r#"{"error":null,"choices":[]}"#,
        r#"{"type":"response.failed","error":{"message":"handled by its codec"}}"#,
        "[DONE]",
        "",
        "{}",
    ] {
        assert!(
            stream_error_frame(payload.as_bytes()).is_none(),
            "{payload}"
        );
    }
}

#[test]
fn classify_detail_precedence() {
    use Kind::*;
    use Scope::*;
    // (type, code, status, message, kind, scope, status_code)
    let cases = [
        (
            "rate_limit_error",
            503,
            "",
            "model not found",
            RateLimit,
            Account,
            503,
        ),
        ("overloaded_error", 0, "", "", Upstream, Provider, 529),
        (
            "",
            400,
            "",
            "your request was rejected as a result of our safety system",
            ContentFilter,
            Request,
            400,
        ),
        ("", 400, "", "prompt is too long", ContextWindow, Model, 400),
        ("", 0, "", "Invalid API key provided.", Auth, Account, 0),
        ("", 429, "", "invalid api key", Auth, Account, 429),
        ("", 429, "", "", RateLimit, Account, 429),
        ("", 404, "", "", ModelUnavailable, Model, 404),
        ("", 504, "", "", Timeout, Provider, 504),
        ("", 400, "", "", BadRequest, Request, 400),
        ("", 503, "", "", Upstream, Provider, 503),
        ("", 0, "RESOURCE_EXHAUSTED", "", RateLimit, Account, 429),
        ("", 500, "", "", Upstream, Provider, 500),
        (
            "billing_error",
            429,
            "RESOURCE_EXHAUSTED",
            "rate limit reached",
            QuotaExhausted,
            Account,
            429,
        ),
    ];
    for (ty, code, status, msg, kind, scope, sc) in cases {
        let c = classify_detail(ty, code, status, msg);
        assert_eq!(
            (c.kind, c.scope, c.status_code),
            (kind, scope, sc),
            "{ty}/{code}/{status}/{msg}"
        );
    }
}

#[test]
fn default_scope_per_kind() {
    use Kind::*;
    use Scope::*;
    for (kind, want) in [
        (ModelUnavailable, Model),
        (ContextWindow, Model),
        (Auth, Account),
        (RateLimit, Account),
        (QuotaExhausted, Account),
        (Upstream, Provider),
        (Timeout, Provider),
        (BadRequest, Request),
        (ContentFilter, Request),
    ] {
        assert_eq!(kind.default_scope(), want, "{kind:?}");
    }
}

#[test]
fn nvidia_degraded_is_model_scoped() {
    use Kind::*;
    use Scope::*;
    for (code, msg, kind, scope) in [
        (
            400,
            "DEGRADED function cannot be invoked",
            ModelUnavailable,
            Model,
        ),
        (0, "the model cluster is degraded", ModelUnavailable, Model),
        (503, "DEGRADED", ModelUnavailable, Model),
        (400, "invalid request", BadRequest, Request),
        (400, "Unsupported parameter: 'top_p' is not supported with this model.", BadRequest, Request),
        (400, "The model `x` is not supported", ModelUnavailable, Model),
    ] {
        let c = classify_detail("", code, "", msg);
        assert_eq!((c.kind, c.scope), (kind, scope), "{msg}");
    }
}

#[test]
fn credits_gate_400_needs_structured_code() {
    use Kind::*;
    use Scope::*;
    for (code, msg, kind, scope) in [
        (
            400,
            "insufficient_quota: exceeded your current quota",
            BadRequest,
            Request,
        ),
        (
            400,
            "your credit balance is too low to access the API",
            BadRequest,
            Request,
        ),
        (
            402,
            "insufficient_quota: exceeded your current quota",
            QuotaExhausted,
            Account,
        ),
        (429, "credit balance is too low", QuotaExhausted, Account),
        (
            400,
            "too many requests, rate limit reached",
            RateLimit,
            Account,
        ),
        (403, "Insufficient points", QuotaExhausted, Account),
        (400, "insufficient_points", QuotaExhausted, Account),
    ] {
        let c = classify_detail("", code, "", msg);
        assert_eq!((c.kind, c.scope), (kind, scope), "{code} {msg}");
    }
    assert!(looks_like_credits_exhausted("Insufficient points"));
}

#[test]
fn credit_error_code_detection() {
    for (body, want) in [
        (r#"{"error":{"code":"insufficient_quota"}}"#, true),
        (r#"{"code":"credit_balance_too_low"}"#, true),
        (r#"{"error":{"code":"insufficient_user_quota"}}"#, true),
        (r#"{"error":{"code":"credit_balance_exhausted"}}"#, true),
        (r#"{"error":{"code":" Insufficient_Quota "}}"#, true),
        (
            r#"{"error":{"code":"insufficient_points","message":"Insufficient points"}}"#,
            true,
        ),
        (r#"{"error":{"code":429}}"#, false),
        (r#"{"error":{"code":"model_not_found"}}"#, false),
        (r#"{"error":{"message":"insufficient_quota"}}"#, false),
        ("insufficient_quota", false),
        ("", false),
    ] {
        assert_eq!(
            looks_like_credit_error_code(body.as_bytes()),
            want,
            "{body}"
        );
    }
    assert!(looks_like_credit_error_code_string("insufficient_points"));
}

#[test]
fn classify_body_uses_error_envelope_precedence() {
    let c = classify_body(
        503,
        br#"{"error":{"type":"rate_limit_error","message":"model not found","code":429}}"#,
    );
    assert_eq!(
        (c.kind, c.scope, c.status_code),
        (Kind::RateLimit, Scope::Account, 429)
    );
    let c = classify_body(404, br#"{"error":"model not found: x"}"#);
    assert_eq!(
        (c.kind, c.scope, c.status_code),
        (Kind::ModelUnavailable, Scope::Model, 404)
    );
}

#[test]
fn body_error_code_prefers_error_then_root() {
    for (body, expected) in [
        (br#"{"error":{"code":429}}"#.as_slice(), 429),
        (br#"{"error":{"status":"UNAVAILABLE"}}"#.as_slice(), 503),
        (br#"{"error":null,"code":503}"#.as_slice(), 503),
        (
            br#"{"error":{"code":"insufficient_quota"},"code":400}"#.as_slice(),
            400,
        ),
    ] {
        assert_eq!(body_error_code(body), expected);
    }
}

#[test]
fn cooldown_policy_and_retry_header_cap_are_stable() {
    let rate = classify_detail("", 429, "", "");
    assert_eq!(
        cooldown_for(&rate),
        Cooldown {
            retryable: true,
            duration: Duration::from_secs(30)
        }
    );
    let quota = classify_detail("billing_error", 402, "", "");
    assert_eq!(cooldown_for(&quota).duration, Duration::from_secs(86_400));
}

#[test]
fn credit_code_needs_no_prose_on_400() {
    let bodies = [
        (
            "insufficient_quota",
            r#"{"error":{"code":"insufficient_quota","message":"リクエストの上限に達しました"}}"#,
            "リクエストの上限に達しました",
        ),
        (
            "insufficient_user_quota",
            r#"{"error":{"code":"insufficient_user_quota","message":"ご利用いただけるクレジットがありません"}}"#,
            "ご利用いただけるクレジットがありません",
        ),
        (
            "insufficient_balance",
            r#"{"error":{"code":"insufficient_balance","message":"saldo tidak mencukupi"}}"#,
            "saldo tidak mencukupi",
        ),
        (
            "billing_hard_limit_reached",
            r#"{"error":{"code":"billing_hard_limit_reached","message":"La quota è terminata"}}"#,
            "La quota è terminata",
        ),
        (
            "credit_balance_too_low",
            r#"{"error":{"code":"credit_balance_too_low","message":"Kein Guthaben mehr"}}"#,
            "Kein Guthaben mehr",
        ),
        (
            "credit_balance_exhausted",
            r#"{"error":{"code":"credit_balance_exhausted","message":"credito esaurito"}}"#,
            "credito esaurito",
        ),
    ];
    for (code, body, msg) in bodies {
        assert!(looks_like_credit_error_code(body.as_bytes()), "{code}");
        assert!(
            !looks_like_credits_exhausted(msg),
            "{code}: phrase table matches prose"
        );
        assert!(
            super::body::credits_exhausted_for_status(400, msg, Some(body.as_bytes())),
            "{code}"
        );
    }
    assert!(!super::body::credits_exhausted_for_status(
        400,
        "insufficient_quota",
        None
    ));
}

// go: internal/errclass/credits_code_park_test.go::TestCreditsExhaustedForStatus_CreditCodeNeedsNoProse
#[test]
fn credits_exhausted_for_status_credit_code_needs_no_prose() {
    let bodies = [
        r#"{"error":{"code":"insufficient_quota","message":"リクエストの上限に達しました"}}"#,
        r#"{"error":{"code":"insufficient_user_quota","message":"ご利用いただけるクレジットがありません"}}"#,
        r#"{"error":{"code":"insufficient_balance","message":"saldo tidak mencukupi"}}"#,
        r#"{"error":{"code":"billing_hard_limit_reached","message":"La quota è terminata"}}"#,
        r#"{"error":{"code":"credit_balance_too_low","message":"Kein Guthaben mehr"}}"#,
        r#"{"error":{"code":"credit_balance_exhausted","message":"credito esaurito"}}"#,
    ];
    for body in bodies {
        let message = serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(str::to_owned))
            .unwrap_or_else(|| body.to_owned());
        assert!(looks_like_credit_error_code(body.as_bytes()), "{body}");
        assert!(!looks_like_credits_exhausted(&message), "{body}");
        assert!(
            body::credits_exhausted_for_status(400, &message, Some(body.as_bytes())),
            "{body}"
        );
    }
    assert!(!body::credits_exhausted_for_status(
        400,
        "insufficient_quota",
        None
    ));
}
