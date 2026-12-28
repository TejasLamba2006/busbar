//! Chat Completions SSE chunks to Responses lifecycle events.
use super::{
    markdown::hold_boundary,
    namespaces::ClientTools,
    state::{
        CompletedItems, ITEM_CUSTOM_TOOL_CALL, ITEM_FUNCTION_CALL, ITEM_MESSAGE, ITEM_REASONING,
    },
    toolcall::custom_input,
    usage::to_responses_usage,
};
use crate::StreamTranslator;
use busbar_core::{Usage, sse::SseEvent};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// Converts Chat Completions SSE frames into Responses API lifecycle events.
#[derive(Debug, Default)]
pub struct ResponsesTranslator {
    seq: u64,
    response_id: String,
    created: i64,
    started: bool,
    completed: bool,
    flush_reaches_us: bool,
    completion_pending: bool,
    open_text: HashSet<usize>,
    text: HashMap<usize, String>,
    pub(super) holds: HashMap<usize, String>,
    reasoning: String,
    reasoning_id: String,
    reasoning_index: usize,
    thinking: bool,
    /// Next free `output_index`: every output item of the response gets its own.
    next_output: usize,
    text_outputs: HashMap<usize, usize>,
    tool_outputs: HashMap<usize, usize>,
    tool_ids: HashMap<usize, String>,
    tool_names: HashMap<usize, String>,
    tool_args: HashMap<usize, String>,
    tool_added: HashSet<usize>,
    tool_done: HashSet<usize>,
    custom: HashSet<String>,
    namespaced: std::collections::BTreeMap<String, (String, String)>,
    output: CompletedItems,
    usage: Option<Value>,
    incomplete: Option<String>,
    finish_reason: String,
}
impl ResponsesTranslator {
    /// Create translator for one response stream.
    pub fn new(_model: impl Into<String>, flush_reaches_us: bool) -> Self {
        Self {
            created: chrono::Utc::now().timestamp(),
            flush_reaches_us,
            ..Self::default()
        }
    }
    /// True once `finish_reason` closed the answer but `response.completed` is still held back
    /// waiting for the usage trailer: a terminal event is owed to the client and the stream
    /// producer must flush it on a deadline rather than on the upstream's cooperation.
    pub fn completion_pending(&self) -> bool {
        self.completion_pending && !self.completed
    }
    /// Mark function names which carry freeform custom-tool input.
    pub fn set_custom_tool_names(&mut self, names: &[String]) {
        self.custom = names
            .iter()
            .map(|name| name.strip_prefix("functions.").unwrap_or(name).to_owned())
            .collect();
    }
    /// Replay calls as the client declared its tools: freeform input, and the tool's namespace.
    pub fn set_client_tools(&mut self, tools: &ClientTools) {
        self.set_custom_tool_names(&tools.custom);
        self.namespaced = tools.namespaced.clone();
    }
    /// Puts the tool's name, and the namespace it was declared in, on a call item.
    fn name_call(&self, item: &mut Value, wire: &str) {
        match self.namespaced.get(wire) {
            Some((namespace, name)) => {
                item["name"] = json!(name);
                item["namespace"] = json!(namespace);
            }
            None => item["name"] = json!(wire),
        }
    }
    fn emit(&mut self, out: &mut Vec<SseEvent>, name: &str, mut data: Value) {
        self.seq += 1;
        data["sequence_number"] = json!(self.seq);
        data["type"] = json!(name);
        let text = serde_json::to_string(&data).unwrap_or_else(|_| "{}".into());
        out.push(SseEvent::named(name, text));
    }
    fn start(&mut self, id: &str, out: &mut Vec<SseEvent>) {
        if self.started {
            return;
        }
        self.started = true;
        self.response_id = if id.is_empty() {
            format!("resp_{}", uuid::Uuid::new_v4())
        } else {
            format!("resp_{id}")
        };
        let rid = self.response_id.clone();
        self.emit(out,"response.created",json!({"response":{"id":rid,"object":"response","created_at":self.created,"status":"in_progress","background":false,"error":null,"output":[]}}));
        self.emit(out,"response.in_progress",json!({"response":{"id":self.response_id,"object":"response","created_at":self.created,"status":"in_progress"}}));
    }
    fn claim_output(&mut self) -> usize {
        self.next_output += 1;
        self.next_output - 1
    }
    fn tool_output(&mut self, tool_index: usize) -> usize {
        if let Some(output) = self.tool_outputs.get(&tool_index) {
            return *output;
        }
        let output = self.claim_output();
        self.tool_outputs.insert(tool_index, output);
        output
    }
    fn text_delta(&mut self, index: usize, text: &str, out: &mut Vec<SseEvent>) {
        let combined = format!(
            "{}{}",
            self.holds.get(&index).map(String::as_str).unwrap_or(""),
            text
        );
        let (emit, hold) = hold_boundary(&combined);
        self.holds.insert(index, hold);
        self.emit_text(index, &emit, out);
    }
    fn emit_text(&mut self, index: usize, text: &str, out: &mut Vec<SseEvent>) {
        if text.is_empty() {
            return;
        }
        let opened = self.open_text.insert(index);
        if opened {
            let output = self.claim_output();
            self.text_outputs.insert(index, output);
        }
        let output = self.text_outputs[&index];
        let id = format!("msg_{}_{}", self.response_id, output);
        if opened {
            self.emit(out,"response.output_item.added",json!({"output_index":output,"item":{"id":id,"type":ITEM_MESSAGE,"role":"assistant","content":[]}}));
            self.emit(out,"response.content_part.added",json!({"item_id":id,"output_index":output,"content_index":0,"part":{"type":"output_text","annotations":[],"logprobs":[],"text":""}}));
        }
        self.text.entry(index).or_default().push_str(text);
        self.emit(
            out,
            "response.output_text.delta",
            json!({"item_id":id,"output_index":output,"content_index":0,"delta":text,"logprobs":[]}),
        );
    }
    fn close_text(&mut self, index: usize, out: &mut Vec<SseEvent>) {
        if let Some(hold) = self.holds.remove(&index).filter(|s| !s.is_empty()) {
            self.emit_text(index, &hold, out);
        }
        if !self.open_text.remove(&index) {
            return;
        }
        let text = self.text.remove(&index).unwrap_or_default();
        let index = self.text_outputs[&index];
        let id = format!("msg_{}_{}", self.response_id, index);
        let part = json!({"type":"output_text","annotations":[],"logprobs":[],"text":text});
        let item = json!({"id":id,"type":ITEM_MESSAGE,"role":"assistant","content":[part]});
        self.emit(
            out,
            "response.output_text.done",
            json!({"item_id":id,"output_index":index,"content_index":0,"text":text,"logprobs":[]}),
        );
        self.emit(
            out,
            "response.content_part.done",
            json!({"item_id":id,"output_index":index,"content_index":0,"part":part}),
        );
        self.emit(
            out,
            "response.output_item.done",
            json!({"output_index":index,"item":item}),
        );
        self.output.insert(index, item);
    }
    fn reasoning_delta(&mut self, text: &str, out: &mut Vec<SseEvent>) {
        if text.is_empty() {
            return;
        }
        if self.reasoning.is_empty() {
            let index = self.claim_output();
            self.reasoning_index = index;
            self.reasoning_id = format!("rs_{}_{}", self.response_id, index);
            let id = self.reasoning_id.clone();
            self.emit(
                out,
                "response.output_item.added",
                json!({"output_index":index,"item":{"id":id,"type":ITEM_REASONING,"summary":[]}}),
            );
            self.emit(out,"response.reasoning_summary_part.added",json!({"item_id":id,"output_index":index,"summary_index":0,"part":{"type":"summary_text","text":""}}));
        }
        self.reasoning.push_str(text);
        let id = self.reasoning_id.clone();
        self.emit(out,"response.reasoning_summary_text.delta",json!({"item_id":id,"output_index":self.reasoning_index,"summary_index":0,"delta":text}));
    }
    fn close_reasoning(&mut self, out: &mut Vec<SseEvent>) {
        if self.reasoning.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.reasoning);
        let id = self.reasoning_id.clone();
        let index = self.reasoning_index;
        let part = json!({"type":"summary_text","text":text});
        let item = json!({"id":id,"type":ITEM_REASONING,"summary":[part]});
        self.emit(
            out,
            "response.reasoning_summary_text.done",
            json!({"item_id":id,"output_index":index,"summary_index":0,"text":text}),
        );
        self.emit(
            out,
            "response.reasoning_summary_part.done",
            json!({"item_id":id,"output_index":index,"summary_index":0,"part":part}),
        );
        self.emit(
            out,
            "response.output_item.done",
            json!({"output_index":index,"item":item}),
        );
        self.output.insert(index, item);
    }
    /// Older llama.cpp and new-api stream no id at all. A later delta may still bring one, so a
    /// named call gets a minted id only once the answer is closing, and is announced then.
    fn announce_idless_tools(&mut self, out: &mut Vec<SseEvent>) {
        let mut idless: Vec<usize> = self
            .tool_names
            .keys()
            .filter(|index| !self.tool_ids.contains_key(index))
            .copied()
            .collect();
        idless.sort_unstable();
        for index in idless {
            let id = format!("call_{}", uuid::Uuid::new_v4().simple());
            let name = self.tool_names[&index].clone();
            let custom = self.custom.contains(&name);
            let mut item = json!({"id":format!("{}_{}",if custom{"ctc"}else{"fc"},id),"type":if custom{ITEM_CUSTOM_TOOL_CALL}else{ITEM_FUNCTION_CALL},"call_id":id});
            self.name_call(&mut item, &name);
            item[if custom { "input" } else { "arguments" }] = json!("");
            let output = self.tool_output(index);
            self.emit(
                out,
                "response.output_item.added",
                json!({"output_index":output,"item":item}),
            );
            if !custom && let Some(args) = self.tool_args.get(&index).cloned() {
                self.emit(out,"response.function_call_arguments.delta",json!({"item_id":format!("fc_{id}"),"output_index":output,"delta":args}));
            }
            self.tool_added.insert(index);
            self.tool_ids.insert(index, id);
        }
    }
    fn close_tools(&mut self, out: &mut Vec<SseEvent>) {
        self.announce_idless_tools(out);
        let mut indexes: Vec<_> = self.tool_ids.keys().copied().collect();
        indexes.sort_unstable();
        for index in indexes {
            if !self.tool_done.insert(index) {
                continue;
            }
            let Some(call_id) = self.tool_ids.get(&index).cloned() else {
                continue;
            };
            let name = self.tool_names.get(&index).cloned().unwrap_or_default();
            let custom = self.custom.contains(&name)
                || self
                    .custom
                    .contains(name.strip_prefix("functions.").unwrap_or(&name));
            let mut args = self.tool_args.get(&index).cloned().unwrap_or_default();
            if args.is_empty() {
                args = "{}".into();
            }
            if !custom && serde_json::from_str::<Value>(&args).is_err() && self.incomplete.is_none()
            {
                self.incomplete = Some(
                    if self.finish_reason == "length" {
                        "max_output_tokens"
                    } else {
                        "tool_call_arguments_incomplete"
                    }
                    .into(),
                );
            }
            let id = format!("{}_{}", if custom { "ctc" } else { "fc" }, call_id);
            let index = self.tool_output(index);
            if custom {
                args = custom_input(&args);
                self.emit(
                    out,
                    "response.custom_tool_call_input.delta",
                    json!({"item_id":id,"output_index":index,"delta":args}),
                );
                self.emit(
                    out,
                    "response.custom_tool_call_input.done",
                    json!({"item_id":id,"output_index":index,"input":args}),
                );
            } else {
                self.emit(
                    out,
                    "response.function_call_arguments.done",
                    json!({"item_id":id,"output_index":index,"arguments":args}),
                );
            }
            let mut item = if custom {
                json!({"id":id,"type":ITEM_CUSTOM_TOOL_CALL,"call_id":call_id,"input":args})
            } else {
                json!({"id":id,"type":ITEM_FUNCTION_CALL,"call_id":call_id,"arguments":args})
            };
            self.name_call(&mut item, &name);
            self.emit(
                out,
                "response.output_item.done",
                json!({"output_index":index,"item":item}),
            );
            self.output.insert(index, item);
        }
    }
    fn finish_response(&mut self, out: &mut Vec<SseEvent>) {
        if self.completed {
            return;
        }
        // A held opener may be the whole answer, with no message item announced yet.
        let mut indexes: Vec<_> = self
            .open_text
            .iter()
            .copied()
            .chain(
                self.holds
                    .iter()
                    .filter(|(_, h)| !h.is_empty())
                    .map(|(i, _)| *i),
            )
            .collect();
        indexes.sort_unstable();
        indexes.dedup();
        for index in indexes {
            self.close_text(index, out);
        }
        self.close_reasoning(out);
        self.close_tools(out);
        let (event, status) = if self.incomplete.is_some() {
            ("response.incomplete", "incomplete")
        } else {
            ("response.completed", "completed")
        };
        let mut response = json!({"id":self.response_id,"object":"response","created_at":self.created,"status":status,"background":false,"error":null,"output":self.output.clone().into_values()});
        if let Some(reason) = &self.incomplete {
            response["incomplete_details"] = json!({"reason":reason});
        }
        if let Some(usage) = &self.usage {
            response["usage"] = usage.clone();
        }
        self.emit(out, event, json!({"response":response}));
        self.completed = true;
    }
}
impl StreamTranslator for ResponsesTranslator {
    fn completion_pending(&self) -> bool {
        ResponsesTranslator::completion_pending(self)
    }

    fn feed(&mut self, event: SseEvent) -> Vec<SseEvent> {
        if event.is_done() {
            return Vec::new();
        }
        let Some(chunk) = crate::shared::lenient_json::parse_chat_chunk(&event.data) else {
            return Vec::new();
        };
        if let Some(usage) = chunk.get("usage").filter(|usage| !usage.is_null()) {
            self.usage = Some(to_responses_usage(usage));
        }
        let Some(choice) = chunk.pointer("/choices/0") else {
            return Vec::new();
        };
        let index = choice.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
        let delta = choice.get("delta").unwrap_or(&Value::Null);
        let mut out = Vec::new();
        self.start(
            chunk.get("id").and_then(Value::as_str).unwrap_or(""),
            &mut out,
        );
        let reasoning = crate::shared::response_content::extract_reasoning_text(delta);
        if !reasoning.is_empty() {
            self.reasoning_delta(&reasoning, &mut out);
        }
        if let Some(content) = delta
            .get("content")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let (mut text, mut rest) = (content.to_owned(), String::new());
            if let Some((before, after)) = text.split_once("<\u{200b}think>") {
                self.thinking = true;
                rest = after.to_owned();
                text = before.to_owned();
            }
            if self.thinking {
                if rest.is_empty()
                    && let Some((reasoning, answer)) = text.split_once("<\u{200b}/think>")
                {
                    self.reasoning_delta(reasoning, &mut out);
                    self.close_reasoning(&mut out);
                    self.thinking = false;
                    text = answer.to_owned();
                } else if rest.is_empty() {
                    self.reasoning_delta(&text, &mut out);
                    return out;
                } else {
                    text = rest;
                }
            }
            if let Some((reasoning, answer)) = text.split_once("<\u{200b}/think>") {
                self.reasoning_delta(reasoning, &mut out);
                self.close_reasoning(&mut out);
                self.thinking = false;
                text = answer.to_owned();
            }
            if self.thinking {
                self.reasoning_delta(&text, &mut out);
            } else if !text.is_empty() {
                self.close_reasoning(&mut out);
                self.text_delta(index, &text, &mut out);
            }
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            self.close_reasoning(&mut out);
            self.close_text(index, &mut out);
            for call in calls {
                let tool_index = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(id) = call
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.tool_ids.insert(tool_index, id.into());
                }
                let arguments = call
                    .pointer("/function/arguments")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                if let Some(arguments) = arguments {
                    self.tool_args
                        .entry(tool_index)
                        .or_default()
                        .push_str(arguments);
                }
                if let Some(name) = call
                    .pointer("/function/name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.tool_names.insert(tool_index, name.into());
                }
                if let (Some(id), Some(name)) = (
                    self.tool_ids.get(&tool_index).cloned(),
                    self.tool_names.get(&tool_index).cloned(),
                ) {
                    let custom = self.custom.contains(&name);
                    let newly_added = self.tool_added.insert(tool_index);
                    if newly_added {
                        let typ = if custom {
                            ITEM_CUSTOM_TOOL_CALL
                        } else {
                            ITEM_FUNCTION_CALL
                        };
                        let mut item = json!({"id":format!("{}_{}",if custom{"ctc"}else{"fc"},id),"type":typ,"call_id":id});
                        self.name_call(&mut item, &name);
                        item[if custom { "input" } else { "arguments" }] = json!("");
                        let output = self.tool_output(tool_index);
                        self.emit(
                            &mut out,
                            "response.output_item.added",
                            json!({"output_index":output,"item":item}),
                        );
                    }
                    if !custom {
                        let pending = if newly_added {
                            self.tool_args.get(&tool_index).cloned().unwrap_or_default()
                        } else {
                            arguments.unwrap_or_default().to_owned()
                        };
                        if !pending.is_empty() {
                            let output = self.tool_output(tool_index);
                            self.emit(&mut out,"response.function_call_arguments.delta",json!({"item_id":format!("fc_{id}"),"output_index":output,"delta":pending}));
                        }
                    }
                }
            }
        }
        if let Some(reason) = choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            self.finish_reason = reason.into();
            if reason == "length" {
                self.incomplete = Some("max_output_tokens".into());
            } else if reason == "content_filter" {
                self.incomplete = Some("content_filter".into());
            }
            self.close_text(index, &mut out);
            self.close_reasoning(&mut out);
            self.close_tools(&mut out);
            if self.usage.is_some() || !self.flush_reaches_us {
                self.finish_response(&mut out);
            }
            self.completion_pending = !self.completed;
        }
        out
    }
    fn finish(&mut self) -> Vec<SseEvent> {
        let mut out = Vec::new();
        self.finish_response(&mut out);
        out
    }
    fn usage(&self) -> Option<Usage> {
        self.usage.as_ref().map(|value| Usage {
            prompt_tokens: value["input_tokens"].as_u64().unwrap_or(0),
            completion_tokens: value["output_tokens"].as_u64().unwrap_or(0),
            cached_tokens: value
                .pointer("/input_tokens_details/cached_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            cache_creation_tokens: 0,
            reasoning_tokens: value
                .pointer("/output_tokens_details/reasoning_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn names(events: &[SseEvent]) -> Vec<&str> {
        events.iter().filter_map(|e| e.event.as_deref()).collect()
    }
    #[test]
    fn text_stream_lifecycle_and_deferred_completion() {
        let mut stream = ResponsesTranslator::new("m", true);
        let first = stream.feed(SseEvent::data(
            r#"{"id":"c","choices":[{"index":0,"delta":{"content":"hello"}}]}"#,
        ));
        assert_eq!(
            names(&first),
            [
                "response.created",
                "response.in_progress",
                "response.output_item.added",
                "response.content_part.added",
                "response.output_text.delta"
            ]
        );
        let finish = stream.feed(SseEvent::data(
            r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
        ));
        assert!(!names(&finish).contains(&"response.completed"));
        assert!(stream.completion_pending());
        assert!(names(&stream.finish()).contains(&"response.completed"));
        assert!(!stream.completion_pending());
    }
    #[test]
    fn split_markdown_and_reasoning_have_done_frames() {
        let mut stream = ResponsesTranslator::new("m", false);
        let mut events = stream.feed(SseEvent::data(
            r#"{"choices":[{"index":0,"delta":{"content":"see `"}}]}"#,
        ));
        events.extend(stream.feed(SseEvent::data(
            r#"{"choices":[{"index":0,"delta":{"content":"x`"}}]}"#,
        )));
        events.extend(stream.finish());
        assert!(names(&events).contains(&"response.output_text.done"));
    }

    #[test]
    fn finish_reason_and_truncated_arguments_choose_terminal_status() {
        for (reason, expected, detail) in [
            ("stop", "response.completed", None),
            ("length", "response.incomplete", Some("max_output_tokens")),
            (
                "content_filter",
                "response.incomplete",
                Some("content_filter"),
            ),
        ] {
            let mut stream = ResponsesTranslator::new("m", false);
            let events = stream.feed(SseEvent::data(format!(
                r#"{{"choices":[{{"delta":{{"content":"hello"}},"finish_reason":"{reason}"}}]}}"#
            )));
            let terminal = events
                .iter()
                .find(|event| event.event.as_deref() == Some(expected))
                .unwrap();
            let data: Value = serde_json::from_str(&terminal.data).unwrap();
            assert_eq!(
                data["response"]["status"],
                if detail.is_some() {
                    "incomplete"
                } else {
                    "completed"
                }
            );
            assert_eq!(
                data["response"]["incomplete_details"]["reason"],
                detail.map(Value::from).unwrap_or(Value::Null)
            );
        }

        for (arguments, finish_reason, expected) in [
            (r#"{"cmd":"ls"}"#, "stop", "response.completed"),
            ("", "stop", "response.completed"),
            ("{", "stop", "response.incomplete"),
            ("{", "length", "response.incomplete"),
        ] {
            let mut stream = ResponsesTranslator::new("m", false);
            let events = stream.feed(SseEvent::data(format!(
                r#"{{"choices":[{{"delta":{{"tool_calls":[{{"index":0,"id":"call_1","function":{{"name":"exec_command","arguments":{}}}}}]}},"finish_reason":"{finish_reason}"}}]}}"#,
                serde_json::to_string(arguments).unwrap()
            )));
            let terminal = events
                .iter()
                .find(|event| event.event.as_deref() == Some(expected))
                .unwrap();
            let data: Value = serde_json::from_str(&terminal.data).unwrap();
            let want = if finish_reason == "length" {
                "max_output_tokens"
            } else {
                "tool_call_arguments_incomplete"
            };
            assert_eq!(
                data["response"]["incomplete_details"]["reason"],
                if expected == "response.incomplete" {
                    Value::from(want)
                } else {
                    Value::Null
                }
            );
        }
    }

    #[test]
    fn reports_cached_and_reasoning_usage_and_closes_once() {
        let mut stream = ResponsesTranslator::new("m", false);
        let events = stream.feed(SseEvent::data(r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":25421,"completion_tokens":120,"prompt_tokens_details":{"cached_tokens":24320},"completion_tokens_details":{"reasoning_tokens":65}}}"#));
        assert_eq!(stream.usage().unwrap().prompt_tokens, 25421);
        assert_eq!(stream.usage().unwrap().completion_tokens, 120);
        assert_eq!(stream.usage().unwrap().cached_tokens, 24320);
        assert_eq!(stream.usage().unwrap().reasoning_tokens, 65);
        assert!(
            events
                .iter()
                .any(|event| event.event.as_deref() == Some("response.completed"))
        );
        assert!(stream.finish().is_empty());
    }

    #[test]
    fn joined_argument_deltas_match_done_when_id_and_name_arrive_late_in_any_order() {
        let orders = [
            ["arguments", "id", "name"],
            ["arguments", "name", "id"],
            ["id", "arguments", "name"],
            ["id", "name", "arguments"],
            ["name", "arguments", "id"],
            ["name", "id", "arguments"],
        ];
        for order in orders {
            let mut stream = ResponsesTranslator::new("m", false);
            let mut events = Vec::new();
            for part in order {
                let (id, name, arguments) = match part {
                    "id" => (Some("call_1"), None, None),
                    "name" => (None, Some("lookup"), None),
                    _ => (None, None, Some(r#"{"q":1}"#)),
                };
                let call = json!({
                    "index": 0,
                    "id": id,
                    "function": {"name": name, "arguments": arguments}
                });
                events.extend(stream.feed(SseEvent::data(json!({"id":"c","choices":[{
                    "index":0,"delta":{"tool_calls":[call]},"finish_reason":null
                }]}).to_string())));
            }
            events.extend(stream.feed(SseEvent::data(
                r#"{"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
            )));
            let added = events.iter().find(|event| event.event.as_deref() == Some("response.output_item.added")).unwrap();
            let added_data: Value = serde_json::from_str(&added.data).unwrap();
            let output_index = added_data["output_index"].as_u64().unwrap();
            let item_id = added_data["item"]["id"].as_str().unwrap();
            let mut joined = String::new();
            for event in &events {
                if event.event.as_deref() == Some("response.function_call_arguments.delta") {
                    let data: Value = serde_json::from_str(&event.data).unwrap();
                    if data["output_index"].as_u64() == Some(output_index) {
                        joined.push_str(data["delta"].as_str().unwrap());
                    }
                }
                if event.event.as_deref() == Some("response.function_call_arguments.done") {
                    let data: Value = serde_json::from_str(&event.data).unwrap();
                    if data["item_id"].as_str() == Some(item_id) {
                        assert_eq!(joined, data["arguments"].as_str().unwrap(), "order={order:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn idless_late_named_tools_get_deltas_for_all_parallel_calls() {
        let mut stream = ResponsesTranslator::new("m", false);
        let mut events = Vec::new();
        events.extend(stream.feed(SseEvent::data(r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"a\":"}},{"index":1,"function":{"arguments":"{\"b\":"}}]},"finish_reason":null}]}"#)));
        events.extend(stream.feed(SseEvent::data(r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"name":"first","arguments":"1}"}},{"index":1,"function":{"name":"second","arguments":"2}"}}]},"finish_reason":"tool_calls"}]}"#)));
        for (index, expected) in [(0, r#"{"a":1}"#), (1, r#"{"b":2}"#)] {
            let added = events.iter().find(|event| {
                event.event.as_deref() == Some("response.output_item.added")
                    && serde_json::from_str::<Value>(&event.data).is_ok_and(|data| data["output_index"] == index)
            }).unwrap();
            let added_data: Value = serde_json::from_str(&added.data).unwrap();
            let item_id = added_data["item"]["id"].as_str().unwrap();
            let output_index = added_data["output_index"].as_u64().unwrap();
            let deltas = events.iter().filter_map(|event| {
                if event.event.as_deref() != Some("response.function_call_arguments.delta") { return None; }
                let data: Value = serde_json::from_str(&event.data).ok()?;
                (data["output_index"].as_u64() == Some(output_index)).then(|| data["delta"].as_str().unwrap_or_default().to_owned())
            }).collect::<String>();
            let done = events.iter().find_map(|event| {
                if event.event.as_deref() != Some("response.function_call_arguments.done") { return None; }
                let data: Value = serde_json::from_str(&event.data).ok()?;
                (data["item_id"].as_str() == Some(item_id)).then(|| data["arguments"].as_str().unwrap_or_default().to_owned())
            }).unwrap();
            assert_eq!(deltas, done, "tool index={index}");
            assert_eq!(done, expected);
        }
    }

    #[test]
    fn cache_creation_tokens_are_normalized_in_response_completion() {
        let mut stream = ResponsesTranslator::new("m", false);
        let events = stream.feed(SseEvent::data(r#"{"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":110,"completion_tokens":7,"cache_creation_input_tokens":20,"prompt_tokens_details":{"cached_tokens":100,"cache_creation_in_prompt":false}}}"#));
        let completed = events
            .iter()
            .find(|event| event.event.as_deref() == Some("response.completed"))
            .expect("completion event");
        let data: Value = serde_json::from_str(&completed.data).expect("completion data");
        let usage = &data["response"]["usage"];
        assert_eq!(usage["input_tokens"], 130);
        assert_eq!(usage["total_tokens"], 137);
        assert_eq!(usage["input_tokens_details"]["cache_creation_tokens"], 20);
        assert_eq!(usage["input_tokens_details"]["cache_creation_in_prompt"], true);
    }
}
