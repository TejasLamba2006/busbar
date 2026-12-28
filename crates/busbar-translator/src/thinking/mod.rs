//! Reasoning intent parsing, provider-family writers, and JSON-fence helpers.

mod format;
mod gemini;
mod intent;
mod jsonfence;
mod levels;
mod mapping;
mod provider_mode;
mod writers;

pub use format::{
    Captured, Suffix, apply_for_model, apply_for_model_with, apply_json, apply_request,
    body_mentions_thinking, carries_thinking,
    body_model_has_suffix, capture_thinking, clamp_disable_to_minimal, model_suffix_intent,
    normalize_thinking_config, openai_thinking_display, parse_suffix, resolve_family, suffix_intent_for,
    resolve_format, strip, strip_suffix,
};
pub use gemini::{
    ensure_output_floor, gemini_budget_output_floor, gemini_config, gemini_config_for,
    gemini_level_output_floor, set_gemini_thinking,
};
pub use intent::{PROVIDER_THINKING_MODES, extract, normalize_provider_mode};
pub use jsonfence::{apply_contents, apply_json_fence, strip_json_fence, wants_json};
pub use levels::{
    EFFORT_LEVELS, budget_for_level, budget_to_effort, budget_to_level, effort_to_budget,
    effort_to_gemini_level, known_effort, normalize_openai_level, to_budget,
    to_gemini_thinking_level, to_kimi_reasoning_effort, to_level,
};
pub use mapping::{ProviderFamily, apply};
pub use provider_mode::{apply_claude_override, inject_provider_mode};
pub use writers::{level_for, normalize_display, openai_level_for};

/// Normalized request reasoning mode or explicit token budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    None,
    Auto,
    Level(String),
    Budget(i64),
}

#[cfg(test)]
mod fixture_tests {
    use serde_json::Value;

    #[test]
    fn copied_catalog_fixture_has_valid_provider_model_level_sets() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../tests/data/thinking/thinking_levels.json"
        ))
        .unwrap();
        assert_eq!(fixture["upstreamVersion"], "v0.5.109");
        let models = fixture["models"].as_object().unwrap();
        let pairs = models
            .values()
            .filter_map(Value::as_object)
            .map(serde_json::Map::len)
            .sum::<usize>();
        assert_eq!(pairs, 1823);
        assert_eq!(models["openai"]["gpt-5.5"][0], "none");
        assert_eq!(models["cursor"]["default"], Value::Null);
    }
}
