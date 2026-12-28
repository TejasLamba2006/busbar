//! Non-stream Chat response to Responses object conversion.
use super::{namespaces::ClientTools, stream::ResponsesTranslator};
use crate::StreamTranslator;
use busbar_core::{Error, Result, sse::SseEvent};
use serde_json::{Value, json};

/// Convert Chat response JSON bytes to a Responses response object.
pub fn chat_response_to_responses(body: &[u8]) -> Result<Vec<u8>> {
    chat_response_to_responses_for(body, &ClientTools::default())
}

/// As [`chat_response_to_responses`], replaying the calls as the client declared its tools.
pub fn chat_response_to_responses_for(body: &[u8], tools: &ClientTools) -> Result<Vec<u8>> {
    let value: Value = serde_json::from_slice(body)?;
    let id = value.get("id").and_then(Value::as_str).unwrap_or("");
    let choice = value.pointer("/choices/0");
    let mut chunk = json!({"id":id,"choices":[]});
    if let Some(choice) = choice {
        let message = choice.get("message").unwrap_or(&Value::Null);
        let finish = choice
            .get("finish_reason")
            .cloned()
            .unwrap_or(json!("stop"));
        chunk["choices"] = json!([{"index":choice.get("index").cloned().unwrap_or(json!(0)),"delta":message,"finish_reason":finish}]);
    }
    if let Some(usage) = value.get("usage").filter(|usage| !usage.is_null()) {
        chunk["usage"] = usage.clone();
    }
    let mut translator = ResponsesTranslator::new(
        value.get("model").and_then(Value::as_str).unwrap_or(""),
        false,
    );
    translator.set_client_tools(tools);
    let mut events = translator.feed(SseEvent::data(chunk.to_string()));
    events.extend(translator.finish());
    let response = events
        .iter()
        .find_map(|event| {
            serde_json::from_str::<Value>(&event.data)
                .ok()
                .filter(|v| v["type"] == "response.completed" || v["type"] == "response.incomplete")
                .map(|v| v["response"].clone())
        })
        .ok_or_else(|| Error::internal("Responses translation emitted no terminal response"))?;
    Ok(serde_json::to_vec(&response)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn builds_single_response_with_output_and_usage() {
        let body=br#"{"id":"chatcmpl-x","model":"m","choices":[{"index":0,"message":{"role":"assistant","content":"hello"},"finish_reason":"stop"}],"usage":{"prompt_tokens":4,"completion_tokens":2}}"#;
        let out: Value =
            serde_json::from_slice(&chat_response_to_responses(body).unwrap()).unwrap();
        assert_eq!(out["status"], "completed");
        assert_eq!(out["output"][0]["content"][0]["text"], "hello");
        assert_eq!(out["usage"]["total_tokens"], 6);
    }
    #[test]
    fn rejects_invalid_json() {
        assert!(chat_response_to_responses(b"not json").is_err());
    }

    #[test]
    fn keeps_truncated_tool_json_convertible_and_emits_function_items() {
        let truncated = br#"{"id":"chatcmpl-9","model":"gpt-x","choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"exec_command","arguments":"{\"cmd\":\"python\""}}]},"finish_reason":"tool_calls"}]}"#;
        let out: Value =
            serde_json::from_slice(&chat_response_to_responses(truncated).unwrap()).unwrap();
        assert_eq!(out["status"], "incomplete");
        assert_eq!(
            out["incomplete_details"]["reason"],
            "tool_call_arguments_incomplete"
        );

        let valid = br#"{"id":"chatcmpl-10","model":"gpt-x","choices":[{"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"get_weather","arguments":"{\"city\":\"jakarta\"}"}}]}}]}"#;
        let out: Value =
            serde_json::from_slice(&chat_response_to_responses(valid).unwrap()).unwrap();
        assert_eq!(out["output"][0]["type"], "function_call");
        assert_eq!(out["output"][0]["name"], "get_weather");
        assert_eq!(out["output"][0]["call_id"], "call_1");
    }
}
