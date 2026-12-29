use base64::{Engine, engine::general_purpose::STANDARD};
use busbar_core::Error;
use serde_json::{Value, json};

/// Converts Gemini generateContent input into OpenAI Chat request JSON.
pub fn gemini_client_to_chat_request(
    body: &Value,
    model: &str,
    stream: bool,
) -> busbar_core::Result<Value> {
    let mut messages = Vec::new();
    if let Some(system) = body.get("systemInstruction") {
        let text = system
            .pointer("/parts")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect::<String>()
            })
            .unwrap_or_default();
        if !text.trim().is_empty() {
            messages.push(json!({"role":"system","content":text}));
        }
    }
    if let Some(contents) = body.get("contents").and_then(Value::as_array) {
        for content in contents {
            messages.extend(convert_content(content)?);
        }
    }
    let mut out = json!({"model":model,"stream":stream,"messages":messages});
    if let Some(cfg) = body.get("generationConfig") {
        for (src, dst) in [
            ("maxOutputTokens", "max_tokens"),
            ("temperature", "temperature"),
            ("topP", "top_p"),
            ("stopSequences", "stop"),
        ] {
            if let Some(value) = cfg.get(src) {
                out[dst] = value.clone();
            }
        }
    }
    let tools=body.get("tools").and_then(Value::as_array).into_iter().flatten().flat_map(|t|t.get("functionDeclarations").and_then(Value::as_array).into_iter().flatten()).map(|decl|{
        json!({"type":"function","function":{"name":decl.get("name").cloned().unwrap_or(Value::Null),"description":decl.get("description").cloned().unwrap_or(json!("")),"parameters":decl.get("parameters").cloned().unwrap_or(json!({"type":"object","properties":{}}))}})
    }).collect::<Vec<_>>();
    if !tools.is_empty() {
        out["tools"] = json!(tools);
    }
    Ok(out)
}

fn convert_content(content: &Value) -> busbar_core::Result<Vec<Value>> {
    let parts = content
        .get("parts")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if parts.is_empty() {
        return Ok(Vec::new());
    }
    let role = if content
        .get("role")
        .and_then(Value::as_str)
        .is_none_or(|r| r.is_empty() || r == "user")
    {
        "user"
    } else {
        "assistant"
    };
    let mut text = Vec::<String>::new();
    let mut blocks = Vec::new();
    let mut calls = Vec::new();
    let mut results = Vec::new();
    let mut reasoning = Vec::new();
    let flush = |text: &mut Vec<String>, blocks: &mut Vec<Value>| {
        if !text.is_empty() {
            blocks.push(json!({"type":"text","text":text.join("\n")}));
            text.clear();
        }
    };
    for part in parts {
        if part.get("thought").and_then(Value::as_bool) == Some(true) {
            if let Some(t) = part
                .get("text")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
            {
                reasoning.push(t.to_owned());
            }
            continue;
        }
        if let Some(t) = part.get("text").and_then(Value::as_str) {
            text.push(t.to_owned());
            continue;
        }
        if let Some(data) = part.get("inlineData") {
            let mime = data.get("mimeType").and_then(Value::as_str).unwrap_or("");
            let normalized_mime = mime
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let encoded = data.get("data").and_then(Value::as_str).unwrap_or("");
            if normalized_mime.starts_with("image/") {
                flush(&mut text, &mut blocks);
                blocks.push(json!({"type":"image_url","image_url":{"url":format!("data:{mime};base64,{encoded}")}}));
                continue;
            }
            if normalized_mime.starts_with("text/")
                || normalized_mime == "application/json"
                || normalized_mime.ends_with("+json")
            {
                let bytes = STANDARD.decode(encoded).map_err(|e| {
                    Error::bad_request(format!("gemini client: invalid inline text data: {e}"))
                })?;
                if bytes.len() > 1_048_576 {
                    return Err(Error::bad_request(
                        "gemini client: inline text data exceeds 1048576 bytes",
                    ));
                }
                let decoded = String::from_utf8(bytes).map_err(|_| {
                    Error::bad_request("gemini client: invalid inline text data: not valid UTF-8")
                })?;
                text.push(decoded);
                continue;
            }
            return Err(Error::bad_request(format!(
                "gemini client: unsupported inline data media type {mime:?}"
            )));
        }
        if let Some(call) = part.get("functionCall") {
            let name = call.get("name").and_then(Value::as_str).unwrap_or("");
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("call_{name}"));
            calls.push(json!({"id":id,"type":"function","function":{"name":name,"arguments":call.get("args").cloned().unwrap_or(json!({})).to_string()}}));
            continue;
        }
        if let Some(resp) = part.get("functionResponse") {
            let name = resp.get("name").and_then(Value::as_str).unwrap_or("");
            let id = resp
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("call_{name}"));
            let result = resp
                .get("response")
                .and_then(|r| r.get("result"))
                .filter(|v| {
                    !v.is_null() && *v != &json!(false) && *v != &json!("") && *v != &json!(0)
                });
            let body = result.unwrap_or_else(|| resp.get("response").unwrap_or(&Value::Null));
            results.push(json!({"role":"tool","tool_call_id":id,"content":if body.is_null(){"{}".to_owned()}else{body.to_string()}}));
        }
    }
    flush(&mut text, &mut blocks);
    let mut message = None;
    if !calls.is_empty() {
        let mut m = json!({"role":"assistant","tool_calls":calls});
        write_blocks(&mut m, &blocks);
        message = Some(m);
    } else if !blocks.is_empty() || !reasoning.is_empty() {
        let mut m = json!({"role":role});
        write_blocks(&mut m, &blocks);
        if m.get("content").is_none() {
            m["content"] = json!("");
        }
        if !reasoning.is_empty() {
            m["reasoning_content"] = json!(reasoning.join("\n"));
        }
        message = Some(m);
    } else if results.is_empty() {
        message = Some(json!({"role":role,"content":""}));
    }
    if !results.is_empty() {
        let mut out = results;
        if let Some(m) = message {
            out.push(m);
        }
        return Ok(out);
    }
    Ok(message.into_iter().collect())
}
fn write_blocks(message: &mut Value, blocks: &[Value]) {
    if blocks.len() == 1 && blocks[0].get("type") == Some(&json!("text")) {
        message["content"] = blocks[0]["text"].clone();
    } else if !blocks.is_empty() {
        message["content"] = json!(blocks);
    }
}

/// Converts OpenAI Chat response JSON into Gemini GenerateContentResponse.
pub fn chat_response_to_gemini(body: &Value, model: &str) -> Value {
    let choice = body.pointer("/choices/0");
    let message = choice.and_then(|c| c.get("message"));
    let mut parts = Vec::new();
    if let Some(reason) = message
        .and_then(|m| m.get("reasoning_content"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        parts.push(json!({"text":reason,"thought":true}));
    }
    if let Some(text) = message
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        parts.push(json!({"text":text}));
    }
    if let Some(calls) = message
        .and_then(|m| m.get("tool_calls"))
        .and_then(Value::as_array)
    {
        for tc in calls {
            let args = tc
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .unwrap_or(json!({}));
            parts.push(json!({"functionCall":{"id":tc.get("id").cloned().unwrap_or(Value::Null),"name":tc.pointer("/function/name").cloned().unwrap_or(Value::Null),"args":args}}));
        }
    }
    if parts.is_empty() {
        parts.push(json!({"text":""}));
    }
    let finish = match choice
        .and_then(|c| c.get("finish_reason"))
        .and_then(Value::as_str)
        .unwrap_or("")
    {
        "length" => "MAX_TOKENS",
        "content_filter" => "SAFETY",
        _ => "STOP",
    };
    let candidate =
        json!({"content":{"role":"model","parts":parts},"index":0,"finishReason":finish});
    let mut out = json!({"candidates":[candidate]});
    if !model.is_empty() {
        out["modelVersion"] = json!(model);
    }
    if body
        .pointer("/usage/total_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        > 0
    {
        let usage = body.get("usage").unwrap();
        let mut u = json!({"promptTokenCount":usage.get("prompt_tokens").cloned().unwrap_or(json!(0)),"candidatesTokenCount":usage.get("completion_tokens").cloned().unwrap_or(json!(0)),"totalTokenCount":usage["total_tokens"]});
        if let Some(cached) = usage.pointer("/prompt_tokens_details/cached_tokens") {
            u["cachedContentTokenCount"] = cached.clone();
        }
        out["usageMetadata"] = u;
    }
    out
}

/// Converts one OpenAI Chat SSE payload to a Gemini stream chunk; `None` means no output.
pub fn chat_chunk_to_gemini(chunk: &Value, model: &str) -> Option<Value> {
    ChatStreamToGemini::default().chunk(chunk, model)
}

/// One streamed chat answer on its way to a Gemini client. OpenAI sends a tool call in pieces and
/// Gemini knows only whole ones, so they are kept until the answer ends.
#[derive(Default)]
pub struct ChatStreamToGemini {
    calls: std::collections::BTreeMap<u64, StreamedCall>,
}

#[derive(Default)]
struct StreamedCall {
    id: String,
    name: String,
    arguments: String,
}

impl ChatStreamToGemini {
    /// `None` for a chunk a Gemini client has no use for.
    pub fn chunk(&mut self, chunk: &Value, model: &str) -> Option<Value> {
        let choice = chunk.pointer("/choices/0")?;
        let calls = choice.pointer("/delta/tool_calls").and_then(Value::as_array);
        for (position, call) in calls.into_iter().flatten().enumerate() {
            let index = call.get("index").and_then(Value::as_u64).unwrap_or(position as u64);
            let kept = self.calls.entry(index).or_default();
            let text = |path: &str| call.pointer(path).and_then(Value::as_str).unwrap_or("");
            if kept.id.is_empty() {
                kept.id.push_str(text("/id"));
            }
            if kept.name.is_empty() {
                kept.name.push_str(text("/function/name"));
            }
            kept.arguments.push_str(text("/function/arguments"));
        }
        let ends = choice.get("finish_reason").and_then(Value::as_str).is_some_and(|reason| !reason.is_empty());
        let calls = if ends { self.take_calls() } else { Vec::new() };
        frame(chunk, choice, calls, model)
    }

    /// The calls of a stream that ended without a finish reason.
    pub fn finish(&mut self, model: &str) -> Option<Value> {
        let calls = self.take_calls();
        if calls.is_empty() {
            return None;
        }
        frame(&Value::Null, &json!({"finish_reason": "tool_calls"}), calls, model)
    }

    fn take_calls(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.calls)
            .into_values()
            .map(|call| {
                let args = serde_json::from_str::<Value>(&call.arguments).unwrap_or(json!({}));
                let id = if call.id.is_empty() { Value::Null } else { json!(call.id) };
                json!({"functionCall":{"id":id,"name":call.name,"args":args}})
            })
            .collect()
    }
}

fn frame(chunk: &Value, choice: &Value, calls: Vec<Value>, model: &str) -> Option<Value> {
    let delta = choice.get("delta");
    let mut parts = Vec::new();
    if let Some(t) = delta
        .and_then(|d| d.get("reasoning_content"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        parts.push(json!({"text":t,"thought":true}));
    }
    if let Some(t) = delta
        .and_then(|d| d.get("content"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        parts.push(json!({"text":t}));
    }
    parts.extend(calls);
    let finish = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("");
    if parts.is_empty() && finish.is_empty() {
        return None;
    }
    if parts.is_empty() {
        parts.push(json!({"text":""}));
    }
    let mut candidate = json!({"content":{"role":"model","parts":parts},"index":0});
    if !finish.is_empty() {
        candidate["finishReason"] = json!(match finish {
            "length" => "MAX_TOKENS",
            "content_filter" => "SAFETY",
            _ => "STOP",
        });
    }
    let mut out = json!({"candidates":[candidate]});
    if !model.is_empty() {
        out["modelVersion"] = json!(model);
    }
    if !finish.is_empty()
        && chunk
            .pointer("/usage/total_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 0
    {
        let usage = &chunk["usage"];
        let mut metadata = json!({"promptTokenCount":usage.get("prompt_tokens").cloned().unwrap_or(json!(0)),"candidatesTokenCount":usage.get("completion_tokens").cloned().unwrap_or(json!(0)),"totalTokenCount":usage["total_tokens"]});
        if let Some(details) = usage.get("prompt_tokens_details").filter(|v| !v.is_null()) {
            metadata["cachedContentTokenCount"] =
                details.get("cached_tokens").cloned().unwrap_or(json!(0));
        }
        out["usageMetadata"] = metadata;
    }
    Some(out)
}
