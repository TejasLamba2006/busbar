use async_trait::async_trait;
use busbar_core::Result;
use serde_json::{Value, json};

use crate::{ExecRequest, ExecResponse, Executor, OpenAiExecutor};

pub struct NvidiaExecutor;

#[async_trait]
impl Executor for NvidiaExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        sanitize_body(&mut req.body);
        OpenAiExecutor.execute(req).await
    }
}

pub(crate) fn sanitize_body(body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    for key in [
        "client_metadata",
        "prompt_cache_key",
        "service_tier",
        "anthropic_beta",
        "thinking_budget",
        "user_id",
        "custom_field",
    ] {
        object.remove(key);
    }
    normalize_reasoning(object);
    // Asks this model's chat template for an answer that is not empty.
    if object.get("model").and_then(Value::as_str) == Some("nvidia/nemotron-3.5-lightning-30b-a3b") {
        let kwargs = object.entry("chat_template_kwargs").or_insert_with(|| json!({}));
        if !kwargs.is_object() {
            *kwargs = json!({});
        }
        kwargs["force_nonempty_content"] = json!(true);
    }
    if object
        .get("model")
        .and_then(Value::as_str)
        .is_some_and(|model| model.to_ascii_lowercase().contains("minimax"))
    {
        object.remove("thinking");
    }
    if let Some(tools) = object.get_mut("tools") {
        coerce_schema_numbers(tools);
    }
}

fn normalize_reasoning(body: &mut serde_json::Map<String, Value>) -> bool {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return false;
    };
    let mut changed = false;
    for message in messages {
        let Some(message) = message.as_object_mut() else {
            continue;
        };
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(reasoning) = message.remove("reasoning") else {
            continue;
        };
        let canonical_is_empty = message.get("reasoning_content").is_none_or(|value| {
            value.is_null() || value.as_str().is_some_and(|s| s.trim().is_empty())
        });
        if canonical_is_empty {
            message.insert("reasoning_content".into(), reasoning);
        }
        changed = true;
    }
    changed
}

fn coerce_schema_numbers(value: &mut Value) -> bool {
    const NUMERIC_KEYS: &[&str] = &[
        "minimum",
        "maximum",
        "minLength",
        "maxLength",
        "minItems",
        "maxItems",
        "minProperties",
        "maxProperties",
        "multipleOf",
    ];
    match value {
        Value::Array(values) => values.iter_mut().any(coerce_schema_numbers),
        Value::Object(fields) => {
            let mut changed = false;
            for (key, value) in fields {
                if NUMERIC_KEYS.contains(&key.as_str())
                    && let Some(text) = value.as_str()
                {
                    if let Ok(integer) = text.trim().parse::<i64>() {
                        *value = Value::from(integer);
                        changed = true;
                        continue;
                    }
                    if let Ok(number) = text.trim().parse::<f64>()
                        && number.is_finite()
                        && let Some(number) = serde_json::Number::from_f64(number)
                    {
                        *value = Value::Number(number);
                        changed = true;
                        continue;
                    }
                }
                changed |= coerce_schema_numbers(value);
            }
            changed
        }
        _ => false,
    }
}

#[cfg(test)]
mod go_parity_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn coercion_ignores_ambiguous_constraints_and_preserves_clean_requests() {
        let clean = br#"{ "model" : "m", "messages" : [] }"#;
        let mut clean_value: Value = serde_json::from_slice(clean).unwrap();
        let before = clean_value.clone();
        sanitize_body(&mut clean_value);
        assert_eq!(clean_value, before);
        let mut clean_with_canonical_reasoning =
            json!({"messages":[{"role":"assistant","reasoning_content":"thought"}]});
        sanitize_body(&mut clean_with_canonical_reasoning);
        assert_eq!(
            clean_with_canonical_reasoning["messages"][0]["reasoning_content"],
            "thought"
        );

        let mut value = json!({"tools":[{"function":{"parameters":{"exclusiveMinimum":true,"minimum":" 2.5 ","maximum":"many"}}}]});
        sanitize_body(&mut value);
        assert_eq!(value["tools"][0]["function"]["parameters"]["minimum"], 2.5);
        assert_eq!(
            value["tools"][0]["function"]["parameters"]["exclusiveMinimum"],
            true
        );
        assert_eq!(
            value["tools"][0]["function"]["parameters"]["maximum"],
            "many"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nvidia_sanitizes_only_rejected_request_fields() {
        let mut body = json!({
            "model":"minimax-m2", "service_tier":"priority", "temperature":0.7,
            "thinking":{"type":"enabled"},
            "messages":[{"role":"assistant","reasoning":"thought","reasoning_content":" "}],
            "tools":[{"function":{"parameters":{"properties":{"n":{"type":"number","maximum":"12"}}}}}]
        });
        sanitize_body(&mut body);
        assert!(body.get("service_tier").is_none());
        assert!(body.get("thinking").is_none());
        assert_eq!(body["temperature"], 0.7);
        assert_eq!(body["messages"][0]["reasoning_content"], "thought");
        assert!(body["messages"][0].get("reasoning").is_none());
        assert_eq!(
            body["tools"][0]["function"]["parameters"]["properties"]["n"]["maximum"],
            12
        );
    }

    #[test]
    fn explicit_reasoning_and_non_numeric_schema_values_survive() {
        let mut body = json!({
            "messages":[{"role":"assistant","reasoning":"alias","reasoning_content":"canonical"}],
            "tools":[{"function":{"parameters":{"maximum":"many"}}}]
        });
        sanitize_body(&mut body);
        assert_eq!(body["messages"][0]["reasoning_content"], "canonical");
        assert_eq!(
            body["tools"][0]["function"]["parameters"]["maximum"],
            "many"
        );
    }
}

#[cfg(test)]
#[path = "nvidia_go_test.rs"]
mod go_tests_nvidia;
