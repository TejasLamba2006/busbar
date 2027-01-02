use crate::{
    StreamTranslator,
    claude::{
        response_usage::{accumulate_claude_stream_usage, claude_output_usage, openai_usage},
        sanitize::sanitize_tool_id,
        structured::STRUCTURED_OUTPUT_TOOL,
    },
    shared::{
        dsml::{dsml_stream_split, extract_dsml_tool_calls},
        sanitize::{OwnSchemaTools, sanitize_declared_tool_args},
    },
};
use busbar_core::{Usage, sse::SseEvent};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Converts OpenAI Chat SSE events to Claude Messages SSE events.
#[derive(Debug, Default)]
pub struct OpenAiToClaudeStream {
    message_started: bool,
    terminal: bool,
    blocks_flushed: bool,
    /// A `tool_use` block reached the client.
    tool_used: bool,
    text_index: Option<u64>,
    thinking_index: Option<u64>,
    next_index: u64,
    tool_indices: BTreeMap<u64, (u64, String, String)>,
    tool_args: BTreeMap<u64, String>,
    dsml_buffer: String,
    dsml_mode: bool,
    finish_reason: String,
    usage: Option<Usage>,
    prompt_estimate: u64,
    pricing: super::cost::PricingSeed,
    own_tools: OwnSchemaTools,
    id: String,
    model: String,
    /// Tail of a JSON payload an upstream split across SSE events.
    pending: String,
}

/// Bounds one buffered fragment so an endless stream cannot grow it without limit.
const MAX_PENDING_JSON: usize = 1 << 20;

impl OpenAiToClaudeStream {
    /// True while a truncated JSON payload waits for its continuation event.
    pub fn has_pending_fragment(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Like [`StreamTranslator::feed`] but reports a payload that is malformed
    /// rather than merely truncated. A truncated payload is held and rejoined
    /// with the next event (opencode free tier splits one object across events).
    pub fn try_feed(&mut self, ev: SseEvent) -> Result<Vec<SseEvent>, serde_json::Error> {
        if ev.is_done() {
            self.pending.clear();
            return Ok(self.feed_chunk(None));
        }
        let data = if self.pending.is_empty() {
            ev.data
        } else {
            std::mem::take(&mut self.pending) + &ev.data
        };
        match serde_json::from_str::<Value>(&data) {
            Ok(chunk) => Ok(self.feed_chunk(Some(chunk))),
            Err(error) if error.is_eof() && data.len() < MAX_PENDING_JSON => {
                self.pending = data;
                Ok(Vec::new())
            }
            Err(error) => Err(error),
        }
    }
    /// Creates an isolated stream translator.
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds fallback prompt usage when upstream omits its usage trailer.
    pub fn with_prompt_estimate(mut self, tokens: u64) -> Self {
        self.prompt_estimate = tokens;
        self
    }

    /// Prices the terminal usage with the request's `(provider, model)` pair.
    pub fn with_pricing(mut self, seed: super::cost::PricingSeed) -> Self {
        self.pricing = seed;
        self
    }

    /// Leaves the arguments of the tools the client declared with its own schema as sent.
    pub fn with_own_schema_tools(mut self, own_tools: OwnSchemaTools) -> Self {
        self.own_tools = own_tools;
        self
    }

    fn start(&mut self, out: &mut Vec<SseEvent>, id: &str, model: &str) {
        if self.message_started {
            return;
        }
        self.message_started = true;
        self.id = id
            .strip_prefix("chatcmpl-")
            .filter(|id| !id.is_empty() && *id != "chat")
            .map_or_else(
                || format!("msg_{}", busbar_core::time::now_unix()),
                str::to_owned,
            );
        self.model = if model.is_empty() {
            "claude-3-5-sonnet"
        } else {
            model
        }
        .to_owned();
        out.push(event(json!({"type":"message_start","message":{"id":self.id,"type":"message","role":"assistant","model":self.model,"content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":0,"output_tokens":0}}})));
    }

    fn text(&mut self, out: &mut Vec<SseEvent>, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(index) = self.thinking_index.take() {
            out.push(event(json!({"type":"content_block_stop","index":index})));
        }
        let index = *self.text_index.get_or_insert_with(|| { let n=self.next_index; self.next_index+=1; out.push(event(json!({"type":"content_block_start","index":n,"content_block":{"type":"text","text":""}}))); n });
        out.push(event(json!({"type":"content_block_delta","index":index,"delta":{"type":"text_delta","text":text}})));
    }

    fn stop_text(&mut self, out: &mut Vec<SseEvent>) {
        if let Some(index) = self.text_index.take() {
            out.push(event(json!({"type":"content_block_stop","index":index})));
        }
    }

    fn stop_blocks(&mut self, out: &mut Vec<SseEvent>) {
        self.stop_text(out);
        if let Some(index) = self.thinking_index.take() {
            out.push(event(json!({"type":"content_block_stop","index":index})));
        }
    }

    fn flush_blocks(&mut self, out: &mut Vec<SseEvent>) {
        if self.blocks_flushed {
            return;
        }
        self.blocks_flushed = true;
        let (prose, calls) = extract_dsml_tool_calls(&std::mem::take(&mut self.dsml_buffer), &[]);
        self.dsml_mode = false;
        if !prose.is_empty() {
            self.text(out, &prose);
            self.stop_blocks(out);
        }
        for call in calls {
            self.tool_used = true;
            let index = self.next_index;
            self.next_index += 1;
            let id = if call.id.is_empty() {
                format!("dsml-{index}")
            } else {
                call.id
            };
            out.push(event(json!({"type":"content_block_start","index":index,"content_block":{"type":"tool_use","id":id,"name":call.name,"input":{}}})));
            out.push(event(json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":call.arguments}})));
            out.push(event(json!({"type":"content_block_stop","index":index})));
        }
        self.stop_blocks(out);
        for (idx, (block, _id, name)) in &self.tool_indices {
            let args = self.tool_args.get(idx).map(String::as_str).unwrap_or("");
            let args = if args.is_empty() {
                "{}".to_owned()
            } else {
                sanitize_declared_tool_args(name, args, &self.own_tools)
            };
            out.push(event(json!({"type":"content_block_delta","index":block,"delta":{"type":"input_json_delta","partial_json":args}})));
            out.push(event(json!({"type":"content_block_stop","index":block})));
        }
    }

    fn emit_terminal(&mut self, out: &mut Vec<SseEvent>) {
        if self.terminal {
            return;
        }
        self.terminal = true;
        self.flush_blocks(out);
        let stop = match self.finish_reason.as_str() {
            "length" => "max_tokens",
            "tool_calls" => "tool_use",
            "content_filter" => "refusal",
            // Many OpenAI-compatible servers end a tool-calling turn with `stop`; a Claude
            // client trusts the reason and would never run the tool.
            "stop" if self.tool_used => "tool_use",
            _ => "end_turn",
        };
        let input = self
            .usage
            .map(|usage| {
                usage
                    .prompt_tokens
                    .saturating_sub(usage.cached_tokens)
                    .saturating_sub(usage.cache_creation_tokens)
            })
            .filter(|input| *input > 0)
            .unwrap_or(self.prompt_estimate);
        let output = self.usage.map(|usage| usage.completion_tokens).unwrap_or(0);
        let mut usage = json!({"input_tokens":input,"output_tokens":output});
        let pricing_usage = self.usage.unwrap_or(Usage {
            prompt_tokens: input,
            completion_tokens: output,
            ..Default::default()
        });
        if let Some(upstream) = self.usage {
            if upstream.cached_tokens > 0 {
                usage["cache_read_input_tokens"] = json!(upstream.cached_tokens);
            }
            if upstream.cache_creation_tokens > 0 {
                usage["cache_creation_input_tokens"] = json!(upstream.cache_creation_tokens);
            }
            self.pricing.stamp_wire_usage(&upstream, &mut usage);
        } else if self.prompt_estimate > 0 {
            self.pricing.stamp_wire_usage(&pricing_usage, &mut usage);
        }
        out.push(event(json!({"type":"message_delta","delta":{"stop_reason":stop,"stop_sequence":null},"usage":usage})));
        out.push(event(json!({"type":"message_stop"})));
    }
}

impl StreamTranslator for OpenAiToClaudeStream {
    fn feed(&mut self, ev: SseEvent) -> Vec<SseEvent> {
        self.try_feed(ev).unwrap_or_default()
    }
    fn finish(&mut self) -> Vec<SseEvent> {
        let mut out = Vec::new();
        if self.terminal {
            return out;
        }
        if !self.dsml_buffer.is_empty() && !self.dsml_mode {
            let tail = self.dsml_buffer.clone();
            self.text(&mut out, &tail);
            self.dsml_buffer.clear();
        }
        self.flush_blocks(&mut out);
        self.emit_terminal(&mut out);
        out
    }
    fn usage(&self) -> Option<Usage> {
        self.usage
    }
}

impl OpenAiToClaudeStream {
    /// Translates one parsed chunk; `None` is the `[DONE]` sentinel.
    fn feed_chunk(&mut self, chunk: Option<Value>) -> Vec<SseEvent> {
        let mut out = Vec::new();
        if self.terminal {
            return out;
        }
        let Some(chunk) = chunk else {
            if !self.dsml_buffer.is_empty() && !self.dsml_mode {
                let tail = self.dsml_buffer.clone();
                self.text(&mut out, &tail);
                self.dsml_buffer.clear();
            }
            self.flush_blocks(&mut out);
            self.emit_terminal(&mut out);
            return out;
        };
        let raw_usage = chunk.get("usage").filter(|usage| !usage.is_null());
        if chunk.pointer("/choices/0").is_none() && raw_usage.is_none() {
            return out;
        }
        if !self.message_started && chunk.pointer("/choices/0").is_none() {
            return out;
        }
        self.start(
            &mut out,
            chunk.get("id").and_then(Value::as_str).unwrap_or("unknown"),
            chunk.get("model").and_then(Value::as_str).unwrap_or(""),
        );
        if let Some(raw_usage) = raw_usage {
            self.usage = Some(openai_usage(raw_usage));
        }
        if !self.finish_reason.is_empty() {
            if self.usage.is_some() {
                self.emit_terminal(&mut out);
            }
            return out;
        }
        let Some(choice) = chunk.pointer("/choices/0") else {
            return out;
        };
        let delta = choice.get("delta").unwrap_or(&Value::Null);
        let thinking = Some(crate::shared::response_content::extract_reasoning_text(
            delta,
        ))
        .filter(|text| !text.is_empty())
        .or_else(|| delta_content_parts(delta).map(|(_, thinking)| thinking))
        .unwrap_or_default();
        if !thinking.is_empty() {
            self.stop_text(&mut out);
            let index=*self.thinking_index.get_or_insert_with(||{let n=self.next_index;self.next_index+=1;out.push(event(json!({"type":"content_block_start","index":n,"content_block":{"type":"thinking","thinking":""}})));n});
            out.push(event(json!({"type":"content_block_delta","index":index,"delta":{"type":"thinking_delta","thinking":thinking}})));
        }
        let parts = delta_content_parts(delta);
        if thinking.is_empty()
            && let Some((_, content_thinking)) = parts.as_ref()
            && !content_thinking.is_empty()
        {
            self.stop_text(&mut out);
            let index = *self.thinking_index.get_or_insert_with(|| { let n=self.next_index; self.next_index+=1; out.push(event(json!({"type":"content_block_start","index":n,"content_block":{"type":"thinking","thinking":""}}))); n });
            out.push(event(json!({"type":"content_block_delta","index":index,"delta":{"type":"thinking_delta","thinking":content_thinking}})));
        }
        let content = parts.map(|(text, _)| text).unwrap_or_else(|| {
            delta
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned()
        });
        if !content.is_empty() {
            if self.dsml_mode {
                self.dsml_buffer.push_str(&content)
            } else {
                let combined = format!("{}{}", self.dsml_buffer, content);
                if let Some((at, _)) = crate::shared::dsml::find_dsml_open(&combined) {
                    let (prose, tail) = combined.split_at(at);
                    self.text(&mut out, prose);
                    self.dsml_buffer = tail.to_owned();
                    self.dsml_mode = true;
                    self.stop_blocks(&mut out)
                } else {
                    let (safe, hold) = dsml_stream_split(&combined);
                    self.text(&mut out, safe);
                    self.dsml_buffer = hold.to_owned();
                }
            }
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let idx = call.get("index").and_then(Value::as_u64).unwrap_or(0);
                let function = call.get("function").unwrap_or(&Value::Null);
                if let Some(raw_name) = function
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    && !self.tool_indices.contains_key(&idx)
                {
                    let name = crate::gemini::antigravity::uncloak_tool_name(raw_name, None);
                    self.stop_blocks(&mut out);
                    let block = self.next_index;
                    self.next_index += 1;
                    // Older llama.cpp and new-api stream no id at all; unique across turns,
                    // because the id returns in the conversation history.
                    let id = match call.get("id").and_then(Value::as_str) {
                        Some(id) if !id.is_empty() => crate::claude::sanitize::sanitize_tool_id(id),
                        _ => format!("call_{}", uuid::Uuid::new_v4().simple()),
                    };
                    self.tool_used = true;
                    self.tool_indices
                        .insert(idx, (block, id.clone(), name.clone()));
                    out.push(event(json!({"type":"content_block_start","index":block,"content_block":{"type":"tool_use","id":id,"name":name,"input":{}}})));
                }
                if let Some(args) = function.get("arguments").and_then(Value::as_str) {
                    self.tool_args.entry(idx).or_default().push_str(args);
                }
            }
        }
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish_reason = reason.to_owned();
            self.flush_blocks(&mut out);
            if self.usage.is_some() {
                self.emit_terminal(&mut out);
            }
        }
        out
    }
}

/// Converts Claude Messages SSE events to OpenAI Chat SSE events.
#[derive(Debug, Default)]
pub struct ClaudeToOpenAiStream {
    message_id: String,
    model: String,
    created: i64,
    role_sent: bool,
    finish_sent: bool,
    done_sent: bool,
    next_tool: u64,
    tools: BTreeMap<u64, (u64, String, String, bool)>,
    structured_text_blocks: BTreeMap<u64, bool>,
    has_structured_text: bool,
    usage: Option<Usage>,
}
impl ClaudeToOpenAiStream {
    /// Creates isolated stream translator.
    pub fn new() -> Self {
        Self::default()
    }
}
impl StreamTranslator for ClaudeToOpenAiStream {
    fn feed(&mut self, ev: SseEvent) -> Vec<SseEvent> {
        let mut out = Vec::new();
        if self.done_sent {
            return out;
        }
        if ev.is_done() {
            if !self.finish_sent {
                self.finish_sent = true;
                self.done_sent = true;
                out.push(SseEvent::data("[DONE]"));
            }
            return out;
        }
        let Ok(raw) = serde_json::from_str::<Value>(&ev.data) else {
            return out;
        };
        if self.created == 0 {
            self.created = busbar_core::time::now_unix();
        }
        let typ = raw
            .get("type")
            .and_then(Value::as_str)
            .or(ev.event.as_deref())
            .unwrap_or("");
        if self.finish_sent && typ != "message_stop" {
            return out;
        }
        // Read before the first chunk is built, so that it carries the same id and model as the rest.
        if typ == "message_start" {
            let msg = raw.get("message").unwrap_or(&Value::Null);
            self.message_id = msg.get("id").and_then(Value::as_str).unwrap_or("message").to_owned();
            self.model = msg.get("model").and_then(Value::as_str).unwrap_or("unknown").to_owned();
        }
        // `message_start` carries the input and cache counts, `message_delta` the output count.
        if matches!(typ, "message_start" | "message_delta") {
            self.usage = accumulate_claude_stream_usage(self.usage, ev.data.as_bytes());
        }
        let id = format!("chatcmpl-{}", self.message_id);
        let model = if self.model.is_empty() {
            "unknown".to_owned()
        } else {
            self.model.clone()
        };
        let mut push = |delta: Value, finish: Option<&str>, usage: Option<Value>| {
            let mut chunk = json!({"id":id,"object":"chat.completion.chunk","created":self.created,"model":model,"choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
            if let Some(usage) = usage {
                chunk["usage"] = usage;
            }
            out.push(SseEvent::data(chunk.to_string()));
        };
        match typ {
            "message_start" => {
                if !self.role_sent {
                    self.role_sent = true;
                    push(json!({"role":"assistant"}), None, None);
                }
            }
            "content_block_start" => {
                let index = raw.get("index").and_then(Value::as_u64).unwrap_or(0);
                let block = raw.get("content_block").unwrap_or(&Value::Null);
                if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                    let tool = self.next_tool;
                    self.next_tool += 1;
                    let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                    if name == STRUCTURED_OUTPUT_TOOL {
                        self.structured_text_blocks.insert(index, true);
                        self.has_structured_text = true;
                        push(json!({"content":""}), None, None);
                    } else {
                        let name = crate::gemini::antigravity::uncloak_tool_name(name, None);
                        let id =
                            sanitize_tool_id(block.get("id").and_then(Value::as_str).unwrap_or(""));
                        self.tools
                            .insert(index, (tool, id.clone(), name.clone(), false));
                        push(
                            json!({"tool_calls":[{"index":tool,"id":id,"type":"function","function":{"name":name,"arguments":""}}]}),
                            None,
                            None,
                        );
                    }
                }
            }
            "content_block_delta" => {
                let index = raw.get("index").and_then(Value::as_u64).unwrap_or(0);
                let delta = raw.get("delta").unwrap_or(&Value::Null);
                match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text_delta" => push(json!({"content":delta.get("text")}), None, None),
                    "thinking_delta" => push(
                        json!({"reasoning_content":delta.get("thinking")}),
                        None,
                        None,
                    ),
                    "input_json_delta" => {
                        if self.structured_text_blocks.contains_key(&index) {
                            push(json!({"content":delta.get("partial_json")}), None, None);
                        } else if let Some((tool, id, _, seen)) = self.tools.get_mut(&index) {
                            *seen = true;
                            push(
                                json!({"tool_calls":[{"index":tool,"id":id,"function":{"arguments":delta.get("partial_json")}}]}),
                                None,
                                None,
                            );
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let index = raw.get("index").and_then(Value::as_u64).unwrap_or(0);
                self.structured_text_blocks.remove(&index);
                if let Some((tool, id, _, seen)) = self.tools.get_mut(&index)
                    && !*seen
                {
                    *seen = true;
                    push(
                        json!({"tool_calls":[{"index":tool,"id":id,"function":{"arguments":"{}"}}]}),
                        None,
                        None,
                    );
                }
            }
            "message_delta" => {
                let reason = match raw
                    .pointer("/delta/stop_reason")
                    .and_then(Value::as_str)
                    .unwrap_or("end_turn")
                {
                    "max_tokens" => "length",
                    "tool_use" if !self.has_structured_text => "tool_calls",
                    "refusal" => "content_filter",
                    _ => "stop",
                };
                self.finish_sent = true;
                let terminal_usage = claude_output_usage(self.usage.unwrap_or_default());
                if let Some(explanation) = raw
                    .pointer("/delta/stop_details/explanation")
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                    && reason == "content_filter"
                {
                    push(json!({"content":explanation}), None, None);
                }
                push(json!({}), Some(reason), Some(terminal_usage));
            }
            "message_stop" => {
                if !self.finish_sent {
                    push(json!({}), Some("stop"), None);
                    self.finish_sent = true;
                }
                self.done_sent = true;
                out.push(SseEvent::data("[DONE]"));
            }
            _ => {}
        }
        out
    }
    fn finish(&mut self) -> Vec<SseEvent> {
        if self.finish_sent {
            return Vec::new();
        }
        self.finish_sent = true;
        vec![SseEvent::data(json!({"id":format!("chatcmpl-{}",self.message_id),"object":"chat.completion.chunk","created":0,"model":if self.model.is_empty(){"unknown"}else{&self.model},"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}).to_string()),SseEvent::data("[DONE]")]
    }
    fn usage(&self) -> Option<Usage> {
        self.usage
    }
}

fn delta_content_parts(delta: &Value) -> Option<(String, String)> {
    let parts = delta.get("content")?.as_array()?;
    let mut text = String::new();
    let mut thinking = String::new();
    for part in parts {
        match part.get("type").and_then(Value::as_str).unwrap_or("") {
            "text" => text.push_str(part.get("text").and_then(Value::as_str).unwrap_or("")),
            "thinking" => {
                if let Some(value) = part.get("thinking") {
                    thinking.push_str(&content_part_text(value));
                } else {
                    thinking.push_str(part.get("text").and_then(Value::as_str).unwrap_or(""));
                }
            }
            _ => {}
        }
    }
    Some((text, thinking))
}

fn content_part_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| match part {
                Value::String(text) => Some(text.as_str()),
                Value::Object(object) => object.get("text").and_then(Value::as_str),
                _ => None,
            })
            .collect(),
        _ => String::new(),
    }
}

fn event(data: Value) -> SseEvent {
    SseEvent::named(
        data.get("type")
            .and_then(Value::as_str)
            .unwrap_or("message"),
        data.to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(events: Vec<SseEvent>) -> String {
        events
            .into_iter()
            .map(|event| event.data)
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn openai_usage_after_finish_closes_once_with_estimate_fallback() {
        let mut stream = OpenAiToClaudeStream::new().with_prompt_estimate(1234);
        let start = stream.feed(SseEvent::data(r#"{"id":"chatcmpl-x","model":"m","choices":[{"delta":{"content":"answer"},"finish_reason":null}]}"#));
        assert!(payload(start).contains("content_block_delta"));
        let finish = stream.feed(SseEvent::data(
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        ));
        assert!(!payload(finish).contains("message_stop"));
        let usage = stream.feed(SseEvent::data(
            r#"{"choices":[],"usage":{"completion_tokens":4}}"#,
        ));
        let usage = payload(usage);
        assert!(usage.contains("\"input_tokens\":1234"));
        assert!(usage.contains("\"output_tokens\":4"));
        assert_eq!(usage.matches("message_stop").count(), 1);
        assert!(stream.feed(SseEvent::data("[DONE]")).is_empty());
    }

    #[test]
    fn a_null_usage_on_every_chunk_does_not_hide_the_real_one() {
        // OpenAI sends `usage: null` on each chunk when asked for usage, and the counts last.
        let mut stream = OpenAiToClaudeStream::new().with_prompt_estimate(1234);
        stream.feed(SseEvent::data(r#"{"id":"x","model":"m","choices":[{"delta":{"content":"answer"},"finish_reason":null}],"usage":null}"#));
        let finish = stream.feed(SseEvent::data(r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":null}"#));
        assert!(!payload(finish).contains("message_stop"));
        let last = payload(stream.feed(SseEvent::data(r#"{"choices":[],"usage":{"prompt_tokens":20,"completion_tokens":4}}"#)));
        assert!(last.contains("\"input_tokens\":20") && last.contains("\"output_tokens\":4"), "{last}");
        assert_eq!(last.matches("message_stop").count(), 1);
    }

    #[test]
    fn openai_mistral_parts_and_dsml_tool_calls_translate() {
        let mut stream = OpenAiToClaudeStream::new();
        let first = stream.feed(SseEvent::data(r#"{"id":"x","choices":[{"delta":{"content":[{"type":"thinking","thinking":"reason"},{"type":"text","text":"visible <|DSML| invoke name=\"read\"><|DSML|parameter name=\"path\">x</|DSML|parameter></|DSML|invoke>"}]},"finish_reason":"tool_calls"}]}"#));
        let output = payload(first);
        assert!(output.contains("thinking_delta"));
        assert!(output.contains("\"name\":\"read\""));
        assert!(output.contains("\"partial_json\":\"{\\\"path\\\":\\\"x\\\"}\""));
        assert!(!output.contains("<|DSML|"));
    }

    #[test]
    fn claude_stream_merges_start_and_delta_usage() {
        let mut stream = ClaudeToOpenAiStream::new();
        stream.feed(SseEvent::data(r#"{"type":"message_start","message":{"id":"m","model":"claude","usage":{"input_tokens":100,"cache_creation_input_tokens":20,"cache_read_input_tokens":500}}}"#));
        let terminal = payload(stream.feed(SseEvent::data(
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":25}}"#,
        )));
        assert!(terminal.contains("\"prompt_tokens\":620"), "{terminal}");
        assert!(terminal.contains("\"completion_tokens\":25"), "{terminal}");
        let usage = stream.usage().unwrap();
        assert_eq!((usage.prompt_tokens, usage.cached_tokens, usage.cache_creation_tokens), (620, 500, 20));
    }

    #[test]
    fn consecutive_reasoning_deltas_share_one_thinking_block() {
        let mut stream = OpenAiToClaudeStream::new();
        let mut events = stream.feed(SseEvent::data(r#"{"id":"x","choices":[{"delta":{"reasoning_content":"a"}}]}"#));
        events.extend(stream.feed(SseEvent::data(r#"{"choices":[{"delta":{"reasoning_content":"b"}}]}"#)));
        events.extend(stream.feed(SseEvent::data(r#"{"choices":[{"delta":{"content":[{"type":"thinking","thinking":"c"}]}}]}"#)));
        let output = payload(events);
        assert_eq!(output.matches("content_block_start").count(), 1, "{output}");
        assert_eq!(output.matches("thinking_delta").count(), 3, "{output}");
        assert!(!output.contains("content_block_stop"), "{output}");
    }

    #[test]
    fn cache_creation_tokens_are_not_counted_twice() {
        let mut stream = OpenAiToClaudeStream::new();
        let output = payload(stream.feed(SseEvent::data(r#"{"id":"x","choices":[{"delta":{"content":"a"},"finish_reason":"stop"}],"usage":{"prompt_tokens":620,"completion_tokens":2,"cache_creation_input_tokens":20,"prompt_tokens_details":{"cached_tokens":500}}}"#)));
        assert!(output.contains("\"input_tokens\":100"), "{output}");
    }

    #[test]
    fn claude_stream_maps_refusal_and_empty_tool_arguments() {
        let mut stream = ClaudeToOpenAiStream::new();
        stream.feed(SseEvent::data(
            r#"{"type":"message_start","message":{"id":"msg-x","model":"claude"}}"#,
        ));
        let tool = stream.feed(SseEvent::data(r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"tool/1","name":"proxy_read_ide","input":{}}}"#));
        assert!(payload(tool).contains("\"name\":\"read\""));
        let close = stream.feed(SseEvent::data(r#"{"type":"content_block_stop","index":0}"#));
        assert!(payload(close).contains("\"arguments\":\"{}\""));
        let terminal = stream.feed(SseEvent::data(r#"{"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{"explanation":"blocked"}},"usage":{"input_tokens":2,"output_tokens":0}}"#));
        let terminal = payload(terminal);
        assert!(terminal.contains("blocked"));
        assert!(terminal.contains("content_filter"));
        assert!(terminal.contains("\"prompt_tokens\":2"));
        assert_eq!(stream.feed(SseEvent::data("[DONE]")).len(), 0);
        assert_eq!(
            stream
                .feed(SseEvent::data(r#"{"type":"message_stop"}"#))
                .len(),
            1
        );
    }
}
