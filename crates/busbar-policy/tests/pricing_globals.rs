//! Tests that install process-wide pricing hooks; kept in their own binary so they cannot
//! race the unit tests, and serialized against each other.

use std::sync::Mutex;

use busbar_policy::pricing::*;

static SERIAL: Mutex<()> = Mutex::new(());

fn rates(input: f64, output: f64) -> ModelPricing {
    ModelPricing {
        input_per_1m: input,
        output_per_1m: output,
        ..ModelPricing::ZERO
    }
}

fn overrides(rows: &[(&str, &[(&str, ModelPricing)])]) -> UserPricingOverrides {
    rows.iter()
        .map(|(provider, models)| {
            (
                provider.to_string(),
                models.iter().map(|(m, p)| (m.to_string(), *p)).collect(),
            )
        })
        .collect()
}

// go: internal/pricing/user_pricing_test.go::TestUserPricingOverlayBeatsCatalog
#[test]
fn user_overlay_beats_catalog() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let base = get_pricing_for_model("openai", "gpt-4o").expect("baseline");
    assert_eq!((base.input_per_1m, base.output_per_1m), (2.5, 10.0));

    set_user_pricing_overrides(overrides(&[(
        "openai",
        &[(
            "gpt-4o",
            ModelPricing {
                cached_per_1m: 1.5,
                cache_creation_per_1m: 2.0,
                ..rates(9.99, 0.01)
            },
        )],
    )]));
    let p = get_pricing_for_model("openai", "gpt-4o").expect("overlay");
    assert_eq!(
        (
            p.input_per_1m,
            p.output_per_1m,
            p.cached_per_1m,
            p.cache_creation_per_1m
        ),
        (9.99, 0.01, 1.5, 2.0)
    );
    // overlay is per row: an unlisted model keeps its table price
    assert_eq!(
        get_pricing_for_model("openai", "gpt-4o-mini").map(|p| p.input_per_1m),
        Some(0.15)
    );
    set_user_pricing_overrides(UserPricingOverrides::new());
}

// go: internal/pricing/user_pricing_test.go::TestLookupUserPricingFallbacks
#[test]
fn user_pricing_lookup_fallbacks() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    set_user_pricing_overrides(overrides(&[
        ("glm-cn", &[("GLM-4.6", rates(0.5, 0.0))]),
        ("mixed", &[("model-x", rates(3.0, 0.0))]),
    ]));
    for (provider, model, want) in [
        ("glm-cn", "glm-4.6", Some(0.5)),
        ("glm-cn", "GLM-4.6", Some(0.5)),
        ("glm-cn", "glm-46", None),
        ("mixed", "vendor/model-x", Some(3.0)),
        ("mixed", "Vendor/Model-X", Some(3.0)),
        ("mixed", "model-x", Some(3.0)),
        ("mixed", "other", None),
        ("absent", "glm-4.6", None),
    ] {
        assert_eq!(
            lookup_user_pricing(provider, model).map(|p| p.input_per_1m),
            want,
            "{provider}/{model}"
        );
    }
    set_user_pricing_overrides(UserPricingOverrides::new());
}

// go: internal/pricing/user_pricing_test.go::TestSetUserPricingOverridesDropsZeroRows
#[test]
fn zero_rows_are_not_overrides() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    set_user_pricing_overrides(overrides(&[(
        "openai",
        &[
            ("gpt-4o", ModelPricing::ZERO),
            ("gpt-4o-mini", rates(1.0, 0.0)),
        ],
    )]));
    assert!(lookup_user_pricing("openai", "gpt-4o").is_none());
    assert!(lookup_user_pricing("openai", "gpt-4o-mini").is_some());
    set_user_pricing_overrides(UserPricingOverrides::new());
}

/// Runs `f` with the catalog lookup installed and clears it afterwards, under the
/// serial lock (the hook is process-wide).
fn with_catalog(lookup: CatalogPricingLookup, f: impl FnOnce()) {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    set_catalog_pricing_lookup(Some(lookup));
    f();
    set_catalog_pricing_lookup(None);
}

// go: internal/pricing/pricing_sync_test.go::TestGetPricingForModel_SyncedBeatsStatic
#[test]
fn synced_beats_static() {
    with_catalog(
        Box::new(|provider, model| (provider == "p" && model == "m").then(|| rates(9.0, 9.0))),
        || {
            let p = get_pricing_for_model("p", "m").expect("synced not used");
            assert_eq!(p.input_per_1m, 9.0);
        },
    );
}

// go: internal/pricing/pricing_sync_test.go::TestGetPricingForModel_ProviderOverrideBeatsSynced
#[test]
fn provider_override_beats_synced() {
    with_catalog(Box::new(|_, _| Some(rates(1.0, 1.0))), || {
        let p = get_pricing_for_model("gh", "gpt-5.3-codex").expect("provider override not used");
        assert_eq!(p.input_per_1m, 1.75);
    });
}

// go: internal/pricing/pricing_sync_test.go::TestGetPricingForModel_SyncedExplicitZero
#[test]
fn synced_explicit_zero_is_preserved() {
    with_catalog(Box::new(|_, _| Some(ModelPricing::ZERO)), || {
        assert_eq!(
            get_pricing_for_model("p", "freemodel"),
            Some(ModelPricing::ZERO)
        );
    });
}

// go: internal/pricing/pricing_sync_test.go::TestGetPricingForModel_SyncedMissingFallsBackStatic
#[test]
fn synced_missing_falls_back_to_static() {
    with_catalog(Box::new(|_, _| None), || {
        let p = get_pricing_for_model("openai", "gpt-4o").expect("static fallback failed");
        assert_eq!(p.input_per_1m, 2.5);
    });
}

#[test]
fn catalog_suffix_fallback_reaches_a_catalog_only_base() {
    with_catalog(
        Box::new(|provider, model| {
            (provider == "codex" && model == "gpt-6.2-sol").then(|| rates(7.0, 8.0))
        }),
        || {
            let p = get_pricing_for_model("codex", "gpt-6.2-sol[1m]").expect("[1m] fallback");
            assert_eq!((p.input_per_1m, p.output_per_1m), (7.0, 8.0));
            assert_eq!(
                get_pricing_for_model("codex", "gpt-6.2-sol-review").map(|p| p.input_per_1m),
                Some(7.0)
            );
            // codex-auto-review must not strip to the catalog base
            assert_ne!(
                get_pricing_for_model("codex", "codex-auto-review").map(|p| p.input_per_1m),
                Some(7.0)
            );
        },
    );
}
