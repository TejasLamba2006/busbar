use std::collections::{HashMap, HashSet};

use busbar_core::sse::SseEvent;
use serde_json::{Value, json};

#[derive(Default)]
pub(crate) struct CodexStream {
    id: String,
    model: String,
    tool_count: usize,
    item_indices: HashMap<String, usize>,
    call_indices: HashMap<String, usize>,
    output_indices: HashMap<u64, usize>,
    tool_ids: HashMap<usize, String>,
    announced_tools: HashSet<usize>,
    tool_names: HashMap<usize, String>,
    args: HashMap<usize, String>,
    usage: Option<busbar_core::Usage>,
    upstream_error: Option<Value>,
    text: String,
    has_content: bool,
    terminal: bool,
}

impl busbar_translator::StreamTranslator for CodexStream {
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
        if matches!(kind, "response.created" | "response.in_progress") {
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
        if matches!(kind, "error" | "response.failed") {
            self.terminal = true;
            self.upstream_error = Some(value);
            return Vec::new();
        }
        if matches!(
            kind,
            "response.completed" | "response.incomplete" | "response.done"
        ) {
            self.terminal = true;
            let response = value.get("response").unwrap_or(&Value::Null);
            let incomplete = kind == "response.incomplete"
                || response.get("status").and_then(Value::as_str) == Some("incomplete");
            let finish = if incomplete {
                if response
                    .pointer("/incomplete_details/reason")
                    .and_then(Value::as_str)
                    == Some("content_filter")
                {
                    "content_filter"
                } else if self.tool_count > 0 {
                    "tool_calls"
                } else {
                    "length"
                }
            } else if self.tool_count > 0 {
                "tool_calls"
            } else {
                "stop"
            };
            if let Some(usage) =
                busbar_translator::responses::parse_responses_usage(event.data.as_bytes())
            {
                self.usage = Some(usage);
            }
            let final_text = response
                .get("output")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|item| item.get("type").and_then(Value::as_str) == Some("message"))
                .flat_map(|item| {
                    item.get("content")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                })
                .filter(|part| part.get("type").and_then(Value::as_str) == Some("output_text"))
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect::<String>();
            let missing_text = final_text.strip_prefix(&self.text).unwrap_or("");
            let mut trailing = Vec::new();
            if !missing_text.is_empty() {
                trailing.push(self.chunk(json!({"content":missing_text})));
            }
            let mut chunk = json!({"id":self.id,"object":"chat.completion.chunk","model":self.model,"choices":[{"index":0,"delta":{},"finish_reason":finish}]});
            if let Some(usage) = response.get("usage") {
                let mut mapped = json!({});
                for (source, target) in [
                    ("input_tokens", "prompt_tokens"),
                    ("output_tokens", "completion_tokens"),
                    ("total_tokens", "total_tokens"),
                ] {
                    if let Some(value) = usage.get(source) {
                        mapped[target] = value.clone();
                    }
                }
                if let Some(cached) = usage.pointer("/input_tokens_details/cached_tokens") {
                    mapped["prompt_tokens_details"] = json!({"cached_tokens":cached});
                }
                if let Some(reasoning) = usage.pointer("/output_tokens_details/reasoning_tokens") {
                    mapped["completion_tokens_details"] = json!({"reasoning_tokens":reasoning});
                }
                chunk["usage"] = mapped;
            }
            trailing.push(vec![
                SseEvent::data(chunk.to_string()),
                SseEvent::data("[DONE]"),
            ]);
            return trailing.into_iter().flatten().collect();
        }
        match kind {
            "response.output_text.delta" | "response.text.delta" => {
                if let Some(text) = value.get("delta").and_then(Value::as_str) {
                    self.has_content |= !text.is_empty();
                    self.text.push_str(text);
                }
                self.chunk(json!({"content":value.get("delta").cloned().unwrap_or(Value::Null)}))
            }
            "response.reasoning_summary_text.delta"
            | "response.reasoning_text.delta"
            | "response.thought.delta" => {
                self.has_content |= value
                    .get("delta")
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.is_empty());
                self.chunk(
                    json!({"reasoning_content":value.get("delta").cloned().unwrap_or(Value::Null)}),
                )
            }
            "response.output_item.added" => {
                let output = self.tool_added(&value);
                self.has_content |= !output.is_empty();
                output
            }
            "response.function_call_arguments.delta" | "response.custom_tool_call_input.delta" => {
                let output = self.tool_arguments(&value, false);
                self.has_content |= !output.is_empty();
                output
            }
            "response.function_call_arguments.done" => {
                let output = self.tool_arguments(&value, true);
                self.has_content |= !output.is_empty();
                output
            }
            "response.output_item.done" => {
                let output = self.tool_done(&value);
                self.has_content |= !output.is_empty();
                output
            }
            _ => Vec::new(),
        }
    }

    fn finish(&mut self) -> Vec<SseEvent> {
        if self.terminal {
            Vec::new()
        } else {
            self.terminal = true;
            vec![SseEvent::data("[DONE]")]
        }
    }

    fn usage(&self) -> Option<busbar_core::Usage> {
        self.usage
    }
}

fn codex_output_index(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        value
            .as_f64()
            .filter(|number| number.is_finite() && *number >= 0.0 && number.fract() == 0.0)
            .map(|number| number as u64)
    })
}

impl CodexStream {
    fn chunk(&self, delta: Value) -> Vec<SseEvent> {
        vec![SseEvent::data(json!({"id":self.id,"object":"chat.completion.chunk","model":self.model,"choices":[{"index":0,"delta":delta,"finish_reason":Value::Null}]}).to_string())]
    }

    fn tool_added(&mut self, event: &Value) -> Vec<SseEvent> {
        let Some(item) = event.get("item") else {
            return Vec::new();
        };
        if !matches!(
            item.get("type").and_then(Value::as_str),
            Some("function_call" | "custom_tool_call")
        ) {
            return Vec::new();
        }
        let call_id = item
            .get("call_id")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| format!("call_{}", self.tool_count));
        let item_id = event
            .get("item_id")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let index = if let Some(index) = self
            .call_indices
            .get(&call_id)
            .or_else(|| self.item_indices.get(&item_id))
        {
            *index
        } else {
            let index = self.tool_count;
            self.tool_count += 1;
            index
        };
        if !call_id.is_empty() {
            self.call_indices.insert(call_id.clone(), index);
        }
        if !item_id.is_empty() {
            self.item_indices.insert(item_id, index);
        }
        if let Some(output) = event.get("output_index").and_then(codex_output_index) {
            self.output_indices.insert(output, index);
        }
        if !self.announced_tools.contains(&index) {
            self.announced_tools.insert(index);
            if let Some(name) = item.get("name").and_then(Value::as_str) {
                self.tool_names.insert(index, name.to_owned());
            }
        }
        let Some(name) = item.get("name").and_then(Value::as_str).filter(|name| !name.is_empty()) else {
            return Vec::new();
        };
        let call = json!({"index":index,"id":call_id,"type":"function","function":{"name":name,"arguments":""}});
        self.chunk(json!({"tool_calls":[call]}))
    }

    fn tool_arguments(&mut self, event: &Value, snapshot: bool) -> Vec<SseEvent> {
        let call_id = event
            .get("call_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let item_id = event
            .get("item_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let index = self
            .item_indices
            .get(item_id)
            .or_else(|| self.call_indices.get(call_id))
            .copied()
            .or_else(|| {
                event
                    .get("output_index")
                    .and_then(codex_output_index)
                    .and_then(|output| self.output_indices.get(&output).copied())
            })
            .unwrap_or_else(|| {
                let id = if call_id.is_empty() {
                    format!("call_{}", self.tool_count)
                } else {
                    call_id.to_owned()
                };
                let index = self.tool_count;
                self.tool_count += 1;
                self.call_indices.insert(id.clone(), index);
                self.tool_ids.insert(index, id);
                index
            });
        let delta = event
            .get(if snapshot { "arguments" } else { "delta" })
            .and_then(Value::as_str)
            .unwrap_or_default();
        let prior = self.args.entry(index).or_default();
        let emitted = if snapshot {
            if delta.starts_with(prior.as_str()) {
                &delta[prior.len()..]
            } else {
                return Vec::new();
            }
        } else {
            delta
        };
        if emitted.is_empty() {
            return Vec::new();
        }
        prior.push_str(emitted);
        let mut function = json!({"arguments":emitted});
        let name = event.get("name").and_then(Value::as_str).unwrap_or_default();
        if !self.announced_tools.contains(&index) && !name.is_empty() {
            function["name"] = json!(name);
            self.tool_names.insert(index, name.to_owned());
        }
        let mut call = json!({"index":index,"type":"function","function":function});
        if !self.announced_tools.contains(&index) {
            let id = self.tool_ids.get(&index).map(String::as_str).unwrap_or(call_id);
            if !id.is_empty() {
                call["id"] = json!(id);
            }
        }
        self.chunk(json!({"tool_calls":[call]}))
    }

    fn tool_done(&mut self, event: &Value) -> Vec<SseEvent> {
        let Some(item) = event.get("item") else {
            return Vec::new();
        };
        if !matches!(item.get("type").and_then(Value::as_str), Some("function_call" | "custom_tool_call")) {
            return Vec::new();
        }
        let call_id = item.get("call_id").or_else(|| item.get("id")).and_then(Value::as_str).filter(|id| !id.is_empty()).map(str::to_owned).unwrap_or_else(|| format!("call_{}", self.tool_count));
        let item_id = event.get("item_id").or_else(|| item.get("id")).and_then(Value::as_str).unwrap_or_default();
        let index = self.item_indices.get(item_id).or_else(|| self.call_indices.get(&call_id)).copied().or_else(|| {
            event.get("output_index").and_then(codex_output_index).and_then(|output| self.output_indices.get(&output).copied())
        }).unwrap_or_else(|| {
            let index = self.tool_count;
            self.tool_count += 1;
            index
        });
        if !call_id.is_empty() {
            self.call_indices.insert(call_id.clone(), index);
            self.tool_ids.insert(index, call_id.clone());
        }
        if !item_id.is_empty() {
            self.item_indices.insert(item_id.to_owned(), index);
        }
        if let Some(output) = event.get("output_index").and_then(codex_output_index) {
            self.output_indices.insert(output, index);
        }
        let arguments = item.get("arguments").and_then(Value::as_str).unwrap_or_default();
        let prior = self.args.entry(index).or_default();
        let Some(suffix) = arguments.strip_prefix(prior.as_str()) else {
            return Vec::new();
        };
        let announced = self.announced_tools.contains(&index);
        self.announced_tools.insert(index);
        self.tool_count = self.tool_count.max(index + 1);
        if announced || !prior.is_empty() {
            let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
            let known_name = self.tool_names.get(&index).map(String::as_str).unwrap_or_default();
            let include_name = !name.is_empty() && (known_name.is_empty() || (known_name != name && !known_name.contains(name)));
            if suffix.is_empty() && !include_name {
                return Vec::new();
            }
            prior.push_str(suffix);
            let mut function = json!({"arguments":suffix});
            if include_name {
                function["name"] = json!(name);
                self.tool_names.insert(index, name.to_owned());
            }
            return self.chunk(json!({"tool_calls":[{"index":index,"type":"function","function":function}]}));
        }
        *prior = arguments.to_owned();
        let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
        self.tool_names.insert(index, name.to_owned());
        let call = json!({"index":index,"id":call_id,"type":"function","function":{"name":name,"arguments":arguments}});
        self.chunk(json!({"tool_calls":[call]}))
    }
}

#[cfg(test)]
#[path = "p1_codex_stream.rs"]
mod p1_codex_stream;

#[cfg(test)]
mod tests {
    use super::*;
    use busbar_translator::StreamTranslator;

    // go: internal/proxy/executor/stream_test.go::TestProcessCodexEvent_ErrorRecorded
    #[test]
    fn codex_error_event_is_recorded_without_emitting_chunks() {
        let mut stream = CodexStream::default();
        let output = stream.feed(SseEvent::data(
            r#"{"type":"error","error":{"type":"FreeTierError","message":"nope"}}"#,
        ));
        assert!(output.is_empty(), "error events must emit no chunks: {output:?}");
        assert_eq!(
            stream.upstream_error.as_ref()
                .and_then(|error| error.pointer("/error/message"))
                .and_then(Value::as_str),
            Some("nope")
        );
    }

    #[test]
    fn codex_text_and_terminal_events_preserve_incomplete_reason() {
        let mut stream = CodexStream::default();
        stream.feed(SseEvent::data(
            r#"{"type":"response.created","response":{"id":"resp-1","model":"gpt-6"}}"#,
        ));
        let text = stream.feed(SseEvent::data(
            r#"{"type":"response.output_text.delta","delta":"answer"}"#,
        ));
        assert_eq!(
            serde_json::from_str::<Value>(&text[0].data).unwrap()["choices"][0]["delta"]["content"],
            "answer"
        );
        let terminal = stream.feed(SseEvent::data(r#"{"type":"response.incomplete","response":{"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"}}}"#));
        assert_eq!(
            serde_json::from_str::<Value>(&terminal[0].data).unwrap()["choices"][0]["finish_reason"],
            "length"
        );
        assert!(terminal[1].is_done());
        assert!(
            stream
                .feed(SseEvent::data(
                    r#"{"type":"response.output_text.delta","delta":"late"}"#
                ))
                .is_empty()
        );
    }

    // go: internal/proxy/executor/codex_tool_arguments_test.go::TestCodexToolArgumentSnapshots
    #[test]
    fn codex_tool_argument_snapshots_emit_only_missing_suffixes() {
        for (events, expected) in [
            (
                vec![
                    r#"{"type":"response.output_item.added","output_index":3,"item":{"id":"fc_1","type":"function_call","call_id":"call_1","name":"read"}}"#,
                    r#"{"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"x\":1}"}"#,
                    r#"{"type":"response.function_call_arguments.done","item_id":"fc_1","call_id":"call_1","arguments":"{\"x\":1}"}"#,
                ],
                r#"{"x":1}"#,
            ),
            (
                vec![
                    r#"{"type":"response.output_item.added","output_index":3,"item":{"id":"fc_1","type":"function_call","call_id":"call_1","name":"read"}}"#,
                    r#"{"type":"response.function_call_arguments.done","item_id":"fc_1","arguments":"{\"x\":1}"}"#,
                ],
                r#"{"x":1}"#,
            ),
            (
                vec![
                    r#"{"type":"response.output_item.added","output_index":3,"item":{"id":"fc_1","type":"function_call","call_id":"call_1","name":"read"}}"#,
                    r#"{"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"1"}"#,
                    r#"{"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"1"}"#,
                    r#"{"type":"response.function_call_arguments.done","item_id":"fc_1","arguments":"11"}"#,
                ],
                "11",
            ),
        ] {
            let mut stream = CodexStream::default();
            let mut arguments = String::new();
            for raw in events {
                for event in stream.feed(SseEvent::data(raw)) {
                    if let Ok(chunk) = serde_json::from_str::<Value>(&event.data)
                        && let Some(call) = chunk.pointer("/choices/0/delta/tool_calls/0")
                    {
                        assert_eq!(call["index"], 0);
                        arguments.push_str(
                            call.pointer("/function/arguments")
                                .and_then(Value::as_str)
                                .unwrap_or_default(),
                        );
                    }
                }
            }
            assert_eq!(arguments, expected);
        }
    }

    // go: internal/proxy/executor/codex_tool_arguments_test.go::TestCodexToolArgumentsUseOutputIndexForInterleavedCalls
    #[test]
    fn codex_tool_argument_indexes_correlate_interleaved_calls() {
        let mut stream = CodexStream::default();
        let events = [
            r#"{"type":"response.output_item.added","output_index":2,"item":{"id":"fc_1","type":"function_call","call_id":"call_1","name":"read"}}"#,
            r#"{"type":"response.output_item.added","output_index":5,"item":{"id":"fc_2","type":"function_call","call_id":"call_2","name":"glob"}}"#,
            r#"{"type":"response.function_call_arguments.delta","output_index":2,"delta":"{\"a\":1}"}"#,
            r#"{"type":"response.function_call_arguments.delta","output_index":5,"delta":"{\"b\":2}"}"#,
        ];
        let mut by_index = std::collections::BTreeMap::new();
        for raw in events {
            for event in stream.feed(SseEvent::data(raw)) {
                let chunk: Value = serde_json::from_str(&event.data).unwrap();
                if let Some(call) = chunk.pointer("/choices/0/delta/tool_calls/0") {
                    let index = call["index"].as_u64().unwrap();
                    by_index.entry(index).or_insert_with(String::new).push_str(
                        call.pointer("/function/arguments")
                            .and_then(Value::as_str)
                            .unwrap_or_default(),
                    );
                }
            }
        }
        assert_eq!(by_index.get(&0).map(String::as_str), Some(r#"{"a":1}"#));
        assert_eq!(by_index.get(&1).map(String::as_str), Some(r#"{"b":2}"#));
    }

    #[test]
    fn codex_tool_index_ignores_non_tool_output_index() {
        let mut stream = CodexStream::default();
        stream.feed(SseEvent::data(r#"{"type":"response.output_item.added","output_index":2,"item":{"type":"function_call","id":"item-1","call_id":"call-1","name":"run"}}"#));
        let args = stream.feed(SseEvent::data(r#"{"type":"response.function_call_arguments.delta","output_index":2,"item_id":"item-1","delta":"{}"}"#));
        let chunk: Value = serde_json::from_str(&args[0].data).unwrap();
        assert_eq!(chunk["choices"][0]["delta"]["tool_calls"][0]["index"], 0);
        assert_eq!(
            chunk["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],
            "{}"
        );
    }

    // go: internal/proxy/executor/codex_integer_index_test.go::TestCodexToolIndexForOutputAcceptsIntegerShapedIndex
    #[test]
    fn codex_tool_index_accepts_integer_shaped_indices() {
        for frame in [
            r#"{"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","call_id":"call-1","name":"do"}}"#,
            r#"{"type":"response.output_item.added","output_index":1.0,"item":{"type":"function_call","call_id":"call-1","name":"do"}}"#,
        ] {
            let mut stream = CodexStream::default();
            let added = stream.feed(SseEvent::data(frame));
            let value: Value = serde_json::from_str(&added[0].data).unwrap();
            assert_eq!(value["choices"][0]["delta"]["tool_calls"][0]["index"], 0);
            let args = stream.feed(SseEvent::data(r#"{"type":"response.function_call_arguments.delta","output_index":1,"delta":"{}"}"#));
            assert_eq!(
                serde_json::from_str::<Value>(&args[0].data).unwrap()["choices"][0]["delta"]["tool_calls"]
                    [0]["index"],
                0,
            );
        }
    }
    // go: internal/handlers/chat/codex_handler_test.go::TestProcessCodexEvent_OutputTextDelta
    #[test]
    fn output_text_delta_becomes_a_content_chunk_and_counts_its_length() {
        let mut stream = CodexStream::default();
        let out = stream.feed(SseEvent::data(r#"{"type":"response.output_text.delta","delta":"Hello, "}"#));
        assert!(!out.is_empty(), "expected output events");
        assert!(out[0].data.contains("Hello,"), "{}", out[0].data);
        assert_eq!(stream.text.len(), 7);
    }

    // go: internal/handlers/chat/codex_handler_test.go::TestProcessCodexEvent_FunctionCallDelta
    #[test]
    fn function_call_arguments_delta_opens_one_tool_call() {
        let mut stream = CodexStream::default();
        let out = stream.feed(SseEvent::data(r#"{"type":"response.function_call_arguments.delta","delta":"{\"loc"}"#));
        assert!(!out.is_empty(), "expected output events");
        assert!(out[0].data.contains(r#"{\"loc"#), "{}", out[0].data);
        assert_eq!(stream.tool_count, 1);
    }

    // go: internal/handlers/chat/codex_handler_test.go::TestProcessCodexEvent_FunctionCallDone
    #[test]
    fn function_call_arguments_done_carries_the_name_and_arguments() {
        let mut stream = CodexStream::default();
        let out = stream.feed(SseEvent::data(
            r#"{"type":"response.function_call_arguments.done","name":"get_weather","arguments":"{\"location\":\"Jakarta\"}"}"#,
        ));
        assert!(!out.is_empty(), "expected output events");
        assert!(out[0].data.contains("get_weather"), "{}", out[0].data);
        assert!(out[0].data.contains("Jakarta"), "{}", out[0].data);
    }

    // go: internal/handlers/chat/codex_handler_test.go::TestProcessCodexEvent_ResponseCompleted
    #[test]
    fn response_completed_finishes_with_stop() {
        let mut stream = CodexStream::default();
        let out = stream.feed(SseEvent::data(r#"{"type":"response.completed"}"#));
        assert!(!out.is_empty(), "expected output events");
        assert!(out[0].data.contains(r#""finish_reason":"stop""#), "{}", out[0].data);
    }

    // go: internal/handlers/chat/codex_handler_test.go::TestProcessCodexEvent_UnknownType
    #[test]
    fn unknown_event_types_emit_nothing() {
        let mut stream = CodexStream::default();
        assert!(stream.feed(SseEvent::data(r#"{"type":"response.unknown"}"#)).is_empty());
    }
}
