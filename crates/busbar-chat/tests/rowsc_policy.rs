use busbar_chat::combo::capacity::{config_for, pools_from_settings};
use busbar_chat::lanes::access::model_allowed;
use serde_json::json;

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

// Go `parseAllowRules` / `providers.IsDenyEntry`: a lone `-` or `!` is a model id, not a deny rule.
#[test]
fn lone_sigil_allowlist_entry_is_a_positive_entry() {
    for sigil in ["-", "!", " - "] {
        assert!(!model_allowed(&s(&[sigil]), &s(&["gpt-4o"])), "{sigil:?} must not allow everything");
        assert!(model_allowed(&s(&[sigil]), &s(&[sigil.trim()])), "{sigil:?} matches its own id");
    }
    // A real deny entry still denies; the others stay allowed.
    assert!(!model_allowed(&s(&["-haiku"]), &s(&["claude-haiku-4"])));
    assert!(model_allowed(&s(&["-haiku"]), &s(&["claude-opus-4"])));
}

// Go `mergeAdapterDefaults`: a saved `capacityAdapter: {}` resolves to the declared defaults.
#[test]
fn empty_capacity_adapter_row_falls_back_to_declared_defaults() {
    for raw in [json!({}), json!({"capacityAdapter": {}})] {
        let pools = pools_from_settings(&raw);
        assert!(config_for("vision", &pools).enabled, "{raw}");
        assert!(config_for("audioInput", &pools).enabled, "{raw}");
    }
    // A present, partial map is returned unchanged: the absent pool stays disabled.
    let partial = json!({"capacityAdapter": {"vision": {"enabled": false}}});
    let pools = pools_from_settings(&partial);
    assert!(!config_for("vision", &pools).enabled);
    assert!(!config_for("audioInput", &pools).enabled);
}
