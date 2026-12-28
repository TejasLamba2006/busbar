use serde_json::{Map, Value, json};

#[derive(Clone)]
struct Tier {
    name: String,
    tokens: u64,
    default: bool,
}

fn token_count(value: &Value) -> Option<u64> {
    if let Some(tokens) = value.as_u64() {
        return Some(tokens);
    }
    let value = value.as_str()?.trim().to_ascii_uppercase();
    let (number, multiplier) = match value.as_bytes().last()? {
        b'K' => (&value[..value.len() - 1], 1_000.0),
        b'M' => (&value[..value.len() - 1], 1_000_000.0),
        _ => (value.as_str(), 1.0),
    };
    let parsed = number.parse::<f64>().ok()? * multiplier;
    (parsed.is_finite() && parsed > 0.0 && parsed <= u64::MAX as f64).then_some(parsed as u64)
}

fn tiers(config: &Map<String, Value>) -> Vec<Tier> {
    let Some(entries) = config
        .get("context_config")
        .or_else(|| config.get("contextConfig"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut tiers = Vec::new();
    for entry in entries {
        let Some(object) = entry.as_object() else {
            continue;
        };
        let tokens = [
            "tokenCount",
            "token_count",
            "max_input_tokens",
            "maxInputTokens",
            "contextLength",
            "context_length",
        ]
        .iter()
        .find_map(|key| object.get(*key).and_then(token_count));
        let Some(tokens) = tokens else {
            continue;
        };
        let name = ["name", "label", "display_name", "displayName", "key", "id"]
            .iter()
            .find_map(|key| {
                object
                    .get(*key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| {
                if tokens >= 1_000_000 && tokens % 1_000_000 == 0 {
                    format!("{}M", tokens / 1_000_000)
                } else {
                    format!("{tokens}")
                }
            });
        let default = ["isDefault", "is_default", "default"]
            .iter()
            .any(|key| object.get(*key) == Some(&Value::Bool(true)));
        tiers.push(Tier {
            name,
            tokens,
            default,
        });
    }
    tiers.sort_by_key(|tier| tier.tokens);
    tiers.dedup_by_key(|tier| tier.tokens);
    tiers
}

fn cjk(character: char) -> bool {
    matches!(character as u32, 0x1100..=0x11ff | 0x2e80..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff | 0xff00..=0xffef)
}

pub(crate) fn apply(model_config: &Map<String, Value>, payload: &mut Value) {
    let available = tiers(model_config);
    if available.is_empty() {
        return;
    }
    let default = available
        .iter()
        .find(|tier| tier.default)
        .or_else(|| available.first())
        .expect("tiers not empty");
    let input = format!(
        "{}{}{}",
        payload.get("system").unwrap_or(&Value::Null),
        payload.get("messages").unwrap_or(&Value::Null),
        payload.get("tools").unwrap_or(&Value::Null)
    );
    let chars = input.chars().count() as u64;
    let cjk_count = input.chars().filter(|character| cjk(*character)).count() as u64;
    let needed = ((cjk_count + (chars - cjk_count).div_ceil(4)) as f64 * 1.15).ceil() as u64;
    let current = model_config
        .get("max_input_tokens")
        .and_then(token_count)
        .unwrap_or(default.tokens);
    let selected = if std::env::var("QODER_CONTEXT_TIER")
        .is_ok_and(|value| value.trim().eq_ignore_ascii_case("max"))
    {
        available.last()
    } else if needed > current {
        available
            .iter()
            .find(|tier| tier.tokens >= needed && tier.tokens > current)
            .or_else(|| available.last())
    } else {
        None
    };
    let Some(selected) = selected else {
        return;
    };
    payload["parameters"]["context_length"] = json!(selected.tokens);
    payload["model_config"]["max_input_tokens"] = json!(selected.tokens);
    payload["chat_context"]["extra"]["ideModelConfigOverride"]["max_input_tokens"] =
        json!(selected.tokens);
    let _ = &selected.name;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn qoder_context_tier_escalates_only_when_prompt_exceeds_default() {
        let config = serde_json::from_value::<Map<String, Value>>(json!({"max_input_tokens":100,"context_config":[{"name":"100","tokenCount":100,"isDefault":true},{"name":"1K","tokenCount":"1K"}]})).unwrap();
        let mut payload = json!({"system":"x".repeat(500),"messages":[],"tools":[],"parameters":{},"model_config":{},"chat_context":{"extra":{}}});
        apply(&config, &mut payload);
        assert_eq!(payload["parameters"]["context_length"], 1000);
    }
}
