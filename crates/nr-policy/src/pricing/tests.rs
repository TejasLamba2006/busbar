use super::*;

fn p(i: f64, o: f64, c: f64, r: f64, cc: f64) -> ModelPricing {
    ModelPricing {
        input_per_1m: i,
        output_per_1m: o,
        cached_per_1m: c,
        reasoning_per_1m: r,
        cache_creation_per_1m: cc,
        long_context: None,
    }
}

fn lc(threshold: i64, i: f64, o: f64, c: f64, r: f64, cc: f64) -> Option<LongContextPricing> {
    Some(LongContextPricing {
        threshold,
        input_per_1m: i,
        output_per_1m: o,
        cached_per_1m: c,
        reasoning_per_1m: r,
        cache_creation_per_1m: cc,
    })
}

fn close(got: f64, want: f64) {
    assert!((got - want).abs() < 1e-9, "got {got}, want {want}");
}

fn exact(model: &str) -> ModelPricing {
    resolve_exact("openai", model)
        .map(|(price, _)| price)
        .unwrap_or_else(|| panic!("missing pricing for {model}"))
}

// go: internal/pricing/cost_test.go::TestGetPricingForModel_Parity
#[test]
fn pricing_parity() {
    let gemini4 = p(2.0, 10.0, 0.1, 10.0, 0.1875);
    let deepseek = p(0.14, 0.28, 0.0028, 0.28, 0.14);
    let cases: Vec<(&str, &str, Option<ModelPricing>)> = vec![
        (
            "anthropic",
            "claude-sonnet-4-5-20250929",
            Some(p(3.0, 15.0, 0.3, 15.0, 3.75)),
        ),
        ("openai", "gpt-4o", Some(p(2.5, 10.0, 1.25, 15.0, 2.5))),
        ("openai", "gpt-5.6-sol", Some(p(5.0, 30.0, 0.5, 30.0, 5.0))),
        (
            "mistral",
            "mistral-large-latest",
            Some(p(2.0, 6.0, 0.0, 0.0, 0.0)),
        ),
        (
            "mistral",
            "codestral-latest",
            Some(p(0.3, 0.9, 0.0, 0.0, 0.0)),
        ),
        (
            "mistral",
            "mistral-medium-latest",
            Some(p(2.7, 8.1, 0.0, 0.0, 0.0)),
        ),
        ("mistral", "mistral-embed", Some(p(0.1, 0.0, 0.0, 0.0, 0.0))),
        ("commandcode", "google/gemini-4-carbon", Some(gemini4)),
        ("antigravity", "gemini-4-carbon-medium", Some(gemini4)),
        ("vertex", "gemini-4-argon", Some(gemini4)),
        (
            "anthropic",
            "claude-fable-5-2",
            Some(p(8.0, 40.0, 0.2, 40.0, 10.0)),
        ),
        (
            "anthropic",
            "claude-fable-5-1",
            Some(p(10.0, 50.0, 0.25, 50.0, 12.5)),
        ),
        (
            "anthropic",
            "claude-haiku-5-5",
            Some(ModelPricing {
                long_context: lc(100_000, 0.5, 2.5, 0.05, 2.5, 0.625),
                ..p(0.1, 0.5, 0.01, 0.5, 0.125)
            }),
        ),
        (
            "openai",
            "gpt-6.1-terra",
            Some(ModelPricing {
                long_context: lc(272_000, 2.0, 7.5, 0.1, 7.5, 2.5),
                ..p(1.0, 5.0, 0.05, 5.0, 1.25)
            }),
        ),
        ("cline", "deepseek/deepseek-v4.1-flash", Some(deepseek)),
        (
            "cline",
            "cline-free/deepseek-v4.1-flash",
            Some(ModelPricing::ZERO),
        ),
        ("x", "totally-unknown-model", None),
        ("openai", "", None),
    ];
    for (provider, model, want) in cases {
        assert_eq!(
            get_pricing_for_model(provider, model),
            want,
            "{provider}/{model}"
        );
    }
}

// go: internal/pricing/cost_test.go::TestCalculateCost_Parity
#[test]
fn cost_parity_on_a_fixed_token_mix() {
    let tokens = TokenCounts {
        prompt_tokens: 1_000_000,
        completion_tokens: 1_000_000,
        cached_tokens: 250_000,
        cache_creation_tokens: 50_000,
        reasoning_tokens: 100_000,
        ..Default::default()
    };
    for (provider, model, want) in [
        ("anthropic", "claude-sonnet-4-5-20250929", 18.8625),
        ("openai", "gpt-4o", 13.6875),
        ("openai", "gpt-5.6-sol", 36.875),
        ("cline", "deepseek/deepseek-v4.1-flash", 0.4137),
        ("cline", "cline-free/deepseek-v4.1-flash", 0.0),
        ("x", "totally-unknown-model", 0.0),
    ] {
        close(estimate_cost(provider, model, &tokens), want);
    }
}

// go: internal/pricing/cost_test.go::TestEstimateCost_ZeroTokens
#[test]
fn estimate_zero_tokens_cost_zero() {
    assert_eq!(
        estimate_cost("openai", "gpt-4o", &TokenCounts::default()),
        0.0
    );
}

// go: internal/pricing/cost_test.go::TestCalculateCost_CacheIsASubsetOfPrompt
#[test]
fn cache_is_a_subset_of_prompt_and_zero_rates_fall_back() {
    // whole prompt was a cache read: $1, not $10
    let all_cached = TokenCounts {
        prompt_tokens: 1_000_000,
        cached_tokens: 1_000_000,
        ..Default::default()
    };
    assert_eq!(
        calculate_cost(&all_cached, &p(10.0, 0.0, 1.0, 0.0, 0.0)),
        1.0
    );
    // cached falls back to input
    let t = TokenCounts {
        cached_tokens: 1_000_000,
        ..Default::default()
    };
    assert_eq!(calculate_cost(&t, &p(2.0, 0.0, 0.0, 0.0, 0.0)), 2.0);
    // reasoning falls back to output
    let t = TokenCounts {
        reasoning_tokens: 500_000,
        ..Default::default()
    };
    assert_eq!(calculate_cost(&t, &p(0.0, 4.0, 0.0, 0.0, 0.0)), 2.0);
    // cache creation falls back to input
    let t = TokenCounts {
        cache_creation_tokens: 1_000_000,
        ..Default::default()
    };
    assert_eq!(calculate_cost(&t, &p(6.0, 0.0, 0.0, 0.0, 0.0)), 6.0);
    // negative remainder floors at zero; the cache read is still charged
    let t = TokenCounts {
        prompt_tokens: 10,
        cached_tokens: 40,
        ..Default::default()
    };
    assert!(
        (calculate_cost(&t, &p(3.0, 0.0, 0.0, 0.0, 0.0)) - 40.0 / 1_000_000.0 * 3.0).abs() < 1e-12
    );
    assert_eq!(
        estimate_cost("openai", "gpt-4o", &TokenCounts::default()),
        0.0
    );
}

// go: internal/pricing/cost_test.go::TestMatchPricingPattern
#[test]
fn pattern_matching() {
    for (pattern, model, want) in [
        ("*-codex-xhigh", "gpt-5.3-codex-xhigh", true),
        ("*-codex", "gpt-5.3-codex", true),
        ("*-codex", "gpt-5.3-codex-spark", false),
        ("codex-*", "codex-mini", true),
        ("gpt-4*", "gpt-4o", true),
        ("gpt-4o", "GPT-4O", true),
        ("*gpt-4", "vendor/scoped/gpt-4", true),
    ] {
        assert_eq!(
            match_pricing_pattern(pattern, model),
            want,
            "{pattern} | {model}"
        );
    }
}

/// The straightforward split-based matcher the in-place walk replaced.
fn match_split(pattern: &str, model: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return parts[0].eq_ignore_ascii_case(model);
    }
    let lower = |s: &str| s.to_ascii_lowercase();
    let mut rest = lower(model);
    if !rest.starts_with(&lower(parts[0])) {
        return false;
    }
    rest = rest[parts[0].len()..].to_string();
    for part in &parts[1..parts.len() - 1] {
        let Some(idx) = rest.find(&lower(part)) else {
            return false;
        };
        rest = rest[idx + part.len()..].to_string();
    }
    rest.ends_with(&lower(parts[parts.len() - 1]))
}

// go: internal/pricing/cost_test.go::TestMatchPricingPatternAgreesWithTheSplitVersion
#[test]
fn pattern_matcher_agrees_with_split_version() {
    let patterns = [
        "*",
        "**",
        "***",
        "",
        "a*",
        "*b",
        "a*b",
        "a**b",
        "*a*",
        "a*b*c",
        "a*b*",
        "*-codex",
        "*-codex-xhigh",
        "gpt-4*",
        "GPT-4*",
        "*gpt-4",
        "gpt-4o",
        "vendor/*/x*",
        "claude-*-sonnet-*",
        "*-*-*-*-*",
        "a*b*c*d",
    ];
    let models = [
        "",
        "a",
        "b",
        "ab",
        "ba",
        "aabbcc",
        "gpt-4o",
        "GPT-4O",
        "gpt-5.3-codex",
        "gpt-5.3-codex-spark",
        "GPT-5.3-Codex",
        "vendor/scoped/gpt-4",
        "claude-3-5-sonnet-20241022",
        "a1b2c3",
        "xbx",
        "codex-mini",
        "CODE-X",
    ];
    for pattern in patterns {
        for model in models {
            assert_eq!(
                match_pricing_pattern(pattern, model),
                match_split(pattern, model),
                "{pattern:?} vs {model:?}"
            );
        }
    }
}

// go: internal/pricing/cost_test.go::TestPricingTablesPopulated
#[test]
fn tables_are_populated() {
    assert!(MODEL_PRICING.len() >= 100);
    assert!(tables::PATTERN_PRICING.len() >= 40);
    assert!(PROVIDER_PRICING.values().map(HashMap::len).sum::<usize>() >= 100);
    assert!(!PROVIDER_PRICING.contains_key("fakeprovider"));
}

// go: internal/pricing/cost_test.go::TestCommandCodePricing_OMPParity
#[test]
fn commandcode_tariff() {
    for (model, i, o, c) in [
        ("claude-sonnet-5", 2.0, 10.0, 0.2),
        ("deepseek/deepseek-v4-pro", 0.66, 1.98, 0.022),
        ("Qwen/Qwen3.8-Flash", 0.16, 0.47, 0.016),
        ("typesafe/jev", 0.042, 0.0, 0.0),
    ] {
        let got = get_pricing_for_model("commandcode", model).expect(model);
        assert_eq!(
            (got.input_per_1m, got.output_per_1m, got.cached_per_1m),
            (i, o, c),
            "{model}"
        );
    }
    assert_eq!(
        get_pricing_for_model("cmc", "claude-sonnet-5").map(|p| p.input_per_1m),
        Some(2.0)
    );
}

// go: internal/pricing/cost_test.go::TestCalculateCost_OneHourCacheWritePricesHigher
#[test]
fn one_hour_cache_write_prices_higher() {
    let rates = get_pricing_for_model("anthropic", "claude-opus-5-5").expect("opus");
    let write = 1_000_000;
    let all_five = calculate_cost(
        &TokenCounts {
            cache_creation_tokens: write,
            ..Default::default()
        },
        &rates,
    );
    let all_hour = calculate_cost(
        &TokenCounts {
            cache_creation_tokens: write,
            cache_creation_1h_tokens: write,
            ..Default::default()
        },
        &rates,
    );
    close(all_hour, all_five * 8.0 / 5.0);
    let over = calculate_cost(
        &TokenCounts {
            cache_creation_tokens: write,
            cache_creation_1h_tokens: write * 3,
            ..Default::default()
        },
        &rates,
    );
    close(over, all_hour);
}

// go: internal/pricing/cost_test.go::TestGetPricingForModel_SuffixFallback
#[test]
fn suffix_fallback() {
    assert_eq!(
        get_pricing_for_model("codex", "gpt-6.2-sol[1m]"),
        Some(exact("gpt-6.2-sol"))
    );
    assert_eq!(
        get_pricing_for_model("cx", "gpt-6.2-astra[1m]"),
        Some(exact("gpt-6.2-astra"))
    );
    assert_eq!(
        get_pricing_for_model("CODEX", "gpt-6.3-astra[1M]"),
        Some(exact("gpt-6.3-astra"))
    );
    assert_eq!(
        get_pricing_for_model("codex", "gpt-6-luna[1m]"),
        Some(exact("gpt-6-luna"))
    );
    assert_eq!(
        get_pricing_for_model("codex", "gpt-6.2-sol-review"),
        Some(exact("gpt-6.2-sol"))
    );
    // virtual model: keeps its suffix and prices through the codex-* pattern
    assert_eq!(
        get_pricing_for_model("codex", "codex-auto-review"),
        Some(p(1.75, 14.0, 0.175, 14.0, 1.75))
    );
    assert_eq!(
        get_pricing_for_model("codex", "vendor/gpt-6.2-sol-review"),
        None
    );
    assert_eq!(
        get_pricing_for_model("cline", "cline-free/gpt-6.2-sol-review"),
        Some(ModelPricing::ZERO)
    );
    assert_eq!(
        get_pricing_for_model("codex", "gpt-6.2-sol-review-unknown"),
        None
    );
}

// go: internal/pricing/cost_test.go::TestStripPricingSuffix
#[test]
fn strip_suffix_cases() {
    for (provider, model, want) in [
        ("codex", "gpt-6-sol[1m]", "gpt-6-sol"),
        ("cx", "gpt-6-sol[1m]", "gpt-6-sol"),
        ("codex", "gpt-6-sol-review", "gpt-6-sol"),
        ("codex", "gpt-6-sol[1m]-review", "gpt-6-sol"),
        ("codex", "codex-auto-review", "codex-auto-review"),
        (
            "codex",
            "vendor/gpt-6-sol-review",
            "vendor/gpt-6-sol-review",
        ),
        ("openai", "gpt-6-sol-review", "gpt-6-sol-review"),
        (
            "cline",
            "cline-free/gpt-6-sol-review",
            "cline-free/gpt-6-sol-review",
        ),
        ("codex", "gpt-6-sol", "gpt-6-sol"),
    ] {
        assert_eq!(
            strip_pricing_suffix(provider, model),
            want,
            "{provider}/{model}"
        );
    }
}

// go: internal/pricing/cost_test.go::TestGetPricingForModel_NewModelsStaticAndCatalog
#[test]
fn new_models_static_rates() {
    for (model, base, tier) in [
        (
            "gpt-6.2-sol",
            p(2.0, 10.0, 0.1, 10.0, 2.5),
            lc(272_000, 4.0, 15.0, 0.2, 15.0, 5.0),
        ),
        (
            "gpt-6.2-astra",
            p(8.0, 40.0, 0.4, 40.0, 10.0),
            lc(272_000, 16.0, 60.0, 0.8, 60.0, 20.0),
        ),
        (
            "gpt-6.3-astra",
            p(8.0, 40.0, 0.4, 40.0, 10.0),
            lc(272_000, 16.0, 60.0, 0.8, 60.0, 20.0),
        ),
    ] {
        let want = ModelPricing {
            long_context: tier,
            ..base
        };
        assert_eq!(
            get_pricing_for_model("openai", model),
            Some(want),
            "{model}"
        );
    }
}

// go: internal/pricing/cost_test.go::TestCalculateCost_LongContextTier
#[test]
fn long_context_tier_threshold_is_exclusive() {
    for (model, threshold, above_rate, at_rate) in [
        ("claude-haiku-5-5", 100_000, 0.5, 0.1),
        ("gpt-6.2-sol", 272_000, 4.0, 2.0),
        ("gpt-6-luna", 272_000, 0.2, 0.1),
    ] {
        let rates = get_pricing_for_model("openai", model).expect(model);
        let above = calculate_cost(
            &TokenCounts {
                prompt_tokens: threshold + 1,
                ..Default::default()
            },
            &rates,
        );
        close(above, (threshold + 1) as f64 / 1e6 * above_rate);
        let at = calculate_cost(
            &TokenCounts {
                prompt_tokens: threshold,
                ..Default::default()
            },
            &rates,
        );
        close(at, threshold as f64 / 1e6 * at_rate);
    }
}

// go: internal/pricing/cost_test.go::TestEstimateCost_CodexExtendedContextUsesLongContextTier
#[test]
fn codex_extended_context_uses_long_context_tier() {
    let (prompt, completion) = (280_000_i64, 1_000_i64);
    let want = prompt as f64 / 1e6 * 4.0 + completion as f64 / 1e6 * 15.0;
    let got = estimate_cost(
        "codex",
        "gpt-6.2-sol[1m]",
        &TokenCounts {
            prompt_tokens: prompt,
            completion_tokens: completion,
            ..Default::default()
        },
    );
    close(got, want);
}

// go: internal/pricing/cost_test.go::TestCalculateCost_LongContextCacheInclusive
#[test]
fn long_context_cache_inclusive() {
    let rates = get_pricing_for_model("anthropic", "claude-haiku-5-5").expect("haiku");
    let got = calculate_cost(
        &TokenCounts {
            prompt_tokens: 110_000,
            cached_tokens: 90_000,
            ..Default::default()
        },
        &rates,
    );
    close(got, 20_000.0 / 1e6 * 0.5 + 90_000.0 / 1e6 * 0.05);
    let standard = calculate_cost(
        &TokenCounts {
            prompt_tokens: 100_000,
            cached_tokens: 90_000,
            ..Default::default()
        },
        &rates,
    );
    close(standard, 10_000.0 / 1e6 * 0.1 + 90_000.0 / 1e6 * 0.01);
}

// go: internal/pricing/cost_test.go::TestCalculateCost_LongContextFallsBackToBaseRates
#[test]
fn long_context_partial_tier_inherits_base_rates() {
    let rates = ModelPricing {
        long_context: lc(1000, 9.0, 20.0, 0.0, 0.0, 0.0),
        ..p(5.0, 10.0, 0.5, 10.0, 1.25)
    };
    let got = calculate_cost(
        &TokenCounts {
            prompt_tokens: 2000,
            completion_tokens: 1000,
            cached_tokens: 1000,
            cache_creation_tokens: 500,
            reasoning_tokens: 500,
            ..Default::default()
        },
        &rates,
    );
    let want = 500.0 / 1e6 * 9.0
        + 1000.0 / 1e6 * 0.5
        + 1000.0 / 1e6 * 20.0
        + 500.0 / 1e6 * 1.25
        + 500.0 / 1e6 * 10.0;
    close(got, want);
}

// go: internal/pricing/cost_test.go::TestCalculateCost_WithoutLongContext
#[test]
fn model_without_tier_bills_as_before() {
    let tokens = TokenCounts {
        prompt_tokens: 1_000_000,
        completion_tokens: 1_000_000,
        cached_tokens: 250_000,
        cache_creation_tokens: 50_000,
        reasoning_tokens: 100_000,
        ..Default::default()
    };
    close(
        calculate_cost(&tokens, &p(3.0, 15.0, 0.3, 15.0, 3.75)),
        18.8625,
    );
}

// go: internal/pricing/claude_pricing_residuals_test.go::TestClaudeHaikuLongContextTierFiveX
#[test]
fn haiku_long_context_tier_is_five_x() {
    let rates = get_pricing_for_model("anthropic", "claude-haiku-5-5").expect("haiku");
    let base = TokenCounts {
        completion_tokens: 1_000,
        cached_tokens: 10_000,
        cache_creation_tokens: 5_000,
        ..Default::default()
    };
    let above = calculate_cost(
        &TokenCounts {
            prompt_tokens: 100_001,
            ..base
        },
        &rates,
    );
    close(
        above,
        85_001.0 / 1e6 * 0.5 + 10_000.0 / 1e6 * 0.05 + 5_000.0 / 1e6 * 0.625 + 1_000.0 / 1e6 * 2.5,
    );
    let standard = calculate_cost(
        &TokenCounts {
            prompt_tokens: 100_000,
            ..base
        },
        &rates,
    );
    close(
        standard,
        85_000.0 / 1e6 * 0.1 + 10_000.0 / 1e6 * 0.01 + 5_000.0 / 1e6 * 0.125 + 1_000.0 / 1e6 * 0.5,
    );
}

// go: internal/pricing/claude_pricing_residuals_test.go::TestClaudeMythosRowsPriceThemselves
#[test]
fn claude_family_rows() {
    for (model, want) in [
        ("claude-mythos-5-2", p(8.0, 40.0, 0.2, 40.0, 10.0)),
        ("claude-mythos-5-1", p(10.0, 50.0, 0.25, 50.0, 12.5)),
        ("claude-mythos-5", p(10.0, 50.0, 1.0, 50.0, 12.5)),
    ] {
        assert_eq!(
            get_pricing_for_model("anthropic", model),
            Some(want),
            "{model}"
        );
    }
}

// go: internal/pricing/claude_pricing_residuals_test.go::TestClaudeCachedReadRatesMatchUpstream
#[test]
fn claude_cached_read_rates_match_upstream() {
    for (model, cached) in [
        ("claude-fable-5-1", 0.25),
        ("claude-sonnet-5-5", 0.1),
        ("claude-sonnet-5-5-thinking", 0.1),
        ("claude-sonnet-5-5-high", 0.1),
        ("claude-sonnet-5-5-medium", 0.1),
        ("claude-sonnet-5-5-low", 0.1),
        ("claude-sonnet-5-5-max", 0.1),
        ("claude-sonnet-5", 0.2),
    ] {
        assert_eq!(
            get_pricing_for_model("anthropic", model).map(|p| p.cached_per_1m),
            Some(cached),
            "{model}"
        );
    }
}

// go: internal/pricing/agnes_pricing_test.go::TestGetPricingForModel_Agnes30
#[test]
fn agnes_pricing() {
    let got = get_pricing_for_model("agnes", "agnes-3.0-pro").expect("priced");
    assert_eq!(got, p(0.45, 0.9, 0.045, 0.0, 0.0));
    assert!((got.cached_per_1m - got.input_per_1m * 0.1).abs() < 1e-9);
    assert_eq!(get_pricing_for_model("agnes", "agnes-3.0-flash"), None);
}

// go: internal/pricing/free_models_test.go::TestIsFreeModel
#[test]
fn free_models() {
    for (model, free) in [
        ("cline-free/deepseek-v4.1-flash", true),
        ("CLINE-FREE/DeepSeek-V4.1-Flash", true),
        ("big-pickle", true),
        ("BIG-PICKLE", true),
        ("cline-free/unknown-model", true),
        ("deepseek/deepseek-v4.1-flash", false),
        ("gpt-4o", false),
        ("", false),
    ] {
        assert_eq!(is_free_model(model), free, "{model}");
    }
}

// go: internal/pricing/free_models_test.go::TestGetPricingForModel_FreeNamespaceOrder
#[test]
fn free_namespace_preserves_provider_pricing_order() {
    assert!(!PROVIDER_PRICING.contains_key("fakeprovider"));
    let free =
        get_pricing_for_model("cline", "cline-free/deepseek-v4.1-flash").expect("free namespace");
    assert_eq!(free, ModelPricing::ZERO);
    let paid = get_pricing_for_model("cline", "deepseek/deepseek-v4.1-flash").expect("paid model");
    assert!(paid.input_per_1m > 0.0);
}

// go: internal/pricing/free_models_test.go::TestNousFreePricing
#[test]
fn nous_free_models() {
    for model in [
        "meituan/longcat-2.0:free",
        "meituan/longcat-2.5-preview:free",
        "stepfun/step-5-preview:free",
        "upstage/solar-mini4:free",
        "stepfun/step-3.7-flash:free",
        "poolside/laguna-s-2.1:free",
        "poolside/laguna-xs-2.1:free",
        "stealth/missingno",
    ] {
        assert_eq!(
            get_pricing_for_model("nous", model),
            Some(ModelPricing::ZERO),
            "{model}"
        );
    }
}

// go: internal/pricing/cost_breakdown_test.go::TestCalculateCostBreakdownSidesAndTotal
#[test]
fn breakdown_sides_and_total() {
    let rates = p(2.5, 10.0, 1.25, 15.0, 2.5);
    let t = |prompt, completion, cached, creation, hour, reasoning| TokenCounts {
        prompt_tokens: prompt,
        completion_tokens: completion,
        cached_tokens: cached,
        cache_creation_tokens: creation,
        cache_creation_1h_tokens: hour,
        reasoning_tokens: reasoning,
    };
    let cases = [
        t(1000, 2000, 0, 0, 0, 0),
        t(1000, 2000, 400, 0, 0, 0),
        t(1000, 2000, 400, 100, 0, 0),
        t(1000, 2000, 0, 100, 50, 0),
        t(1000, 2000, 0, 0, 0, 300),
        TokenCounts::default(),
    ];
    for tc in &cases {
        let (bd, total) = calculate_cost_breakdown(tc, &rates);
        assert_eq!(calculate_cost(tc, &rates), total);
        assert!(bd.prompt_cost >= 0.0 && bd.completion_cost >= 0.0);
    }
    let (bd, _) = calculate_cost_breakdown(&cases[2], &rates);
    assert!(bd.prompt_cost > 0.0 && bd.completion_cost > 0.0);
    let (bd, _) = calculate_cost_breakdown(&cases[4], &rates);
    assert!(
        bd.completion_cost > bd.prompt_cost,
        "reasoning belongs on the output side"
    );
}

// go: internal/pricing/cost_breakdown_test.go::TestEstimateCostBreakdownUnpricedModel
#[test]
fn estimate_breakdown_reports_unpriced() {
    let t = TokenCounts {
        prompt_tokens: 100,
        ..Default::default()
    };
    assert!(estimate_cost_breakdown("openai", "no-such-priced-model", &t).is_none());
    let t = TokenCounts {
        prompt_tokens: 1000,
        completion_tokens: 2000,
        ..Default::default()
    };
    let (bd, total) = estimate_cost_breakdown("openai", "gpt-4o", &t).expect("priced");
    assert!(total > 0.0 && bd.prompt_cost > 0.0 && bd.completion_cost > 0.0);
}

// go: internal/pricing/format_test.go::TestFormatPerTokenPrice
#[test]
fn per_token_price_format() {
    assert_eq!(format_per_token_price(2.0), "0.000002");
    assert_eq!(format_per_token_price(0.0), "0");
}

// go: internal/pricing/format_test.go::TestBuildOpenRouterPricingFreeModel
#[test]
fn openrouter_pricing_free_model() {
    for model in ["big-pickle", "some-model-free"] {
        let got = build_openrouter_pricing("openrouter", model).expect(model);
        assert_eq!((got.prompt.as_str(), got.input), ("0", 0.0), "{model}");
    }
}

// go: internal/pricing/format_test.go::TestBuildOpenRouterPricingPaidModel
#[test]
fn openrouter_pricing_paid_model() {
    let got = build_openrouter_pricing("anthropic", "claude-3-7-sonnet").expect("priced");
    assert_eq!(
        (
            got.prompt.as_str(),
            got.completion.as_str(),
            got.input,
            got.output
        ),
        ("0.000003", "0.000015", 3.0, 15.0)
    );
}

// go: internal/pricing/format_test.go::TestBuildOpenRouterPricingUnknownModel
#[test]
fn openrouter_pricing_unknown_model() {
    assert!(build_openrouter_pricing("unknown", "unknown-model").is_none());
}
