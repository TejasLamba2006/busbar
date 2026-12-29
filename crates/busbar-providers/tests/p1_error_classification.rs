use busbar_providers::errors::{
    QUOTA_EXHAUSTED_COOLDOWN_MS, classify_error, classify_error_for_provider,
    escalating_lockout_cooldown_ms, is_model_fit_error, looks_like_credit_code,
};
use busbar_providers::{caps, custom_caps};

// go: internal/providers/errorclassify_codebuddy_test.go::TestClassifyErrorForProvider_CodebuddyIntlBlocks
#[test]
fn codebuddy_intl_blocks_back_off() {
    for message in ["11128:request illegal", "conversation id missing"] {
        let got = classify_error_for_provider(400, message, 0, "codebuddy-intl", None);
        assert!(got.should_fallback);
        assert_eq!(got.cooldown_ms, 2_000);
        assert_eq!(got.new_backoff_level, 1);
    }
}

// go: internal/providers/capabilities_jailbreak_test.go::TestIsJailbreakModel
#[test]
fn jailbreak_model_markers_match_segments_and_suffixes() {
    for (model, expected) in [
        ("llama-3-uncensored", true),
        ("qwen-unrestricted", true),
        ("dolphin-jailbreak", true),
        ("model-nsfw", true),
        ("mistral-no-filter", true),
        ("mistral-nofilter", true),
        ("yi-unfiltered", true),
        ("wizard-jailbroken", true),
        ("model_uncensored_v2", true),
        ("vendor.uncensored.7b", true),
        ("LLAMA-UNCENSORED", true),
        ("vendor/llama-uncensored", true),
        ("claude-x(high)", false),
        ("llama-uncensored(high)", true),
        ("gpt-4o", false),
        ("unrestrictedly-fast", false),
        ("jail-model", false),
        ("", false),
    ] {
        assert_eq!(caps::is_jailbreak_model(model), expected, "{model}");
    }
}

// go: internal/providers/capabilities_jailbreak_test.go::TestJailbreakFlagSurvivesPlainName
#[test]
fn saved_jailbreak_flag_survives_plain_model_name() {
    custom_caps::clear_custom_model_caps();
    custom_caps::set_custom_model_caps(
        "nara",
        "custom-jailbreak-flag-fixture",
        caps::Capabilities {
            jailbreak: true,
            ..caps::Capabilities::default()
        },
    );
    assert!(caps::get_capabilities_detail_for_model("nara", "custom-jailbreak-flag-fixture").jailbreak);
    custom_caps::clear_custom_model_caps();
}

// go: internal/providers/capabilities_jailbreak_test.go::TestJailbreakNameHeuristicAlone
#[test]
fn jailbreak_name_heuristic_sets_capability_detail() {
    custom_caps::clear_custom_model_caps();
    assert!(caps::get_capabilities_detail_for_model("nara", "llama-3-uncensored").jailbreak);
}

// go: internal/providers/capabilities_jailbreak_test.go::TestJailbreakAliasNames
#[test]
fn saved_jailbreak_alias_flags_set_detail() {
    for name in ["jailbreak", "uncensored", "unrestricted"] {
        custom_caps::clear_custom_model_caps();
        let model = format!("model-{name}");
        custom_caps::set_custom_model_caps(
            "nara",
            &model,
            caps::Capabilities {
                jailbreak: true,
                ..caps::Capabilities::default()
            },
        );
        assert!(
            caps::get_capabilities_detail_for_model("nara", &model).jailbreak,
            "{name}"
        );
    }
    custom_caps::clear_custom_model_caps();
}
// go: internal/providers/errorclassify_codebuddy_test.go::TestClassifyErrorForProvider_CodebuddyExponentialCeiling
#[test]
fn codebuddy_backoff_grows_and_caps() {
    for (level, expected) in [(0, 2_000), (1, 4_000), (2, 8_000)] {
        assert_eq!(
            classify_error_for_provider(400, "request illegal", level, "codebuddy-intl", None)
                .cooldown_ms,
            expected
        );
    }
    let capped = classify_error_for_provider(400, "request illegal", 15, "codebuddy-intl", None);
    assert!(capped.should_fallback);
    assert_eq!(capped.cooldown_ms, 300_000);
    assert_eq!(capped.new_backoff_level, 15);
}

// go: internal/providers/errorclassify_codebuddy_test.go::TestClassifyErrorForProvider_OtherProvidersStayRequestScoped
#[test]
fn codebuddy_block_phrases_stay_scoped() {
    for provider in ["openai", "codebuddy-cn", ""] {
        let got = classify_error_for_provider(400, "request illegal", 0, provider, None);
        assert!(!got.should_fallback);
        assert_eq!(got.cooldown_ms, 0);
    }
    assert!(!classify_error(400, "request illegal", 0, None).should_fallback);
}

// go: internal/providers/errorclassify_codebuddy_test.go::TestClassifyErrorForProvider_MalformedCodebuddyRequest
#[test]
fn malformed_codebuddy_request_stays_request_scoped() {
    let got = classify_error_for_provider(
        400,
        "first message is not system prompt",
        0,
        "codebuddy-intl",
        None,
    );
    assert!(!got.should_fallback);
    assert_eq!(got.cooldown_ms, 0);
}

// go: internal/providers/errorclassify_codebuddy_test.go::TestClassifyErrorForProvider_CbaiAliasResolves
#[test]
fn cbai_alias_uses_codebuddy_intl_rule() {
    let got = classify_error_for_provider(400, "request illegal", 0, "cbai", None);
    assert!(got.should_fallback);
    assert_eq!(got.cooldown_ms, 2_000);
    assert_eq!(got.new_backoff_level, 1);
}

// go: internal/providers/errorclassify_codebuddy_test.go::TestClassifyError_CodebuddyCodes
#[test]
fn codebuddy_codes_classify_on_owned_lanes() {
    for provider in ["codebuddy-cn", "codebuddy-intl", "cbcn", "cbai"] {
        let model = classify_error_for_provider(400, "11158: model_not_in_plan", 0, provider, None);
        assert!(model.should_fallback, "{provider}: {model:?}");
        let credits =
            classify_error_for_provider(400, "14018: credits exhausted", 0, provider, None);
        assert!(credits.should_fallback);
        assert_eq!(credits.cooldown_ms, 120_000);
        let restricted = classify_error_for_provider(
            400,
            "11140: account has been restricted due to unusual activity",
            0,
            provider,
            None,
        );
        assert!(restricted.should_fallback);
        assert_eq!(restricted.cooldown_ms, 1_800_000);
    }
}

// go: internal/providers/errorclassify_codebuddy_test.go::TestClassifyError_CodebuddyCodesStayOffOtherProviders
#[test]
fn codebuddy_codes_do_not_leak_to_other_providers() {
    for provider in ["openai", "kiro", "gemini", ""] {
        for body in [
            "11158: model_not_in_plan",
            "14018: credits exhausted",
            "11140: account has been restricted due to unusual activity",
        ] {
            assert!(
                !classify_error_for_provider(400, body, 0, provider, None).should_fallback,
                "{provider} {body}"
            );
        }
    }
}

// go: internal/providers/errorclassify_scope_test.go::TestErrorRulesKeepVendorCodesOutOfTheGenericTable
#[test]
fn provider_vendor_codes_do_not_become_generic_errors() {
    for code in [
        "rate_limit_exceeded",
        "creditlimitexceeded",
        "budgetlimiterror",
        "gousagelimiterror",
        "free_pi_token_expired",
        "11158",
        "model_not_in_plan",
        "14018",
        "11140",
    ] {
        let generic = classify_error_for_provider(400, code, 0, "openai", None);
        assert!(
            !generic.should_fallback,
            "generic 400 matched vendor code {code}"
        );
    }
}

// go: internal/providers/errorclassify_scope_test.go::TestProviderErrorRulesAreReachable
#[test]
fn provider_scoped_error_rules_are_reachable() {
    for (provider, message, cooldown) in [
        ("free-pi", "rate_limit_exceeded", 5_000),
        ("free-pi", "creditlimitexceeded", 120_000),
        ("fp", "rate_limit_exceeded", 5_000),
        ("codebuddy-cn", "11158", 120_000),
        ("codebuddy-intl", "11158", 120_000),
        ("cbai", "11158", 120_000),
        ("deepseek-web", "refused this account", 86_400_000),
        (
            "antigravity",
            "disabled in this account for violation",
            86_400_000,
        ),
        ("autoclaw", "810000", QUOTA_EXHAUSTED_COOLDOWN_MS),
        ("au", "810000", QUOTA_EXHAUSTED_COOLDOWN_MS),
    ] {
        let got = classify_error_for_provider(429, message, 0, provider, None);
        assert!(got.should_fallback, "{provider} {message}: {got:?}");
        assert_eq!(got.cooldown_ms, cooldown, "{provider} {message}");
    }
}

// go: internal/providers/errorclassify_scope_test.go::TestVendorCodesDoNotDecideForOtherProviders
#[test]
fn vendor_error_codes_do_not_decide_for_unrelated_providers() {
    for body in [
        r#"{"error":{"message":"Too many requests","code":"rate_limit_exceeded"}}"#,
        r#"{"error":{"message":"Out of credits","code":"creditlimitexceeded"}}"#,
        r#"{"error":{"message":"Plan restriction","code":"11158"}}"#,
    ] {
        for provider in ["kiro", "openai", "gemini", "claude", ""] {
            let got = classify_error_for_provider(429, body, 0, provider, None);
            assert_ne!(got.cooldown_ms, 5_000, "{provider} {body}");
            assert!(
                !(got.cooldown_ms == 120_000 && got.new_backoff_level == 0),
                "{provider} {body}"
            );
        }
    }
}

// go: internal/providers/errorclassify_scope_test.go::TestGeneric429KeepsUpstreamBackoff
#[test]
fn generic_429_keeps_exponential_backoff() {
    let got = classify_error_for_provider(
        429,
        "Too many requests, please wait before trying again.",
        0,
        "kiro",
        None,
    );
    assert!(got.should_fallback);
    assert_eq!(got.new_backoff_level, 1);
    assert_eq!(got.cooldown_ms, 2_000);
}

// go: internal/providers/errorclassify_quota_wording_test.go::TestGenericRulesCoverQuotaWording
#[test]
fn generic_quota_and_rate_wording_classifies() {
    for (status, body, fallback, backoff, cooldown) in [
        (
            413,
            r#"{"error":{"message":"Limit 30000, Used 30000, tokens per minute. Please try again later."}}"#,
            true,
            true,
            0,
        ),
        (
            413,
            r#"{"error":{"message":"Your account has reached the requests per minute limit."}}"#,
            true,
            true,
            0,
        ),
        (
            429,
            r#"{"error":{"message":"You exceeded your current quota, please check your plan and billing details."}}"#,
            true,
            false,
            QUOTA_EXHAUSTED_COOLDOWN_MS,
        ),
        (
            403,
            r#"{"error":{"message":"Insufficient points"}}"#,
            true,
            false,
            QUOTA_EXHAUSTED_COOLDOWN_MS,
        ),
        (
            402,
            r#"{"error":{"code":"insufficient_points","message":"Insufficient points"}}"#,
            true,
            false,
            QUOTA_EXHAUSTED_COOLDOWN_MS,
        ),
    ] {
        let got = classify_error(status, body, 0, None);
        assert_eq!(got.should_fallback, fallback, "{status} {body}");
        assert_eq!(got.new_backoff_level > 0, backoff, "{status} {body}");
        if cooldown != 0 {
            assert_eq!(got.cooldown_ms, cooldown, "{status} {body}");
        }
    }
}

// go: internal/providers/errorclassify_quota_wording_test.go::TestProviderScopedQuotaRulesStillWin
#[test]
fn provider_scoped_quota_rules_override_generic_wording() {
    let insufficient = classify_error_for_provider(
        429,
        r#"{"error":{"code":"insufficient_quota","message":"You exceeded your current quota."}}"#,
        0,
        "free-pi",
        None,
    );
    assert_eq!(insufficient.cooldown_ms, 120_000);
    let hourly = classify_error_for_provider(
        429,
        r#"{"code":"rate_limit_exceeded","message":"Hourly request limit reached."}"#,
        0,
        "free-pi",
        None,
    );
    assert_eq!(hourly.cooldown_ms, 5_000);
    assert_eq!(hourly.new_backoff_level, 0);
}

// go: internal/providers/freepi_errorclassify_test.go::TestClassifyError_FreePiQuotaTaxonomy
#[test]
fn freepi_quota_taxonomy_distinguishes_fixed_and_backoff_cooldowns() {
    for (body, cooldown, backoff) in [
        (
            r#"{"code":"rate_limit_exceeded","message":"Hourly request limit reached."}"#,
            5_000,
            false,
        ),
        (
            r#"{"code":"creditlimitexceeded","message":"Out of credits for today."}"#,
            120_000,
            false,
        ),
        (
            r#"{"error":{"code":"insufficient_quota","message":"You exceeded your current quota."}}"#,
            120_000,
            false,
        ),
        (r#"{"code":"billing_error"}"#, 120_000, false),
        (r#"{"code":"budgetlimiterror"}"#, 120_000, false),
        (r#"{"code":"gousagelimiterror"}"#, 120_000, false),
        (r#"{"message":"slow down"}"#, 2_000, true),
    ] {
        let got = classify_error_for_provider(429, body, 0, "free-pi", None);
        assert!(got.should_fallback);
        assert_eq!(got.cooldown_ms, cooldown, "{body}");
        assert_eq!(got.new_backoff_level > 0, backoff, "{body}");
    }
}

// go: internal/providers/freepi_errorclassify_test.go::TestClassifyError_FreePiCodesDoNotLeakIntoOtherProviders
#[test]
fn freepi_hourly_code_does_not_change_generic_429() {
    let generic = classify_error(
        429,
        r#"{"error":{"message":"Rate limit reached for requests"}}"#,
        0,
        None,
    );
    assert_ne!(generic.new_backoff_level, 0);
    assert_ne!(generic.cooldown_ms, 120_000);
}

// go: internal/providers/nvidia_errorclassify_test.go::TestClassifyErrorNVIDIADegradedIsModelScoped
#[test]
fn nvidia_degraded_error_is_model_scoped() {
    for text in [
        "DEGRADED function cannot be invoked",
        "the model cluster is degraded",
    ] {
        let got = classify_error_for_provider(400, text, 0, "nvidia", None);
        assert!(got.should_fallback);
        assert!(got.model_scoped);
        assert_eq!(got.cooldown_ms, 900_000);
        assert_eq!(got.new_backoff_level, 0);
    }
}

// go: internal/providers/nvidia_errorclassify_test.go::TestClassifyErrorNVIDIADegradedDoesNotLeakToOtherProviders
#[test]
fn nvidia_degraded_rule_stays_provider_scoped() {
    let got = classify_error_for_provider(
        400,
        "DEGRADED function cannot be invoked",
        0,
        "openrouter",
        None,
    );
    assert!(!got.model_scoped);
    assert_ne!(got.cooldown_ms, 900_000);
}

// go: internal/providers/nvidia_errorclassify_test.go::TestClassifyErrorAccountScopedRulesStayAccountScoped
#[test]
fn ordinary_error_rules_are_account_scoped() {
    for (status, text) in [
        (400, "insufficient balance"),
        (401, "invalid api key"),
        (429, "rate limit exceeded"),
    ] {
        assert!(!classify_error(status, text, 0, None).model_scoped);
    }
}

// go: internal/providers/credits_code_park_test.go::TestClassifyError_400CreditCodesParkOnAnyMessage
#[test]
fn structured_credit_codes_park_400s_even_with_localized_messages() {
    for (code, body) in [
        (
            "insufficient_quota",
            r#"{"error":{"code":"insufficient_quota","message":"リクエストの上限に達しました"}}"#,
        ),
        (
            "insufficient_user_quota",
            r#"{"error":{"code":"insufficient_user_quota","message":"ご利用いただけるクレジットがありません"}}"#,
        ),
        (
            "insufficient_balance",
            r#"{"error":{"code":"insufficient_balance","message":"saldo tidak mencukupi"}}"#,
        ),
        (
            "billing_hard_limit_reached",
            r#"{"error":{"code":"billing_hard_limit_reached","message":"La quota è terminata"}}"#,
        ),
        (
            "credit_balance_too_low",
            r#"{"error":{"code":"credit_balance_too_low","message":"Kein Guthaben mehr"}}"#,
        ),
        (
            "credit_balance_exhausted",
            r#"{"error":{"code":"credit_balance_exhausted","message":"credito esaurito"}}"#,
        ),
    ] {
        for (message, raw) in [(code, Some(body.as_bytes())), ("", Some(body.as_bytes()))] {
            let got = classify_error_for_provider(400, message, 0, "openai", raw);
            assert!(got.should_fallback, "{code}, {message}");
            assert_eq!(got.cooldown_ms, QUOTA_EXHAUSTED_COOLDOWN_MS);
            assert_eq!(got.new_backoff_level, 0);
        }
    }
}

// go: internal/providers/credits_code_park_test.go::TestClassifyError_400ProseAloneIsNotACreditVerdict
#[test]
fn echoed_credit_code_phrase_is_not_structured_verdict() {
    let got = classify_error_for_provider(400, "Unknown parameter: 'insufficient_quota'", 0, "openai", Some(br#"{"error":{"message":"Unknown parameter: 'insufficient_quota'","type":"invalid_request_error"}}"#));
    assert!(!got.should_fallback);
    assert_eq!(got.cooldown_ms, 0);
}

// go: internal/providers/credits_gate_test.go::TestClassifyError_400CreditsNeedStructuredCode
#[test]
fn credit_phrase_needs_structure_only_for_400() {
    let cases = [
        (
            400,
            "insufficient_quota: exceeded your current quota",
            r#"{"error":{"message":"insufficient_quota: exceeded your current quota"}}"#,
            "openai",
            false,
            0,
        ),
        (
            400,
            "Your credit balance is too low to access the API",
            r#"{"error":{"message":"Your credit balance is too low to access the API"}}"#,
            "openai",
            false,
            0,
        ),
        (
            400,
            "Insufficient credits to complete this request",
            r#"{"error":{"code":"insufficient_quota","message":"Insufficient credits to complete this request"}}"#,
            "openai",
            true,
            QUOTA_EXHAUSTED_COOLDOWN_MS,
        ),
        (
            400,
            "credit exhausted",
            r#"{"code":"credit_balance_too_low","message":"credit exhausted"}"#,
            "openai",
            true,
            QUOTA_EXHAUSTED_COOLDOWN_MS,
        ),
        (
            402,
            "payment required",
            "",
            "openai",
            true,
            QUOTA_EXHAUSTED_COOLDOWN_MS,
        ),
        (
            429,
            "insufficient balance",
            r#"{"error":{"message":"insufficient balance"}}"#,
            "openai",
            true,
            QUOTA_EXHAUSTED_COOLDOWN_MS,
        ),
        (
            400,
            "request illegal",
            r#"{"error":{"message":"request illegal"}}"#,
            "codebuddy-intl",
            true,
            0,
        ),
        (
            400,
            "You have no remaining credits",
            "",
            "commandcode",
            true,
            QUOTA_EXHAUSTED_COOLDOWN_MS,
        ),
        (
            400,
            "You have no remaining credits",
            "",
            "cmc",
            true,
            QUOTA_EXHAUSTED_COOLDOWN_MS,
        ),
        (
            400,
            "insufficient credit",
            "",
            "b-ai",
            true,
            QUOTA_EXHAUSTED_COOLDOWN_MS,
        ),
        (
            400,
            "insufficient balance",
            "",
            "openai-compatible-mygateway",
            true,
            QUOTA_EXHAUSTED_COOLDOWN_MS,
        ),
        (
            400,
            "insufficient balance",
            "",
            "not-openai-compatible-mygateway",
            false,
            0,
        ),
        (400, "quota exceeded", "", "deepseek", false, 0),
    ];
    for (status, message, body, provider, expected_fallback, cooldown) in cases {
        let got = classify_error_for_provider(status, message, 0, provider, Some(body.as_bytes()));
        assert_eq!(
            got.should_fallback, expected_fallback,
            "{provider}: {message}"
        );
        if cooldown != 0 {
            assert_eq!(got.cooldown_ms, cooldown, "{provider}: {message}");
        }
        if !expected_fallback {
            assert_eq!(got.cooldown_ms, 0, "{provider}: {message}");
        }
    }
}

// go: internal/providers/credits_gate_test.go::TestClassifyError_400CreditsNoBodyIsRequestScoped
#[test]
fn credit_prose_without_body_stays_scoped_but_bare_code_parks() {
    let prose = classify_error(400, "exceeded your current quota", 0, None);
    assert!(!prose.should_fallback);
    assert_eq!(prose.cooldown_ms, 0);
    let code = classify_error(400, "credit_balance_exhausted", 0, None);
    assert!(code.should_fallback);
    assert_eq!(code.cooldown_ms, QUOTA_EXHAUSTED_COOLDOWN_MS);
}

// go: internal/providers/credits_gate_test.go::TestLooksLikeCreditCode
#[test]
fn credit_code_parser_requires_structured_string_code() {
    for (body, expected) in [
        (r#"{"error":{"code":"insufficient_quota"}}"#, true),
        (r#"{"error":{"code":"insufficient_user_quota"}}"#, true),
        (r#"{"code":"billing_hard_limit_reached"}"#, true),
        (r#"{"error":{"code":429}}"#, false),
        (r#"{"error":{"code":"invalid_request_error"}}"#, false),
        (r#"{"error":{"message":"insufficient_quota"}}"#, false),
        ("insufficient_quota", false),
        ("", false),
    ] {
        assert_eq!(looks_like_credit_code(body.as_bytes()), expected, "{body}");
    }
}

// go: internal/providers/errorclassify_quota_wording_test.go::TestStatus413HasNoRuleOfItsOwn
#[test]
fn unmatched_413_has_no_implicit_fallback_verdict() {
    let result = classify_error(413, "something else entirely", 0, None);
    assert!(!result.should_fallback);
}

// go: internal/providers/credits_gate_test.go::TestCreditMessageOnlyProvider
#[test]
fn credit_message_only_providers_use_full_id_prefixes() {
    for (provider, expected) in [
        ("commandcode", true), ("cmc", true), ("bai", true), ("b-ai", true),
        ("openai-compatible-node", true), ("anthropic-compatible-node", true),
        ("custom-embedding-node", true), ("deepseek", false), ("codebuddy-intl", false),
        ("openai-compatible", false), ("myopenai-compatible-node", false), ("", false),
    ] {
        let result = classify_error_for_provider(400, "quota exceeded", 0, provider, None);
        assert_eq!(result.should_fallback, expected, "{provider}");
    }
}

// go: internal/providers/errorclassify_lockout_test.go::TestGetEscalatingLockoutCooldown
#[test]
fn escalating_lockout_cooldown_levels_match_policy() {
    for (streak, expected) in [
        (0, 0),
        (1, 86_400_000),
        (2, 172_800_000),
        (3, 345_600_000),
        (4, 604_800_000),
        (5, 1_209_600_000),
    ] {
        assert_eq!(escalating_lockout_cooldown_ms(streak), expected);
    }
}

// go: internal/providers/model_fit_error_test.go::TestIsModelFitError
#[test]
fn model_fit_errors_require_supported_status_and_message() {
    for (status, body, expected) in [
        (
            400,
            r#"{"error":{"type":"invalid_request_error","message":"This model's maximum context length is 8192 tokens.","code":"context_length_exceeded"}}"#,
            true,
        ),
        (
            400,
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 210000 tokens > 200000 maximum"}}"#,
            true,
        ),
        (
            400,
            r#"{"error":{"message":"The input token count (1050000) exceeds the maximum number of tokens allowed (1048576)."}}"#,
            true,
        ),
        (
            400,
            r#"{"error":{"message":"Please reduce the length of the messages."}}"#,
            true,
        ),
        (
            422,
            r#"{"error":{"message":"This model's maximum context length is 4096 tokens"}}"#,
            true,
        ),
        (
            403,
            r#"{"error":{"message":"Context window exceeded: 103326 tokens exceeds the limit of 100000 tokens"}}"#,
            true,
        ),
        (
            403,
            r#"{"error":{"message":"you do not have access to this model"}}"#,
            false,
        ),
        (
            400,
            r#"{"error":{"message":"invalid character 'x' looking for beginning of value"}}"#,
            false,
        ),
        (
            500,
            r#"{"error":{"message":"context window service unavailable"}}"#,
            false,
        ),
        (400, "", false),
        (401, r#"{"error":{"message":"invalid api key"}}"#, false),
    ] {
        assert_eq!(
            is_model_fit_error(status, body.as_bytes()),
            expected,
            "{status} {body}"
        );
    }
}

/// Busbar: an empty turn or a dropped stream parks nothing; Groq's TPM code backs off.
#[test]
fn transient_drops_and_busbar_quota_wording() {
    use busbar_providers::errors::is_transient_drop;
    assert!(is_transient_drop(502, b"upstream event stream carried no completion chunk"));
    assert!(is_transient_drop(504, b"fetch failed: other side closed"));
    assert!(is_transient_drop(499, b""));
    assert!(!is_transient_drop(502, b"bad gateway"));
    assert!(!is_transient_drop(429, b"socket hang up"));
    let groq = classify_error_for_provider(413, "Request too large rate_limit_exceeded", 0, "groq", None);
    assert!(groq.should_fallback && groq.new_backoff_level == 1);
}

#[test]
fn a_per_minute_quota_backs_off_instead_of_parking_for_an_hour() {
    for message in [
        "Quota exceeded for aiplatform.googleapis.com/generate_content_requests_per_minute_per_project_per_base_model with base model: gemini-4-pro.",
        "Quota exceeded for quota metric 'Generate Content API requests per minute'",
    ] {
        let got = classify_error(429, message, 0, None);
        assert!(got.should_fallback && got.new_backoff_level == 1, "{message}");
        assert!(got.cooldown_ms < 60_000, "{message}: {}", got.cooldown_ms);
    }
    let daily = classify_error(429, "Quota exceeded for quota metric 'requests per day'", 0, None);
    assert_eq!(daily.cooldown_ms, QUOTA_EXHAUSTED_COOLDOWN_MS);
}
