use super::*;
use serde_json::json;

#[test]
fn legacy_and_modern_pools_normalize_and_flatten_in_priority_order() {
    let legacy = normalize_entry(&json!(["p/model",{"model":"oc/mimo-v2.5-free"}]));
    assert!(legacy.enabled);
    assert_eq!(legacy.models, ["p/model", DEFAULT_FALLBACK_MODEL]);
    let pools = json!({"vision":{"models":["a/model","shared/model"]},"pdf":{"enabled":true,"roundRobin":true,"models":["shared/model","b/model"]}});
    assert_eq!(
        flatten_models(&pools),
        ["a/model", "shared/model", "b/model"]
    );
    assert_eq!(strategy_for(&config_for("pdf", &pools)), "round-robin");
}
