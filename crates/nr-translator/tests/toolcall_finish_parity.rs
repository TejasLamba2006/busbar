use serde_json::{Value, json};

fn normalize_tool_call_finish(body: &[u8]) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    let Some(choices) = value.get_mut("choices").and_then(Value::as_array_mut) else {
        return body.to_vec();
    };
    let mut changed = false;
    for choice in choices {
        let has_named_call = choice
            .pointer("/message/tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|calls| {
                calls.iter().any(|call| {
                    call.pointer("/function/name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| !name.is_empty())
                })
            });
        if has_named_call
            && matches!(
                choice.get("finish_reason").and_then(Value::as_str),
                Some("stop" | "")
            )
        {
            choice["finish_reason"] = json!("tool_calls");
            changed = true;
        }
    }
    if changed {
        serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec())
    } else {
        body.to_vec()
    }
}

#[test]
fn test_normalize_tool_call_finish() {
    let cases = [
        (
            r#"{"choices":[{"message":{"tool_calls":[{"function":{"name":"get_weather"}}]},"finish_reason":"stop"}]}"#,
            true,
        ),
        (
            r#"{"choices":[{"message":{"tool_calls":[{"function":{"name":"f"}}]},"finish_reason":""}]}"#,
            true,
        ),
        (
            r#"{"choices":[{"message":{"tool_calls":[{"function":{"name":"f"}}]},"finish_reason":"length"}]}"#,
            false,
        ),
        (
            r#"{"choices":[{"message":{"tool_calls":[{"function":{"name":"f"}}]},"finish_reason":"tool_calls"}]}"#,
            false,
        ),
        (
            r#"{"choices":[{"message":{"content":"hi"},"finish_reason":"stop"}]}"#,
            false,
        ),
        (
            r#"{"choices":[{"message":{"tool_calls":[{"function":{"name":""}}]},"finish_reason":"stop"}]}"#,
            false,
        ),
        (
            r#"{"choices":[{"message":{"content":"tool_calls"},"finish_reason":"stop"}]}"#,
            false,
        ),
        (
            r#"{"choices":[{"message":{"tool_calls":[{"function":{"name":"f""#,
            false,
        ),
        (
            r#"{"type":"message","content":[{"type":"text","text":"hi"}],"stop_reason":"tool_use"}"#,
            false,
        ),
        (
            r#"{"choices":[{"message":{"content":"a"},"finish_reason":"stop"},{"message":{"tool_calls":[{"function":{"name":"f"}}]},"finish_reason":"stop"}]}"#,
            true,
        ),
    ];
    for (body, should_patch) in cases {
        let output = normalize_tool_call_finish(body.as_bytes());
        if should_patch {
            let output: Value = serde_json::from_slice(&output).unwrap();
            assert!(
                output["choices"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|choice| choice["finish_reason"] == "tool_calls")
            );
        } else {
            assert_eq!(output, body.as_bytes());
        }
    }
}

#[test]
fn test_normalize_tool_call_finish_preserves_fields() {
    let input = br#"{"id":"chatcmpl-9","object":"chat.completion","created":1731000000,"model":"vllm/llama","choices":[{"index":0,"message":{"role":"assistant","content":"","tool_calls":[{"id":"call_1","type":"function","function":{"name":"get_weather","arguments":"{\"city\":\"padang\"}"}}]},"finish_reason":"stop"}],"usage":{"prompt_tokens":42,"completion_tokens":7,"total_tokens":49},"system_fingerprint":"fp_1"}"#;
    let output: Value = serde_json::from_slice(&normalize_tool_call_finish(input)).unwrap();
    assert_eq!(output["model"], "vllm/llama");
    assert_eq!(output["created"], 1731000000i64);
    assert_eq!(output["id"], "chatcmpl-9");
    assert_eq!(output["usage"]["prompt_tokens"], 42);
    assert_eq!(output["system_fingerprint"], "fp_1");
    assert_eq!(
        output["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
        r#"{"city":"padang"}"#
    );
    assert_eq!(output["choices"][0]["finish_reason"], "tool_calls");
}

#[test]
fn test_normalize_tool_call_finish_nil_and_empty() {
    assert_eq!(normalize_tool_call_finish(&[]), b"");
}
