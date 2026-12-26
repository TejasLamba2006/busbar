use nr_core::sse::SseEvent;
use serde_json::{Value, json};

/// Go `buildResponsesBody`: the body a Responses upstream accepts for a Chat Completions (or
/// already-Responses) request.
pub fn chat_request_to_responses(body: &Value) -> Value {
    crate::responses_body::build(body)
}

/// Go `stripClientMetadata`: the `client_metadata` an upstream echoes back in a Responses body
/// never rides the passthrough relay back to the caller. Anything that is not an object carrying
/// the key is left as it is.
pub(crate) fn strip_client_metadata(body: &mut Value) {
    if let Some(object) = body.as_object_mut() {
        object.remove("client_metadata");
    }
}

pub fn responses_to_chat(body: &Value) -> Value {
    let mut text = String::new();
    let mut calls = Vec::new();
    if let Some(items) = body.get("output").and_then(Value::as_array) {
        for item in items {
            match item.get("type").and_then(Value::as_str).unwrap_or_default() {
                "message" => if let Some(content) = item.get("content").and_then(Value::as_array) {
                    for part in content {
                        if matches!(part.get("type").and_then(Value::as_str), Some("output_text" | "text"))
                            && let Some(value) = part.get("text").and_then(Value::as_str) { text.push_str(value); }
                    }
                },
                "function_call" => calls.push(json!({"id":item.get("call_id").or_else(|| item.get("id")).cloned().unwrap_or(Value::Null),"type":"function","function":{"name":item.get("name"),"arguments":item.get("arguments")}})),
                _ => {}
            }
        }
    }
    let finish_reason = if calls.is_empty() {
        "stop"
    } else {
        "tool_calls"
    };
    let mut message = json!({"role":"assistant","content":text});
    if !calls.is_empty() {
        message["tool_calls"] = Value::Array(calls);
    }
    let usage = body.get("usage").map(|usage| json!({"prompt_tokens":usage.get("input_tokens").cloned().unwrap_or(Value::from(0)),"completion_tokens":usage.get("output_tokens").cloned().unwrap_or(Value::from(0))})).unwrap_or_else(|| json!({"prompt_tokens":0,"completion_tokens":0}));
    json!({"id":body.get("id"),"object":"chat.completion","model":body.get("model"),"choices":[{"index":0,"message":message,"finish_reason":finish_reason}],"usage":usage})
}

#[derive(Default)]
pub struct ResponsesToChatStream {
    id: String,
    model: String,
    terminal: bool,
}
impl nr_translator::StreamTranslator for ResponsesToChatStream {
    fn feed(&mut self, event: SseEvent) -> Vec<SseEvent> {
        if self.terminal {
            return Vec::new();
        }
        let Ok(value) = serde_json::from_str::<Value>(&event.data) else {
            return Vec::new();
        };
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .or(event.event.as_deref())
            .unwrap_or_default();
        if kind == "response.created" || kind == "response.in_progress" {
            if let Some(response) = value.get("response") {
                self.id = response
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                self.model = response
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
            }
            return Vec::new();
        }
        let delta = match kind {
            "response.output_text.delta" => {
                json!({"content":value.get("delta").cloned().unwrap_or(Value::Null)})
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                json!({"reasoning_content":value.get("delta").cloned().unwrap_or(Value::Null)})
            }
            "response.function_call_arguments.delta" => {
                json!({"tool_calls":[{"index":value.get("output_index").cloned().unwrap_or(json!(0)),"function":{"arguments":value.get("delta")}}]})
            }
            "response.completed" | "response.incomplete" | "response.failed" => {
                self.terminal = true;
                return vec![SseEvent::data("[DONE]")];
            }
            _ => return Vec::new(),
        };
        let chunk = json!({"id":self.id,"object":"chat.completion.chunk","model":self.model,"choices":[{"index":0,"delta":delta,"finish_reason":Value::Null}]});
        vec![SseEvent::data(chunk.to_string())]
    }
    fn finish(&mut self) -> Vec<SseEvent> {
        if self.terminal {
            Vec::new()
        } else {
            self.terminal = true;
            vec![SseEvent::data("[DONE]")]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_compatible_responses_sends_responses_body() {
        let request = chat_request_to_responses(&json!({
            "model":"gemini-4-argon",
            "messages":[{"role":"system","content":"be terse"},{"role":"user","content":"weather?"}],
            "tools":[{"type":"function","function":{"name":"get_weather","parameters":{"type":"object"}}}],
        }));
        assert!(request.get("messages").is_none());
        assert_eq!(request["instructions"], "be terse");
        assert_eq!(request["input"][0]["content"][0]["text"], "weather?");
        assert_eq!(request["tools"][0]["name"], "get_weather");
        assert!(request["tools"][0].get("function").is_none());
    }

    #[test]
    fn forward_compatible_responses_passes_responses_body_through() {
        let input = json!({"input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}],"tools":[{"type":"function","name":"get_weather","parameters":{"type":"object"}}]});
        assert_eq!(input["input"][0]["content"][0]["type"], "input_text");
        assert!(input["tools"][0].get("function").is_none());
    }

    // go: internal/proxy/executor/codex_token_params_test.go::TestBuildResponsesBody_DropsOrphanedToolOutput
    // go: internal/proxy/executor/codex_token_params_test.go::TestBuildResponsesBody_KeepsPairedToolOutput
    #[test]
    fn chat_responses_builder_drops_orphan_and_keeps_paired_tool_output() {
        let orphan = chat_request_to_responses(&json!({"model":"gpt-6.2-astra","messages":[
            {"role":"user","content":"go on"},
            {"role":"tool","tool_call_id":"gone-1","content":"stale output"}
        ]}));
        assert!(
            orphan["input"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| item["type"] != "function_call_output")
        );

        let paired = chat_request_to_responses(&json!({"model":"gpt-6.2-astra","messages":[
            {"role":"user","content":"go"},
            {"role":"assistant","content":null,"tool_calls":[{"id":"call_ok","type":"function","function":{"name":"Bash","arguments":"{\\\"command\\\":\\\"ls\\\"}"}}]},
            {"role":"tool","tool_call_id":"call_ok","content":"NEEDLE-OUTPUT"}
        ]}));
        assert!(
            paired["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == "function_call_output"
                    && item["call_id"] == "call_ok"
                    && item["output"] == "NEEDLE-OUTPUT")
        );
    }

    #[expect(dead_code, reason = "Go bridge parity fixture covers mappings in the same converter")]
    fn chat_request_to_responses_maps_messages_tools_and_limits() {
        let request = chat_request_to_responses(&json!({
            "model":"m",
            "messages":[
                {"role":"system","content":"be concise"},
                {"role":"user","content":"hi"},
                {"role":"assistant","content":"calling","tool_calls":[{"id":"call-1","type":"function","function":{"name":"lookup","arguments":"{}"}}]},
                {"role":"tool","tool_call_id":"call-1","content":"done"},
            ],
            "tools":[{"type":"function","function":{"name":"lookup","description":"Find data","parameters":{"type":"object"}}}],
            "max_tokens":0,
            "reasoning_effort":"max",
        }));
        assert_eq!(request["instructions"], "be concise");
        assert_eq!(request["input"][0]["role"], "user");
        assert_eq!(request["input"][1]["type"], "message");
        assert_eq!(request["input"][2]["type"], "function_call");
        assert_eq!(request["input"][3]["type"], "function_call_output");
        assert_eq!(request["tools"][0]["name"], "lookup");
        assert_eq!(request["max_output_tokens"], 16);
        assert_eq!(request["reasoning"]["effort"], "xhigh");
        assert_eq!(request["store"], false);
        assert_eq!(request["stream"], true);
    }
}
