use crate::{
    claude::{cost::PricingSeed, sanitize::sanitize_tool_id, structured::STRUCTURED_OUTPUT_TOOL},
    shared::{
        dsml::extract_dsml_tool_calls, json_repair::safe_tool_call_input,
        sanitize::{OwnSchemaTools, sanitize_declared_tool_args},
    },
};
use serde_json::{Value, json};

/// Translates OpenAI Chat Completions response JSON into a Claude Messages response.
pub fn translate_openai_response_to_claude(body: &Value) -> Value {
    translate_openai_response_to_claude_priced(body, &PricingSeed::default())
}

/// [`translate_openai_response_to_claude`] for a client whose `own_tools` keep their arguments.
pub fn translate_openai_response_to_claude_for(body: &Value, own_tools: &OwnSchemaTools) -> Value {
    translate(body, &PricingSeed::default(), own_tools)
}

/// [`translate_openai_response_to_claude`] that also carries the request's cost on the wire usage.
pub fn translate_openai_response_to_claude_priced(body: &Value, seed: &PricingSeed) -> Value {
    translate(body, seed, &OwnSchemaTools::default())
}

fn translate(body: &Value, seed: &PricingSeed, own_tools: &OwnSchemaTools) -> Value {
    if body.get("type").and_then(Value::as_str) == Some("message")
        && body.get("role").and_then(Value::as_str) == Some("assistant")
    {
        return body.clone();
    }
    let choice = body.pointer("/choices/0").unwrap_or(&Value::Null);
    let message = choice.get("message").unwrap_or(&Value::Null);
    let mut content = Vec::new();
    let reasoning = ["reasoning_content", "reason_result", "reasoning"]
        .iter()
        .find_map(|key| message.get(*key).and_then(Value::as_str))
        .or_else(|| {
            message
                .pointer("/reasoning_details/0/text")
                .and_then(Value::as_str)
        })
        .unwrap_or("");
    if !reasoning.is_empty() {
        content.push(json!({"type":"thinking","thinking":reasoning}));
    }
    let mut dsml_calls = Vec::new();
    if let Some(text) = message.get("content").and_then(Value::as_str) {
        let (prose, calls) = extract_dsml_tool_calls(text, &[]);
        if !prose.is_empty() {
            content.push(json!({"type":"text","text":prose}));
        }
        dsml_calls = calls;
    } else if let Some(parts) = message.get("content").and_then(Value::as_array) {
        for part in parts {
            match part.get("type").and_then(Value::as_str).unwrap_or("") {
                "text" => {
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        let (prose, calls) = extract_dsml_tool_calls(text, &[]);
                        if !prose.is_empty() {
                            content.push(json!({"type":"text","text":prose}));
                        }
                        dsml_calls.extend(calls);
                    }
                }
                "thinking" => {
                    let text = part
                        .get("thinking")
                        .and_then(Value::as_str)
                        .or_else(|| part.get("text").and_then(Value::as_str))
                        .unwrap_or("");
                    if !text.is_empty() {
                        content.push(json!({"type":"thinking","thinking":text}));
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            let function = call.get("function").unwrap_or(&Value::Null);
            let raw_name = function.get("name").and_then(Value::as_str).unwrap_or("");
            let name = crate::gemini::antigravity::uncloak_tool_name(raw_name, None);
            if name.is_empty() {
                continue;
            }
            let tool_name = raw_name.strip_prefix("proxy_").unwrap_or(raw_name);
            let raw = function
                .get("arguments")
                .and_then(Value::as_str)
                .unwrap_or("");
            let id = call.get("id").and_then(Value::as_str).unwrap_or("");
            let sanitized = sanitize_declared_tool_args(tool_name, raw, own_tools);
            let input = safe_tool_call_input(if sanitized == raw { raw } else { &sanitized });
            if name == STRUCTURED_OUTPUT_TOOL {
                content.push(json!({"type":"text","text":input.to_string()}));
            } else {
                content.push(
                    json!({"type":"tool_use","id":sanitize_tool_id(id),"name":name,"input":input}),
                );
            }
        }
    }
    for call in dsml_calls {
        content.push(json!({"type":"tool_use","id":call.id,"name":call.name,"input":safe_tool_call_input(&call.arguments)}));
    }
    let source = body.get("usage").unwrap_or(&Value::Null);
    let prompt = source
        .get("prompt_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached = source
        .pointer("/prompt_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(prompt);
    let raw_id = body.get("id").and_then(Value::as_str).unwrap_or_default();
    let id = raw_id
        .strip_prefix("chatcmpl-")
        .filter(|id| !id.is_empty() && *id != "chat")
        .unwrap_or("msg_unknown");
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
        .unwrap_or("claude-3-5-sonnet");
    let tool_used = content.iter().any(|block| block["type"] == "tool_use");
    let mut result = json!({"id":id,"type":"message","role":"assistant","model":model,"content":content,"stop_reason":match choice.get("finish_reason").and_then(Value::as_str).unwrap_or("stop"){"length"=>"max_tokens","tool_calls"=>"tool_use","content_filter"=>"refusal","stop" if tool_used=>"tool_use",_=>"end_turn"},"stop_sequence":null,"usage":{"input_tokens":prompt.saturating_sub(cached),"output_tokens":source.get("completion_tokens").and_then(Value::as_u64).unwrap_or(0)}});
    if cached > 0 {
        result["usage"]["cache_read_input_tokens"] = json!(cached);
    }
    if let Some(created) = source
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .or_else(|| crate::claude::response_usage::cache_creation_tokens(source))
    {
        result["usage"]["cache_creation_input_tokens"] = json!(created);
    }
    seed.stamp_wire_usage(
        &crate::claude::usage::parse_openai_usage(source),
        &mut result["usage"],
    );
    result
}

/// Translates a Claude Messages response JSON into OpenAI Chat Completions JSON.
pub fn translate_claude_response_to_openai(body: &Value) -> Value {
    let Some(blocks) = body.get("content").and_then(Value::as_array) else {
        return json!({"error":"missing Claude content"});
    };
    let (mut text, mut reasoning, mut calls) = (String::new(), String::new(), Vec::new());
    let mut structured_unwrapped = false;
    for block in blocks {
        match block.get("type").and_then(Value::as_str).unwrap_or("") {
            "text" => text.push_str(block.get("text").and_then(Value::as_str).unwrap_or("")),
            "thinking" => {
                reasoning.push_str(block.get("thinking").and_then(Value::as_str).unwrap_or(""))
            }
            "tool_use" => {
                let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                let input = block.get("input").cloned().unwrap_or(json!({}));
                if name == STRUCTURED_OUTPUT_TOOL {
                    text.push_str(&input.to_string());
                    structured_unwrapped = true;
                } else if !name.is_empty() {
                    calls.push(json!({"id":block.get("id").and_then(Value::as_str).unwrap_or(""),"type":"function","function":{"name":name,"arguments":input.to_string()}}));
                }
            }
            _ => {}
        }
    }
    let source = body.get("usage").unwrap_or(&Value::Null);
    let cache_read = source
        .get("cache_read_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_creation = source
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .or_else(|| crate::claude::response_usage::cache_creation_tokens(source))
        .unwrap_or_default();
    let cached = cache_read.saturating_add(cache_creation);
    let prompt = source
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .saturating_add(cached);
    let completion = source
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mut usage = json!({"prompt_tokens":prompt,"completion_tokens":completion,"total_tokens":prompt.saturating_add(completion)});
    if cache_read > 0 {
        usage["prompt_tokens_details"] = json!({"cached_tokens":cache_read});
    }
    if cache_creation > 0 {
        usage["cache_creation_input_tokens"] = json!(cache_creation);
    }
    let mut message =
        json!({"role":"assistant","content":if text.is_empty(){Value::Null}else{json!(text)}});
    if !reasoning.is_empty() {
        message["reasoning_content"] = json!(reasoning);
    }
    if !calls.is_empty() {
        message["tool_calls"] = json!(calls);
    }
    let finish_reason = match body
        .get("stop_reason")
        .and_then(Value::as_str)
        .unwrap_or("end_turn")
    {
        "max_tokens" => "length",
        "tool_use" if !structured_unwrapped => "tool_calls",
        "refusal" => "content_filter",
        _ => "stop",
    };
    json!({"id":format!("chatcmpl-{}",body.get("id").and_then(Value::as_str).unwrap_or("unknown")),"object":"chat.completion","model":body.get("model").and_then(Value::as_str).unwrap_or("unknown"),"choices":[{"index":0,"message":message,"finish_reason":finish_reason}],"usage":usage})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn converts_chat_tool_and_cache_usage() {
        let input = json!({"id":"chatcmpl-abc","model":"m","choices":[{"message":{"content":"ok","tool_calls":[{"id":"c1","function":{"name":"read","arguments":"{\"path\":\"x\"}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":20,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":7}}});
        let out = translate_openai_response_to_claude(&input);
        assert_eq!(out["id"], "abc");
        assert_eq!(out["content"][1]["input"]["file_path"], "x");
        assert_eq!(out["usage"]["input_tokens"], 13);
        assert_eq!(out["usage"]["cache_read_input_tokens"], 7);
        assert_eq!(out["stop_reason"], "tool_use");
    }
    #[test]
    fn translates_claude_response_usage() {
        let input = json!({"id":"msg_1","model":"claude","content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"ok"},{"type":"tool_use","id":"c1","name":"read","input":{"path":"x"}}],"stop_reason":"tool_use","usage":{"input_tokens":10,"cache_read_input_tokens":2,"output_tokens":4}});
        let out = translate_claude_response_to_openai(&input);
        assert_eq!(out["usage"]["prompt_tokens"], 12);
        assert_eq!(out["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(
            out["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
            "read"
        );
    }
    #[test]
    fn handles_mistral_parts_structured_output_refusal_and_nested_cache_usage() {
        let openai = json!({"id":"chatcmpl-x","choices":[{"message":{"content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"answer"}],"tool_calls":[{"id":"c","function":{"name":"proxy_read","arguments":"{}"}}]},"finish_reason":"content_filter"}],"usage":{"prompt_tokens":11,"completion_tokens":2,"cache_creation":{"ephemeral_5m_input_tokens":3}}});
        let claude = translate_openai_response_to_claude(&openai);
        assert_eq!(claude["content"][0]["thinking"], "hmm");
        assert_eq!(claude["content"][1]["text"], "answer");
        assert_eq!(claude["content"][2]["name"], "read");
        assert_eq!(claude["usage"]["cache_creation_input_tokens"], 3);
        assert_eq!(claude["stop_reason"], "refusal");

        let structured = json!({"id":"m","content":[{"type":"tool_use","id":"t","name":"busbar_structured_output","input":{"ok":true}}],"stop_reason":"tool_use","usage":{"input_tokens":1}});
        let openai = translate_claude_response_to_openai(&structured);
        assert_eq!(openai["choices"][0]["finish_reason"], "stop");
        assert_eq!(openai["choices"][0]["message"]["content"], "{\"ok\":true}");
    }
}
