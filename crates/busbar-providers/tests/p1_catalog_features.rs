use busbar_providers::models::{self, FreeModelCandidate};


// go: internal/providers/freemodels_test.go::TestProviderHasFreeModels
#[test]
fn provider_free_catalog_status_matches_aliases() {
    for (provider, expected) in [
        ("opencode", true),
        ("oc", true),
        ("glm", true),
        ("gemini", true),
        ("cloudflare-ai", true),
        ("qoder", true),
        ("openai", false),
        ("anthropic", false),
        ("", false),
    ] {
        assert_eq!(
            models::provider_has_free_models(provider),
            expected,
            "{provider}"
        );
    }
}

// go: internal/providers/freemodels_test.go::TestIsFreeModel
#[test]
fn free_model_requires_catalog_or_documented_payload_signal() {
    for (provider, candidate, expected) in [
        (
            "opencode",
            FreeModelCandidate {
                id: "big-pickle",
                ..Default::default()
            },
            true,
        ),
        (
            "oc",
            FreeModelCandidate {
                id: "big-pickle",
                ..Default::default()
            },
            true,
        ),
        (
            "glm",
            FreeModelCandidate {
                id: "glm-4.7-flash",
                ..Default::default()
            },
            true,
        ),
        (
            "opencode",
            FreeModelCandidate {
                id: "gpt-5.5",
                ..Default::default()
            },
            false,
        ),
        (
            "gemini",
            FreeModelCandidate {
                id: "gemini-9-ultra",
                is_free: true,
                ..Default::default()
            },
            true,
        ),
        (
            "openai",
            FreeModelCandidate {
                id: "gpt-5.5",
                is_free: true,
                ..Default::default()
            },
            false,
        ),
        (
            "openrouter",
            FreeModelCandidate {
                id: "some/model:free",
                ..Default::default()
            },
            true,
        ),
        (
            "openai",
            FreeModelCandidate {
                id: "some/model:free",
                ..Default::default()
            },
            false,
        ),
        (
            "gemini",
            FreeModelCandidate {
                id: "gemini-9-ultra",
                prompt_price: "0",
                completion_price: "0.000000",
                ..Default::default()
            },
            true,
        ),
        (
            "gemini",
            FreeModelCandidate {
                id: "gemini-9-ultra",
                prompt_price: "0",
                completion_price: "0.000001",
                ..Default::default()
            },
            false,
        ),
        (
            "opencode",
            FreeModelCandidate {
                id: "brand-new-free",
                ..Default::default()
            },
            false,
        ),
    ] {
        assert_eq!(
            models::is_free_model(provider, &candidate),
            expected,
            "{provider}/{}",
            candidate.id
        );
    }
}

// go: internal/providers/freemodels_test.go::TestIsModelFreeBadge
#[test]
fn free_badge_signals_are_broader_than_free_access() {
    for (provider, candidate, expected) in [
        (
            "openai",
            FreeModelCandidate {
                id: "gpt-5.5",
                free: Some(&serde_json::json!("free")),
                ..Default::default()
            },
            true,
        ),
        (
            "openai",
            FreeModelCandidate {
                id: "gpt-5.5",
                free: Some(&serde_json::json!("false")),
                ..Default::default()
            },
            false,
        ),
        (
            "openai",
            FreeModelCandidate {
                id: "gpt-5.5",
                display_name: "GPT 5.5 (Free)",
                ..Default::default()
            },
            true,
        ),
        (
            "openai",
            FreeModelCandidate {
                id: "gpt-5.5",
                display_name: "Freedom Model",
                ..Default::default()
            },
            false,
        ),
        (
            "glm",
            FreeModelCandidate {
                id: "glm-4.7-flash",
                ..Default::default()
            },
            true,
        ),
        (
            "openai",
            FreeModelCandidate {
                id: "gpt-5.5",
                display_name: "GPT 5.5",
                ..Default::default()
            },
            false,
        ),
    ] {
        assert_eq!(
            models::is_model_free_badge(provider, &candidate),
            expected,
            "{provider}/{}",
            candidate.id
        );
    }
}

// go: internal/providers/freemodels_test.go::TestTruthy
#[test]
fn free_payload_field_truthiness_is_explicit() {
    for (value, expected) in [
        (serde_json::json!(true), true),
        (serde_json::json!(false), false),
        (serde_json::json!("true"), true),
        (serde_json::json!("free"), true),
        (serde_json::json!("FREE"), true),
        (serde_json::json!("false"), false),
        (serde_json::json!(""), false),
        (serde_json::json!(1), false),
        (serde_json::Value::Null, false),
    ] {
        assert_eq!(models::is_truthy_free_field(&value), expected, "{value}");
    }
}

// go: internal/providers/freemodels_test.go::TestZeroPrice
#[test]
fn zero_prices_only_accept_decimal_zero_values() {
    for (price, expected) in [
        ("0", true),
        ("0.0", true),
        ("0.000000", true),
        ("", false),
        ("0.000001", false),
        ("1", false),
        ("-1", false),
        ("abc", false),
    ] {
        assert_eq!(models::zero_price(price), expected, "{price}");
    }
}

// go: internal/providers/freemodels_test.go::TestContainsFreeWord
#[test]
fn free_word_badges_require_word_boundaries() {
    for (name, expected) in [
        ("Free", true),
        ("GPT 5.5 (Free)", true),
        ("free tier", true),
        ("Modelo Grátis", true),
        ("Freedom", false),
        ("freely", false),
        ("GPT 5.5", false),
        ("", false),
    ] {
        assert_eq!(
            models::is_model_free_badge(
                "openai",
                &FreeModelCandidate {
                    display_name: name,
                    ..Default::default()
                }
            ),
            expected,
            "{name}"
        );
    }
}

// go: internal/providers/freemodels_test.go::TestFreeBudgetGrantsAccess
#[test]
fn free_regime_matches_known_access_types_and_fails_closed() {
    for regime in [
        "regimeRecurringDaily",
        "regimeRecurringMonthly",
        "regimeRecurringCredit",
        "regimeRecurringUncapped",
        "regimeOneTimeInitial",
        "regimeKeyless",
    ] {
        assert!(models::free_budget_grants_access(regime), "{regime}");
    }
    assert!(!models::free_budget_grants_access("regimeDiscontinued"));
    assert!(!models::free_budget_grants_access("something-new"));
}
