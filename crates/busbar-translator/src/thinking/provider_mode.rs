//! Operator `providerThinking` override: fills the reasoning gap a client left.
use super::{levels::budget_for_level, normalize_provider_mode};
use busbar_providers::caps::{Capabilities, get_capabilities_for_model};
use serde_json::{Map, Value, json};

/// Smallest thinking budget the Claude Messages API accepts.
const CLAUDE_MIN_THINKING_BUDGET: i64 = 1024;

/// Budget a Claude-shaped body carries for an effort level, clamped into the model's declared range
/// and never below the smallest budget the Messages API accepts.
fn claude_budget_for_level(level: &str, caps: &Capabilities) -> i64 {
    let mut budget = budget_for_level(level);
    if let Some(range) = caps.thinking_range {
        if range.min > 0 {
            budget = budget.max(i64::from(range.min));
        }
        if range.max > 0 {
            budget = budget.min(i64::from(range.max));
        }
    }
    budget.max(CLAUDE_MIN_THINKING_BUDGET)
}

/// Writes an operator level override into a Claude-shaped body in the dialect the model's
/// capability declares (Go `ApplyClaudeThinkingOverride`). The Claude wire has no `reasoning_effort`
/// field, and Anthropic answers an unknown top-level field with a 400. A body that already carries
/// a `thinking` block is left alone. Reports whether a field was written.
pub fn apply_claude_override(
    body: &mut Map<String, Value>,
    level: &str,
    caps: &Capabilities,
) -> bool {
    if body.contains_key("thinking") {
        return false;
    }
    if matches!(level, "none" | "off") {
        body.insert("thinking".into(), json!({"type": "disabled"}));
        return true;
    }
    if caps.thinking_format == "claude-adaptive" {
        body.insert("thinking".into(), json!({"type": "adaptive"}));
        if !body.get("output_config").is_some_and(Value::is_object) {
            body.insert("output_config".into(), json!({}));
        }
        if let Some(config) = body.get_mut("output_config").and_then(Value::as_object_mut) {
            config.entry("effort").or_insert_with(|| json!(level));
        }
        return true;
    }
    body.insert(
        "thinking".into(),
        json!({"type": "enabled", "budget_tokens": claude_budget_for_level(level, caps)}),
    );
    true
}

/// Applies `settings.providerThinking[provider].mode` to a request (Go `injectProviderThinkingMode`).
/// Only a gap the client left is filled, per dialect; `auto`, an empty or an unknown mode is no
/// override. `claude_client` writes the Claude dialect for a Claude Messages client. Reports
/// whether a field was written.
pub fn inject_provider_mode(
    body: &mut Value,
    mode: &str,
    claude_client: bool,
    provider: &str,
    model: &str,
) -> bool {
    let Some(mode) = normalize_provider_mode(mode).filter(|mode| mode != "auto") else {
        return false;
    };
    let Some(object) = body.as_object_mut() else {
        return false;
    };
    match mode.as_str() {
        "on" if !object.contains_key("thinking") => {
            object.insert(
                "thinking".into(),
                json!({"type": "enabled", "budget_tokens": 10000}),
            );
            true
        }
        "off" if !object.contains_key("thinking") => {
            object.insert("thinking".into(), json!({"type": "disabled"}));
            true
        }
        "on" | "off" => false,
        level if claude_client => {
            apply_claude_override(object, level, &get_capabilities_for_model(provider, model))
        }
        level if !object.contains_key("reasoning_effort") => {
            object.insert("reasoning_effort".into(), json!(level));
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_mode_fills_only_a_gap_in_the_clients_dialect() {
        let mut chat = json!({"model": "m"});
        assert!(inject_provider_mode(
            &mut chat, " HIGH ", false, "openai", "gpt-5"
        ));
        assert_eq!(chat["reasoning_effort"], "high");
        assert!(!inject_provider_mode(
            &mut chat, "low", false, "openai", "gpt-5"
        ));
        assert_eq!(chat["reasoning_effort"], "high");

        let mut claude = json!({"model": "m"});
        assert!(inject_provider_mode(
            &mut claude,
            "high",
            true,
            "claude",
            "claude-sonnet-4-5"
        ));
        assert!(claude.get("reasoning_effort").is_none());
        assert_eq!(claude["thinking"]["type"], "enabled");
        assert!(claude["thinking"]["budget_tokens"].as_i64().unwrap() >= 1024);
    }

    #[test]
    fn on_off_and_auto() {
        let mut body = json!({});
        assert!(!inject_provider_mode(&mut body, "auto", false, "p", "m"));
        assert!(!inject_provider_mode(&mut body, "banana", false, "p", "m"));
        assert!(inject_provider_mode(&mut body, "off", false, "p", "m"));
        assert_eq!(body["thinking"], json!({"type": "disabled"}));
        assert!(!inject_provider_mode(&mut body, "on", false, "p", "m"));
    }
}
