//! Go `openai_normalize.go`: provider-scoped rewrites of a Chat Completions body, applied once
//! the body is in the Chat wire format and before it leaves for the upstream.

use serde_json::{Map, Value, json};

/// Volcengine Ark's output-token ceiling for GLM-5 models; a larger budget answers HTTP 400.
/// Busbar 1 measured it on GLM-5.2.
const VOLCENGINE_ARK_GLM5_OUTPUT_CEILING: u32 = 128_000;
/// Ark's ceiling for the Kimi family, far below the maxOutput the catalogue advertises.
const VOLCENGINE_ARK_KIMI_OUTPUT_CEILING: u32 = 32768;

/// Applies the rule set of `provider` (Go `ForwardOpenAI` head).
pub(crate) fn apply_provider_rules(provider: &str, body: &mut Value) {
    match provider {
        "openai" => rename_max_tokens(body),
        "github" => drop_copilot_temperature(body),
        "groq" => normalize_groq_gpt_oss(body),
        "volcengine-ark" => clamp_volcengine_ark_output_tokens(provider, body),
        _ => {}
    }
    floor_max_completion_tokens(body);
}

/// Busbar `maxTokens.js`: gpt-5 and newer and the o-series reject `max_tokens` on Chat
/// Completions, and reject a cap under 16 (Claude Code validates a model with `max_tokens: 1`).
fn floor_max_completion_tokens(body: &mut Value) {
    if !body.get("model").and_then(Value::as_str).is_some_and(uses_max_completion_tokens) {
        return;
    }
    rename_max_tokens(body);
    if let Some(limit) = body.get_mut("max_completion_tokens")
        && limit.as_f64().is_some_and(|n| n < 16.0)
    {
        *limit = json!(16);
    }
}

/// Busbar 1 `paramSupport.js`: GitHub Copilot refuses `temperature` for the gpt-5.4 family.
fn drop_copilot_temperature(body: &mut Value) {
    if body["model"].as_str().is_some_and(|model| model.to_ascii_lowercase().contains("gpt-5.4"))
        && let Some(object) = body.as_object_mut()
    {
        object.remove("temperature");
    }
}

/// The names a model id is made of: `openrouter/openai/gpt-6` and Bedrock's
/// `global.openai.gpt-6` both hold `gpt-6`.
fn names(model: &str) -> impl Iterator<Item = &str> {
    model.split('/').filter_map(|part| part.rsplit("openai.").next())
}

/// Busbar `paramSupport.js`: Claude models reject `temperature`, and gpt-5.6, gpt-6 and newer
/// reject every value but 1.
pub(crate) fn drop_rejected_temperature(model: &str, body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let Some(temperature) = object.get("temperature") else {
        return;
    };
    let model = model.to_ascii_lowercase();
    let fixed_at_one = names(&model).filter_map(|name| name.strip_prefix("gpt-")).any(|version| {
        version.starts_with("5.6")
            || matches!(version.as_bytes(), [b'6'..=b'9', ..] | [b'0'..=b'9', b'0'..=b'9', ..])
    });
    if model.contains("claude") || (fixed_at_one && temperature.as_f64() != Some(1.0)) {
        object.remove("temperature");
    }
}

/// GPT-5 and newer and the o-series.
pub(crate) fn uses_max_completion_tokens(model: &str) -> bool {
    names(&model.to_ascii_lowercase()).any(|part| {
        if let Some(version) = part.strip_prefix("gpt-") {
            let digits = version.bytes().take_while(u8::is_ascii_digit).count();
            return digits >= 2 || (digits == 1 && version.as_bytes()[0] >= b'5');
        }
        part.strip_prefix('o').is_some_and(|rest| {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            digits > 0 && !rest.starts_with('0') && matches!(rest.as_bytes().get(digits), None | Some(b'-'))
        })
    })
}


/// Go `renameMaxTokensBody`: `max_tokens` moves onto `max_completion_tokens` (an explicit
/// client value wins) because current OpenAI models answer 400 to the old name.
pub(crate) fn rename_max_tokens(body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let Some(budget) = object.remove("max_tokens") else {
        return;
    };
    object.entry("max_completion_tokens").or_insert(budget);
}

/// Go `isGroqGPTOSSModel`.
pub(crate) fn is_groq_gpt_oss_model(model: &str) -> bool {
    model.trim().to_ascii_lowercase().contains("gpt-oss")
}

/// Go `clampGroqReasoningEffort`: folds an effort outside Groq's `low|medium|high` to the nearest
/// level; `None` when the wire value is valid or absent.
pub(crate) fn clamp_groq_reasoning_effort(effort: Option<&Value>) -> Option<&'static str> {
    let effort = match effort {
        None | Some(Value::Null) => return None,
        Some(Value::String(effort)) => effort,
        Some(_) => return Some("medium"),
    };
    match effort.trim().to_lowercase().as_str() {
        "low" | "medium" | "high" => None,
        "" | "none" | "minimal" | "default" => Some("low"),
        "xhigh" | "max" | "ultra" => Some("high"),
        _ => Some("medium"),
    }
}

/// Go `normalizeGroqGPTOSSRequest`: clamps the effort and pins `reasoning_format=parsed` on
/// structured-output requests so Harmony's chain-of-thought stays out of the JSON content.
pub(crate) fn normalize_groq_gpt_oss(body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    if !is_groq_gpt_oss_model(object.get("model").and_then(Value::as_str).unwrap_or_default()) {
        return;
    }
    if let Some(clamped) = clamp_groq_reasoning_effort(object.get("reasoning_effort")) {
        object.insert("reasoning_effort".into(), json!(clamped));
    }
    let structured = matches!(
        object
            .get("response_format")
            .and_then(|format| format.get("type"))
            .and_then(Value::as_str),
        Some("json_object" | "json_schema")
    );
    if structured && !object.contains_key("reasoning_format") {
        object.insert("reasoning_format".into(), json!("parsed"));
    }
}

/// Go `volcengineArkOutputCeilingFor`: matched by family substring so a new variant needs no edit.
fn volcengine_ark_output_ceiling(model: &str) -> Option<u32> {
    let lower = model.to_lowercase();
    if lower.contains("glm-5") {
        Some(VOLCENGINE_ARK_GLM5_OUTPUT_CEILING)
    } else if lower.contains("kimi") {
        Some(VOLCENGINE_ARK_KIMI_OUTPUT_CEILING)
    } else {
        None
    }
}

/// Go `outputBudgetOf`: a JSON number is a budget, a string or a non-finite float is not.
fn output_budget_of(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().filter(|float| float.is_finite()).map(|float| float as i64)),
        _ => None,
    }
}

/// Go `clampVolcengineArkOutputTokens`: folds a budget above the Ark endpoint ceiling (further
/// bounded by the model's declared maxOutput) down to it, in all three budget spellings.
pub(crate) fn clamp_volcengine_ark_output_tokens(provider: &str, body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let model = object
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let Some(mut cap) = volcengine_ark_output_ceiling(&model) else {
        return;
    };
    let declared = busbar_providers::caps::get_capabilities_for_model(provider, &model).max_output;
    if declared > 0 && declared < cap {
        cap = declared;
    }
    clamp_fields(object, cap);
}

fn clamp_fields(object: &mut Map<String, Value>, cap: u32) {
    for field in ["max_tokens", "max_completion_tokens", "max_output_tokens"] {
        if object
            .get(field)
            .and_then(output_budget_of)
            .is_some_and(|budget| budget > i64::from(cap))
        {
            object.insert(field.into(), json!(cap));
        }
    }
}

#[cfg(test)]
#[path = "openai_normalize_go_test.rs"]
mod go_test;

#[cfg(test)]
mod busbar_test {
    use super::*;

    #[test]
    fn a_tiny_cap_is_raised_for_models_that_reject_it_and_others_are_untouched() {
        for model in ["gpt-5", "openrouter/gpt-6-mini", "o3-mini", "global.openai.gpt-6.1-sol", "openai/gpt-5.6-luna"] {
            let mut body = json!({"model": model, "max_tokens": 1});
            apply_provider_rules("openai-compatible-x", &mut body);
            assert_eq!(body["max_completion_tokens"], 16, "{model}");
            assert!(body.get("max_tokens").is_none());
        }
        for model in ["gpt-4o", "gpt-oss-20b", "pro3", "openai.gpt-oss-120b-1:0", "global.xai.grok-4.7"] {
            let mut body = json!({"model": model, "max_tokens": 1});
            apply_provider_rules("openai-compatible-x", &mut body);
            assert_eq!(body["max_tokens"], 1, "{model}");
        }
    }
}
