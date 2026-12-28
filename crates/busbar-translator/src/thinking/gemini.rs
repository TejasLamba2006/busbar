//! ThinkingConfig builders and token floors for Gemini APIs.
use super::{
    Intent,
    levels::{to_budget, to_gemini_thinking_level, to_level},
};
use serde_json::{Value, json};

/// Build Gemini thinkingConfig and output-token floor for a model that can always disable thinking.
pub fn gemini_config(
    intent: Option<&Intent>,
    format: &str,
    include_thoughts: Option<bool>,
    supported: &[String],
) -> (Option<Value>, i64) {
    gemini_config_for(intent, format, true, None, include_thoughts, supported)
}

/// Build Gemini thinkingConfig and output-token floor.
///
/// `supported` is the model's advertised level set: a level outside it is rejected by the API
/// ("minimal" is a 400 on Gemini 4), so it is clamped onto the first advertised level.
/// `range` bounds the budget of `gemini-budget`; `can_disable` gates the zero-budget disable.
pub fn gemini_config_for(
    intent: Option<&Intent>,
    format: &str,
    can_disable: bool,
    range: Option<(i64, i64)>,
    include_thoughts: Option<bool>,
    supported: &[String],
) -> (Option<Value>, i64) {
    let Some(intent) = intent else {
        return (None, 0);
    };
    match format {
        "gemini-level" => {
            let mut level = if matches!(intent, Intent::None) {
                "minimal"
            } else {
                to_gemini_thinking_level(Some(intent))
            };
            if matches!(to_level(Some(intent)).as_str(), "xhigh" | "max" | "ultra")
                && supported.iter().any(|candidate| candidate == "xhigh")
            {
                level = "xhigh";
            }
            if !supported.is_empty() && !supported.iter().any(|candidate| candidate == level) {
                level = supported
                    .iter()
                    .map(String::as_str)
                    .find(|candidate| *candidate != "none")
                    .unwrap_or(level);
            }
            let include = if level == "minimal" {
                false
            } else {
                include_thoughts.unwrap_or(true)
            };
            let floor = gemini_level_output_floor(level);
            (
                Some(json!({"thinkingLevel":level,"includeThoughts":include})),
                floor,
            )
        }
        "gemini-budget" => {
            // A disabled request does not raise maxOutputTokens: the floor stays 0.
            if matches!(intent, Intent::None) && can_disable {
                return (Some(json!({"thinkingBudget":0,"includeThoughts":false})), 0);
            }
            let budget = to_budget(Some(intent), range).unwrap_or(-1);
            (
                Some(json!({"thinkingBudget":budget,"includeThoughts":true})),
                gemini_budget_output_floor(budget),
            )
        }
        _ => (None, 0),
    }
}
/// Minimum maxOutputTokens for a thinking level; an unknown or absent level falls back to high.
pub fn gemini_level_output_floor(level: &str) -> i64 {
    match level {
        "minimal" => 4096,
        "low" => 8192,
        "medium" => 16384,
        _ => 65535,
    }
}
/// Minimum maxOutputTokens Gemini needs for a budget.
pub fn gemini_budget_output_floor(budget: i64) -> i64 {
    if budget == -1 {
        32768
    } else if budget <= 1024 {
        8192
    } else if budget <= 8192 {
        16384
    } else if budget <= 24576 {
        32768
    } else {
        65535
    }
}
/// Set top-level or request-envelope Gemini thinking config.
pub fn set_gemini_thinking(body: &mut Value, config: Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let target = if object.get("request").and_then(Value::as_object).is_some() {
        object.get_mut("request").and_then(Value::as_object_mut)
    } else {
        Some(object)
    };
    if let Some(target) = target {
        let generation = target
            .entry("generationConfig")
            .or_insert_with(|| json!({}));
        if let Some(generation) = generation.as_object_mut() {
            generation.insert("thinkingConfig".into(), config);
        }
    }
}
/// Raise Gemini maxOutputTokens to a floor capped by max output capability.
pub fn ensure_output_floor(body: &mut Value, floor: i64, max_output: Option<i64>) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let container = if object.get("request").and_then(Value::as_object).is_some() {
        object.get_mut("request").and_then(Value::as_object_mut)
    } else {
        Some(object)
    };
    let Some(container) = container else { return };
    let Some(generation) = container
        .entry("generationConfig")
        .or_insert_with(|| json!({}))
        .as_object_mut()
    else {
        return;
    };
    let limit = max_output
        .filter(|n| *n > 0)
        .map_or(floor, |max| floor.min(max));
    let current = generation.get("maxOutputTokens").and_then(Value::as_i64);
    if current.is_none_or(|value| value < limit) {
        generation.insert("maxOutputTokens".into(), json!(limit));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gemini_budget_floor_and_disable() {
        assert_eq!(gemini_budget_output_floor(-1), 32768);
        assert_eq!(gemini_budget_output_floor(1024), 8192);
        assert_eq!(gemini_budget_output_floor(8192), 16384);
        assert_eq!(
            gemini_config(Some(&Intent::None), "gemini-budget", None, &[]),
            (Some(json!({"thinkingBudget":0,"includeThoughts":false})), 0)
        );
        assert_eq!(gemini_config(None, "gemini-level", None, &[]), (None, 0));
    }
    #[test]
    fn nested_envelope_and_output_floor() {
        let mut body = json!({"request":{}});
        set_gemini_thinking(&mut body, json!({"thinkingBudget":0}));
        assert_eq!(
            body["request"]["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            0
        );
        body["request"]["generationConfig"] = json!({"thinkingConfig":{"thinkingBudget":0}});
        ensure_output_floor(&mut body, 65535, Some(4096));
        assert_eq!(body["request"]["generationConfig"]["maxOutputTokens"], 4096);
    }
}
