//! Extraction and normalization of reasoning requests from wire dialects.
use super::Intent;
use serde_json::{Map, Value};

/// Parse a JSON request's reasoning controls using provider dialect precedence.
pub fn extract(body: &Value) -> Option<Intent> {
    let object = body.as_object()?;
    if let Some(level) = object
        .get("output_config")
        .and_then(|v| v.get("effort"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(effort(level));
    }
    if let Some(level) = object
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(effort(level));
    }
    if let Some(reasoning) = object.get("reasoning").and_then(Value::as_object) {
        if let Some(level) = reasoning
            .get("effort")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Some(effort(level));
        }
        if let Some(enabled) = reasoning.get("enabled").and_then(Value::as_bool) {
            return Some(if enabled { Intent::Auto } else { Intent::None });
        }
    }
    if let Some(thinking) = object.get("thinking").and_then(Value::as_object) {
        match thinking.get("type").and_then(Value::as_str).unwrap_or("") {
            "disabled" => return Some(Intent::None),
            "adaptive" | "enabled" => {
                return Some(
                    number(thinking.get("budget_tokens"))
                        .filter(|n| *n > 0)
                        .map_or(Intent::Auto, Intent::Budget),
                );
            }
            _ => {}
        }
    }
    for config in gemini_configs(object) {
        if let Some(level) = config
            .get("thinkingLevel")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Some(Intent::Level(level.trim().to_ascii_lowercase()));
        }
        if let Some(budget) = number(config.get("thinkingBudget")) {
            return Some(match budget {
                0 => Intent::None,
                n if n < 0 => Intent::Auto,
                n => Intent::Budget(n),
            });
        }
    }
    if let Some(enabled) = object.get("enable_thinking").and_then(Value::as_bool) {
        if !enabled {
            return Some(Intent::None);
        }
        return Some(
            number(object.get("thinking_budget"))
                .filter(|n| *n > 0)
                .map_or(Intent::Auto, Intent::Budget),
        );
    }
    None
}

/// Normalize an explicit operator override mode.
pub const PROVIDER_THINKING_MODES: [&str; 10] = [
    "auto", "on", "off", "none", "minimal", "low", "medium", "high", "xhigh", "max",
];

/// Normalize supported provider-thinking override mode.
pub fn normalize_provider_mode(mode: &str) -> Option<String> {
    let value = mode.trim().to_ascii_lowercase();
    PROVIDER_THINKING_MODES
        .contains(&value.as_str())
        .then_some(value)
}

fn effort(value: &str) -> Intent {
    match value.trim().to_ascii_lowercase().as_str() {
        "none" | "off" => Intent::None,
        "auto" => Intent::Auto,
        level => Intent::Level(level.into()),
    }
}
fn gemini_configs(body: &Map<String, Value>) -> Vec<&Map<String, Value>> {
    let mut configs = Vec::new();
    if let Some(tc) = body.get("thinkingConfig").and_then(Value::as_object) {
        configs.push(tc);
    }
    if let Some(tc) = body
        .get("generationConfig")
        .and_then(|v| v.get("thinkingConfig"))
        .and_then(Value::as_object)
    {
        configs.push(tc);
    }
    if let Some(tc) = body
        .get("request")
        .and_then(|v| v.get("generationConfig"))
        .and_then(|v| v.get("thinkingConfig"))
        .and_then(Value::as_object)
    {
        configs.push(tc);
    }
    configs
}
fn number(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if let Some(n) = value.as_i64() {
        return (n <= (1 << 30)).then_some(n);
    }
    if let Some(n) = value.as_u64() {
        return (n <= (1 << 30) as u64).then_some(n as i64);
    }
    if let Some(n) = value.as_f64() {
        return (n.is_finite() && n <= (1 << 30) as f64).then_some(n as i64);
    }
    value
        .as_str()?
        .trim()
        .parse::<i64>()
        .ok()
        .filter(|n| *n <= (1 << 30))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extracts_precedence_and_nested_gemini_configs() {
        assert_eq!(
            extract(
                &serde_json::json!({"output_config":{"effort":" HIGH "},"reasoning_effort":"low"})
            ),
            Some(Intent::Level("high".into()))
        );
        assert_eq!(
            extract(&serde_json::json!({"reasoning":{"enabled":false}})),
            Some(Intent::None)
        );
        assert_eq!(
            extract(
                &serde_json::json!({"request":{"generationConfig":{"thinkingConfig":{"thinkingBudget":4096}}}})
            ),
            Some(Intent::Budget(4096))
        );
        assert_eq!(
            extract(&serde_json::json!({"thinking":{"type":"enabled","budget_tokens":0}})),
            Some(Intent::Auto)
        );
    }
    #[test]
    fn provider_modes_are_trimmed_and_closed() {
        assert_eq!(normalize_provider_mode(" HIGH "), Some("high".into()));
        assert_eq!(normalize_provider_mode("ultra"), None);
    }

    #[test]
    fn extract_matches_go_intent_precedence_matrix() {
        for (body, want) in [
            (serde_json::json!({}), None),
            (
                serde_json::json!({"reasoning_effort":" none "}),
                Some(Intent::None),
            ),
            (
                serde_json::json!({"reasoning_effort":" auto "}),
                Some(Intent::Auto),
            ),
            (
                serde_json::json!({"reasoning_effort":" high ","thinking":{"type":"disabled"}}),
                Some(Intent::Level("high".into())),
            ),
            (
                serde_json::json!({"thinking":{"type":"disabled","budget_tokens":9}}),
                Some(Intent::None),
            ),
            (
                serde_json::json!({"thinking":{"type":"enabled","budget_tokens":24576}}),
                Some(Intent::Budget(24576)),
            ),
            (
                serde_json::json!({"thinking":{"type":"enabled","budget_tokens":0}}),
                Some(Intent::Auto),
            ),
            (
                serde_json::json!({"thinkingConfig":{"thinkingLevel":" HIGH "}}),
                Some(Intent::Level("high".into())),
            ),
            (
                serde_json::json!({"thinkingConfig":{"thinkingBudget":"4096"}}),
                Some(Intent::Budget(4096)),
            ),
            (
                serde_json::json!({"generationConfig":{"thinkingConfig":{"thinkingBudget":0}}}),
                Some(Intent::None),
            ),
            (
                serde_json::json!({"generationConfig":{"thinkingConfig":{"thinkingBudget":-1}}}),
                Some(Intent::Auto),
            ),
            (
                serde_json::json!({"request":{"generationConfig":{"thinkingConfig":{"thinkingBudget":4096}}}}),
                Some(Intent::Budget(4096)),
            ),
            (
                serde_json::json!({"enable_thinking":true,"thinking_budget":"2048"}),
                Some(Intent::Budget(2048)),
            ),
            (
                serde_json::json!({"enable_thinking":false}),
                Some(Intent::None),
            ),
            (serde_json::json!({"thinking_budget":4096}), None),
            (
                serde_json::json!({"params":{"reasoning_effort":"high"}}),
                None,
            ),
            (serde_json::json!({"thinking":{"type":"budget"}}), None),
            (
                serde_json::json!({"reasoning":{"effort":"high","enabled":false}}),
                Some(Intent::Level("high".into())),
            ),
        ] {
            assert_eq!(extract(&body), want, "{body}");
        }
    }
}
