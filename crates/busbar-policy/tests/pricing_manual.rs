//! Busbar's manual prices over the other sources, from its `pricing-resolution-precedence` test.
//! Process-wide state, so its own binary and serialized.

use std::{collections::HashMap, sync::Mutex};

use busbar_policy::pricing::*;

static SERIAL: Mutex<()> = Mutex::new(());

fn rates(input: f64, output: f64) -> ModelPricing {
    ModelPricing {
        input_per_1m: input,
        output_per_1m: output,
        ..ModelPricing::ZERO
    }
}

fn manual(rows: &[(&str, &str, ManualRates)]) {
    let mut all: ManualPricing = HashMap::new();
    for (provider, model, rates) in rows {
        all.entry((*provider).to_owned())
            .or_default()
            .insert((*model).to_owned(), *rates);
    }
    set_manual_pricing(all);
}

fn row(input: Option<f64>, output: Option<f64>) -> ManualRates {
    ManualRates {
        input,
        output,
        ..ManualRates::default()
    }
}

/// Runs `f` with the synced catalog pricing `codex/gpt-x` at 1/4 and the manual layer empty.
fn with_state(f: impl FnOnce()) {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    set_catalog_pricing_lookup(Some(Box::new(|provider, model| {
        (provider == "codex" && model == "gpt-x").then(|| rates(1.0, 4.0))
    })));
    manual(&[]);
    set_provider_node_prefixes(HashMap::new());
    f();
    manual(&[]);
    set_provider_node_prefixes(HashMap::new());
    set_catalog_pricing_lookup(None);
}

fn price(provider: &str, model: &str) -> Option<(f64, f64, PriceSource)> {
    get_pricing_with_source(provider, model)
        .map(|(p, source)| (p.input_per_1m, p.output_per_1m, source))
}

#[test]
fn manual_beats_catalog_and_merges_partial_edits() {
    with_state(|| {
        assert_eq!(price("codex", "gpt-x"), Some((1.0, 4.0, PriceSource::Catalog)));
        manual(&[("codex", "gpt-x", row(Some(9.0), Some(10.0)))]);
        assert_eq!(price("codex", "gpt-x"), Some((9.0, 10.0, PriceSource::Manual)));
        // A partial row keeps the output rate underneath.
        manual(&[("codex", "gpt-x", row(Some(9.0), None))]);
        assert_eq!(price("codex", "gpt-x"), Some((9.0, 4.0, PriceSource::Manual)));
    });
}

#[test]
fn manual_beats_the_builtin_tables() {
    with_state(|| {
        assert_eq!(price("openai", "gpt-4o"), Some((2.5, 10.0, PriceSource::Hardcoded)));
        manual(&[("openai", "gpt-4o", row(Some(1.0), Some(2.0)))]);
        assert_eq!(price("openai", "gpt-4o"), Some((1.0, 2.0, PriceSource::Manual)));
        assert_eq!(price("openai", "gpt-4o-mini"), Some((0.15, 0.6, PriceSource::Hardcoded)));
    });
}

#[test]
fn an_incomplete_row_without_a_base_prices_nothing() {
    with_state(|| {
        manual(&[("codex", "incomplete", row(Some(9.0), None))]);
        assert_eq!(price("codex", "incomplete"), None);
        // Nor does a negative merge result replace a usable base.
        manual(&[("codex", "gpt-x", row(Some(-1.0), None))]);
        assert_eq!(price("codex", "gpt-x"), Some((1.0, 4.0, PriceSource::Catalog)));
    });
}

#[test]
fn an_explicit_zero_row_is_a_price() {
    with_state(|| {
        manual(&[("openai", "gpt-4o-mini", row(Some(0.0), Some(0.0)))]);
        assert_eq!(price("openai", "gpt-4o-mini"), Some((0.0, 0.0, PriceSource::Manual)));
    });
}

#[test]
fn free_namespaces_stay_free_and_skip_the_catalog() {
    with_state(|| {
        set_catalog_pricing_lookup(Some(Box::new(|_, _| Some(rates(5.0, 5.0)))));
        assert_eq!(
            price("cline", "cline-free/deepseek-v4.1-flash"),
            Some((0.0, 0.0, PriceSource::Hardcoded))
        );
    });
}

#[test]
fn a_node_prefix_reaches_the_row_keyed_by_the_node_id() {
    with_state(|| {
        manual(&[
            ("node-1", "m", row(Some(3.0), Some(6.0))),
            ("mine", "other", row(Some(7.0), Some(8.0))),
        ]);
        assert_eq!(price("mine", "m"), None);
        set_provider_node_prefixes(HashMap::from([("mine".to_owned(), "node-1".to_owned())]));
        assert_eq!(price("mine", "m"), Some((3.0, 6.0, PriceSource::Manual)));
        assert_eq!(price("node-1", "m"), Some((3.0, 6.0, PriceSource::Manual)));
        // A row under the prefix itself still applies and wins for its model.
        assert_eq!(price("mine", "other"), Some((7.0, 8.0, PriceSource::Manual)));
    });
}

#[test]
fn rows_parse_the_way_busbar_stores_them() {
    let parsed = ManualRates::from_json(&serde_json::json!({
        "input": 1.5, "output": 2, "cached": 0.5, "cacheCreation": 3, "reasoning": "4"
    }))
    .expect("object");
    assert_eq!(
        parsed,
        ManualRates {
            input: Some(1.5),
            output: Some(2.0),
            cached: Some(0.5),
            reasoning: None,
            cache_creation: Some(3.0),
        }
    );
    assert!(ManualRates::from_json(&serde_json::json!("x")).is_none());
}
