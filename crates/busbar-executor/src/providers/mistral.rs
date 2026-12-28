use async_trait::async_trait;
use busbar_core::Result;
use serde_json::{Value, json};

use crate::{ExecRequest, ExecResponse, Executor, OpenAiExecutor};

pub struct MistralExecutor;

#[async_trait]
impl Executor for MistralExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        let vibe = req
            .conn_data
            .get("usageLane")
            .and_then(Value::as_str)
            .is_some_and(|lane| lane.eq_ignore_ascii_case("vibe"));
        if vibe {
            normalize_vibe_body(&mut req.body);
        }
        let mut response = OpenAiExecutor.execute(req.clone()).await?;
        let retry_body = if vibe && matches!(response.status, 400 | 422) {
            match &response.body {
                crate::ExecBody::Buffered(detail) => snap_vibe_reasoning_effort(&req.body, detail),
                crate::ExecBody::Stream(_) => None,
            }
        } else {
            None
        };
        if let Some(body) = retry_body {
            let mut retry = req.clone();
            retry.body = body;
            response = OpenAiExecutor.execute(retry).await?;
        }
        if vibe {
            match &mut response.body {
                crate::ExecBody::Buffered(bytes) => {
                    *bytes = bytes::Bytes::from(normalize_completion(bytes))
                }
                crate::ExecBody::Stream(stream) => {
                    *stream = patch_stream(std::mem::replace(
                        stream,
                        Box::pin(futures::stream::empty()),
                    ))
                }
            }
        }
        Ok(response)
    }
}

fn normalize_vibe_body(body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    object.remove("store");
    let responses_lane = !object.contains_key("messages") && object.contains_key("input");
    let model = object
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if let Some(canonical) = mistral_vibe_model(&model) {
        object.insert("model".into(), Value::String(canonical.to_owned()));
    }
    // A client's own value is never overwritten: only a missing or empty-string label is filled,
    // and a `metadata` member that is not an object is left exactly as sent.
    if let Some(metadata) = object.get_mut("metadata").and_then(Value::as_object_mut) {
        if match metadata.get("call_source") {
            None => true,
            Some(Value::String(label)) => label.is_empty(),
            Some(_) => false,
        } {
            metadata.insert("call_source".into(), Value::String("vibe_code".into()));
        }
    } else if !object.contains_key("metadata") {
        object.insert(
            "metadata".into(),
            serde_json::json!({"call_source":"vibe_code"}),
        );
    }
    if responses_lane {
        return;
    }
    if let Some(value) = object.remove("max_completion_tokens")
        && !value.is_null()
    {
        object.insert("max_tokens".into(), value);
    }
    if let Some(value) = object.remove("seed") {
        object.insert("random_seed".into(), value);
    }
    object.remove("user");
    if object.get("stream").and_then(Value::as_bool) == Some(true) {
        let options = object
            .entry("stream_options")
            .or_insert_with(|| serde_json::json!({}));
        if let Some(options) = options.as_object_mut() {
            options.insert("include_usage".into(), Value::Bool(true));
        }
    }
    let model = model.to_ascii_lowercase();
    object
        .entry("max_tokens")
        .or_insert_with(|| Value::from(if model.contains("glm") { 131072 } else { 32768 }));
    let last_message_is_tool =
        if let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) {
            for message in messages.iter_mut() {
                if let Some(message) = message.as_object_mut() {
                    message.remove("reasoning_content");
                    message.remove("index");
                }
            }
            messages
                .last()
                .and_then(Value::as_object)
                .and_then(|message| message.get("role"))
                .and_then(Value::as_str)
                == Some("tool")
        } else {
            false
        };
    if !object.contains_key("reasoning_effort")
        && object.get("tools").is_some_and(|tools| !tools.is_null())
        && model.contains("glm")
        && last_message_is_tool
    {
        object.insert("reasoning_effort".into(), Value::String("high".into()));
    }
}

/// Go `snapMistralVibeReasoningEffort`: retry unsupported levels at the nearest supported level.
fn snap_vibe_reasoning_effort(body: &Value, detail: &[u8]) -> Option<Value> {
    let detail = String::from_utf8_lossy(detail).to_ascii_lowercase();
    if !detail.contains("reasoning") {
        return None;
    }
    let mut body = body.clone();
    let model = body.get("model").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
    let (owner, key) = if body.get("reasoning").and_then(Value::as_object).is_some() {
        (body.get_mut("reasoning")?.as_object_mut()?, "effort")
    } else {
        (body.as_object_mut()?, "reasoning_effort")
    };
    let requested = owner.get(key)?.as_str()?;
    if detail.contains("is not enabled") {
        owner.remove(key);
    } else if detail.contains("is not supported") {
        let levels = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
        let supported = levels
            .iter()
            .copied()
            .filter(|level| detail.contains(&format!("'{level}'")) && detail.find("is not supported").is_some_and(|start| detail[start..].contains(&format!("'{level}'"))))
            .collect::<Vec<_>>();
        let supported = if supported.is_empty() {
            match model.as_str() {
                model if model.contains("glm") => vec!["low", "high", "max"],
                model if model.contains("deepseek-v4") => vec!["none", "low", "high", "xhigh", "max"],
                model if model.contains("mistral-large") || model.contains("mistral-medium") || model.contains("mistral-small") => vec!["none", "high"],
                _ => Vec::new(),
            }
        } else {
            supported
        };
        if supported.is_empty() {
            owner.remove(key);
        } else {
            let rank = levels.iter().position(|level| *level == requested)?;
            let candidates = if matches!(requested, "none" | "minimal" | "low") {
                supported.clone()
            } else {
                supported.iter().rev().copied().collect()
            };
            let closest = candidates.into_iter().min_by_key(|candidate| {
                levels
                    .iter()
                    .position(|level| level == candidate)
                    .map(|index| index.abs_diff(rank))
            })?;
            owner.insert(key.into(), Value::String(closest.into()));
        }
    } else {
        return None;
    }
    Some(body)
}

fn normalize_completion(bytes: &[u8]) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<Value>(bytes) else {
        return bytes.to_vec();
    };
    let Some(choices) = value.get_mut("choices").and_then(Value::as_array_mut) else {
        return bytes.to_vec();
    };
    for choice in choices {
        let Some(choice) = choice.as_object_mut() else {
            continue;
        };
        let Some(message) = choice.get_mut("message").and_then(Value::as_object_mut) else {
            continue;
        };
        if let Some(parts) = message.get("content").and_then(Value::as_array) {
            let (text, reasoning) = flatten_vibe_parts(parts);
            message.insert("content".into(), json!(text));
            if !reasoning.is_empty() {
                message.insert("reasoning_content".into(), json!(reasoning));
            }
        }
        if message
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|calls| !calls.is_empty())
            && choice.get("finish_reason").and_then(Value::as_str) == Some("stop")
        {
            choice.insert("finish_reason".into(), json!("tool_calls"));
        }
    }
    serde_json::to_vec(&value).unwrap_or_else(|_| bytes.to_vec())
}

fn patch_stream(stream: crate::ByteStream) -> crate::ByteStream {
    Box::pin(async_stream::try_stream! {
        let mut parser = busbar_core::sse::SseParser::new();
        let mut saw_tool = false;
        let mut upstream = stream;
        while let Some(chunk) = futures::StreamExt::next(&mut upstream).await {
            for event in parser.push(&chunk?) {
                if event.is_done() { yield event.encode(); continue; }
                let Ok(mut value) = serde_json::from_str::<Value>(&event.data) else { yield event.encode(); continue; };
                let Some(choices) = value.get_mut("choices").and_then(Value::as_array_mut) else { yield event.encode(); continue; };
                for choice in choices {
                    let Some(choice) = choice.as_object_mut() else { continue; };
                    if let Some(delta) = choice.get_mut("delta").and_then(Value::as_object_mut) {
                        if let Some(parts) = delta.get("content").and_then(Value::as_array) {
                            let (text, reasoning) = flatten_vibe_parts(parts);
                            delta.insert("content".into(), json!(text));
                            if !reasoning.is_empty() { delta.insert("reasoning_content".into(), json!(reasoning)); }
                        }
                        saw_tool |= delta.get("tool_calls").and_then(Value::as_array).is_some_and(|calls| !calls.is_empty());
                    }
                    if saw_tool && choice.get("finish_reason").and_then(Value::as_str) == Some("stop") {
                        choice.insert("finish_reason".into(), json!("tool_calls"));
                    }
                }
                yield busbar_core::sse::SseEvent { data: serde_json::to_string(&value)?, ..event }.encode();
            }
        }
        for event in parser.finish() { yield event.encode(); }
    })
}

fn flatten_vibe_parts(parts: &[Value]) -> (String, String) {
    let mut text = String::new();
    let mut reasoning = String::new();
    for part in parts {
        match part.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(value) = part.get("text").and_then(Value::as_str) {
                    text.push_str(value);
                }
                if let Some(items) = part.get("text").and_then(Value::as_array) {
                    for item in items {
                        if let Some(value) = item.get("text").and_then(Value::as_str) {
                            text.push_str(value);
                        }
                    }
                }
            }
            Some("thinking") => {
                if let Some(items) = part.get("thinking").and_then(Value::as_array) {
                    for item in items {
                        if let Some(value) = item.get("text").and_then(Value::as_str) {
                            reasoning.push_str(value);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    (text, reasoning)
}

fn mistral_vibe_model(model: &str) -> Option<&'static str> {
    match model {
        "mistral-large" | "mistral-large-latest" => Some("mistral-large-4"),
        "deepseek-v4.1-flash"
        | "deepseek-v4.1-flash-1017"
        | "deepseek-v4-1-flash"
        | "deepseek-v4-flash-1017" => Some("deepseek-v4-1-flash-1017"),
        "zai-glm-5.3" | "glm-5.3" => Some("zai-glm-5-3"),
        "zai-glm-5.3-flash" | "glm-5.3-flash" => Some("zai-glm-5-3-flash"),
        "zai-glm-5.2" | "glm-5.2" => Some("zai-glm-5-2"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use busbar_core::ClientFormat;
    use busbar_providers::registry::{AuthScheme, ProviderFormat};

    use super::*;
    use crate::{ExecBody, ExecRequest, Upstream};
    use serde_json::json;

    fn req(url: &str, provider: &str, lane: Option<&str>, body: Value) -> ExecRequest {
        let mut conn_data = serde_json::Map::new();
        if let Some(lane) = lane {
            conn_data.insert("usageLane".into(), Value::String(lane.into()));
        }
        conn_data.insert("allowPrivateNetworking".into(), Value::Bool(true));
        ExecRequest {
            provider: provider.into(),
            model: "mistral-large".into(),
            upstream: Upstream {
                url: format!("{url}/chat/completions"),
                format: ProviderFormat::OpenAi,
                auth_header: None,
                auth_scheme: AuthScheme::Bearer,
                headers: Vec::new(),
            },
            credential: "key".into(),
            body,
            stream: false,
            client_format: ClientFormat::Chat,
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            connection_id: String::new(),
            auth_type: String::new(),
            api_key_id: String::new(),
            session_id: String::new(),
            conn_data,
            proxy_url: None,
            started: Instant::now(),
        }
    }

    // go: internal/proxy/executor/mistral_vibe_test.go::TestForwardMistralRewritesAndSnapsOnVibeLane
    #[tokio::test]
    async fn vibe_executor_rewrites_and_retries_unsupported_effort() {
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = bodies.clone();
        let server = crate::go_tests::support::mock(move |n, request| {
            seen.lock().unwrap().push(request.body.clone());
            if n == 1 {
                return crate::go_tests::support::Reply::new(422, r#"{"error":{"message":"reasoning_effort 'medium' is not supported. Supported: 'none', 'high'"}}"#)
                    .header("content-type", "application/json");
            }
            crate::go_tests::support::Reply::new(200, r#"{"choices":[{"message":{"content":[{"type":"text","text":"ok"}]},"finish_reason":"stop"}]}"#)
                .header("content-type", "application/json")
        }).await;
        let request = req(&server.url, "mistral", Some("vibe"), json!({"model":"mistral-large","reasoning_effort":"medium","max_tokens":10,"messages":[{"role":"user","content":"hi"}]}));
        let response = MistralExecutor.execute(request).await.unwrap();
        let sent = bodies.lock().unwrap();
        assert_eq!(sent.len(), 2);
        let first: Value = serde_json::from_slice(&sent[0]).unwrap();
        let second: Value = serde_json::from_slice(&sent[1]).unwrap();
        assert_eq!(first["model"], "mistral-large-4");
        assert_eq!(second["reasoning_effort"], "high");
        let ExecBody::Buffered(body) = response.body else { panic!("expected JSON completion") };
        let output: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(output["choices"][0]["message"]["content"], "ok");
    }

    // go: internal/proxy/executor/mistral_vibe_call_source_test.go::TestNormalizeMistralVibeRequestFillsCallSource
    #[test]
    fn vibe_fills_call_source() {
        for (name, body) in [
            ("absent", json!({"model":"glm-5.3","messages":[]})),
            ("empty", json!({"model":"glm-5.3","metadata":{"call_source":""},"messages":[]})),
            ("responses shape", json!({"model":"glm-5.3","input":"hi"})),
        ] {
            let mut chat = body;
            normalize_vibe_body(&mut chat);
            let metadata = chat["metadata"].as_object().unwrap_or_else(|| panic!("{name}: metadata missing entirely: {chat}"));
            assert_eq!(metadata["call_source"], "vibe_code", "{name}");
        }
    }

    // go: internal/proxy/executor/mistral_vibe_call_source_test.go::TestNormalizeMistralVibeRequestPreservesClientCallSource
    #[test]
    fn vibe_preserves_client_call_source() {
        let mut chat = json!({"model":"glm-5.3","metadata":{"call_source":"my_app"},"messages":[]});
        normalize_vibe_body(&mut chat);
        assert_eq!(chat["metadata"]["call_source"], "my_app", "explicit call_source overwritten");

        let mut chat = json!({"model":"glm-5.3","metadata":"not-an-object","messages":[]});
        normalize_vibe_body(&mut chat);
        assert_eq!(chat["metadata"], "not-an-object", "non-object metadata rewritten");
    }

    async fn sent_body(lane: &str) -> Value {
        let seen = Arc::new(Mutex::new(None));
        let capture = seen.clone();
        let server = crate::go_tests::support::mock(move |_, request| {
            *capture.lock().unwrap() = Some(request.body.clone());
            crate::go_tests::support::Reply::new(200, r#"{"choices":[{"message":{"content":"ok"},"finish_reason":"stop"}]}"#)
                .header("content-type", "application/json")
        }).await;
        let request = req(&server.url, "mistral", Some(lane), json!({"model":"mistral-large","messages":[{"role":"user","content":"hi"}]}));
        MistralExecutor.execute(request).await.expect("ForwardMistral");
        let sent = seen.lock().unwrap().clone().expect("upstream saw a request");
        serde_json::from_slice(&sent).unwrap_or_else(|_| panic!("upstream body not JSON: {}", String::from_utf8_lossy(&sent)))
    }

    // go: internal/proxy/executor/mistral_vibe_call_source_test.go::TestForwardMistralSendsCallSourceOnVibeLane
    #[tokio::test]
    async fn vibe_lane_sends_call_source() {
        let sent = sent_body("vibe").await;
        assert_eq!(sent["metadata"]["call_source"], "vibe_code", "upstream body: {sent}");
    }

    // go: internal/proxy/executor/mistral_vibe_call_source_test.go::TestForwardMistralSendsNoCallSourceOnAPILane
    #[tokio::test]
    async fn api_lane_sends_no_call_source() {
        let sent = sent_body("api").await;
        assert!(!sent.to_string().contains("call_source"), "API lane must carry no call_source: {sent}");
    }

    // go: internal/proxy/executor/mistral_vibe_test.go::TestForwardMistralLeavesAPILaneUntouched
    #[tokio::test]
    async fn api_lane_keeps_request_body_unchanged() {
        let seen = Arc::new(Mutex::new(None));
        let capture = seen.clone();
        let server = crate::go_tests::support::mock(move |_, request| {
            *capture.lock().unwrap() = Some(request.body.clone());
            crate::go_tests::support::Reply::new(200, r#"{"choices":[{"message":{"content":"plain"},"finish_reason":"stop"}]}"#)
                .header("content-type", "application/json")
        }).await;
        let body = json!({"model":"glm-5.3","store":true,"max_tokens":10,"messages":[]});
        let request = req(&server.url, "mistral", Some("api"), body.clone());
        MistralExecutor.execute(request).await.unwrap();
        let sent: Value = serde_json::from_slice(seen.lock().unwrap().as_ref().unwrap()).unwrap();
        assert_eq!(sent, body);
    }

    #[test]
    fn vibe_resolves_aliases_and_flattens_tool_completion() {
        let mut request = json!({"model":"glm-5.3","messages":[{"role":"tool"}]});
        normalize_vibe_body(&mut request);
        assert_eq!(request["model"], "zai-glm-5-3");
        let normalized = normalize_completion(br#"{"choices":[{"finish_reason":"stop","message":{"content":[{"type":"thinking","thinking":[{"text":"hmm"}]},{"type":"text","text":"one "},{"type":"text","text":"two"}],"tool_calls":[{"id":"1"}]}}]}"#);
        let value: Value = serde_json::from_slice(&normalized).unwrap();
        assert_eq!(value["choices"][0]["message"]["content"], "one two");
        assert_eq!(value["choices"][0]["message"]["reasoning_content"], "hmm");
        assert_eq!(value["choices"][0]["finish_reason"], "tool_calls");
    }

    // go: internal/proxy/executor/mistral_vibe_test.go::TestNormalizeMistralVibeRequest
    #[test]
    fn vibe_request_matches_go_contract() {
        let mut body = json!({"model":"glm-5.3","store":true,"stream":true,"max_completion_tokens":222,"seed":17,"user":"u-1","messages":[{"role":"assistant","content":"hi","reasoning_content":"hidden","index":3},{"role":"tool","content":"result"}],"tools":[{"type":"function","function":{"name":"lookup"}}]});
        normalize_vibe_body(&mut body);
        assert_eq!(body["model"], "zai-glm-5-3");
        assert!(body.get("store").is_none());
        assert!(body.get("user").is_none());
        assert_eq!(body["random_seed"], 17);
        assert!(body.get("seed").is_none());
        assert_eq!(body["max_tokens"], 222);
        assert!(body.get("max_completion_tokens").is_none());
        assert_eq!(body["reasoning_effort"], "high");
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert!(body["messages"][0].get("reasoning_content").is_none());
        assert!(body["messages"][0].get("index").is_none());
    }

    // go: internal/proxy/executor/mistral_vibe_test.go::TestNormalizeMistralVibeRequestDefaultBudget
    #[test]
    fn vibe_request_uses_model_specific_default_budget() {
        for (model, budget) in [("glm-5.3", 131072), ("mistral-large-4", 32768)] {
            let mut body = json!({"model":model,"messages":[]});
            normalize_vibe_body(&mut body);
            assert_eq!(body["max_tokens"], budget);
        }
    }

    // go: internal/proxy/executor/mistral_vibe_test.go::TestNormalizeMistralVibeResponsesShape
    #[test]
    fn vibe_responses_shape_only_removes_store_and_normalizes_model() {
        let mut body = json!({"model":"glm-5.3","store":true,"input":"hi","reasoning":{"effort":"low"}});
        normalize_vibe_body(&mut body);
        assert_eq!(body["model"], "zai-glm-5-3");
        assert!(body.get("store").is_none());
        assert!(body.get("max_tokens").is_none());
    }

    // go: internal/proxy/executor/mistral_vibe_test.go::TestNormalizeMistralVibeCompletion
    #[test]
    fn vibe_completion_flattens_content_and_repairs_tool_finish() {
        let normalized = normalize_completion(br#"{"choices":[{"finish_reason":"stop","message":{"content":[{"type":"thinking","thinking":[{"text":"let me think"}]},{"type":"text","text":"done "},{"type":"text","text":"now"}],"tool_calls":[{"id":"1"}]}}]}"#);
        let value: Value = serde_json::from_slice(&normalized).unwrap();
        assert_eq!(value["choices"][0]["message"]["content"], "done now");
        assert_eq!(value["choices"][0]["message"]["reasoning_content"], "let me think");
        assert_eq!(value["choices"][0]["finish_reason"], "tool_calls");
    }

    // go: internal/proxy/executor/mistral_vibe_test.go::TestMistralVibeStreamPatcher
    #[tokio::test]
    async fn vibe_stream_patcher_flattens_and_repairs() {
        let raw = b"data: {\"choices\":[{\"delta\":{\"content\":[{\"type\":\"thinking\",\"thinking\":[{\"text\":\"hmm\"}]},{\"type\":\"text\",\"text\":\"hi\"}],\"tool_calls\":[{\"index\":0}]},\"finish_reason\":\"\"}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let stream = Box::pin(futures::stream::iter([Ok(bytes::Bytes::from_static(raw))]));
        let output = futures::StreamExt::collect::<Vec<_>>(patch_stream(stream)).await;
        let output = output.into_iter().map(Result::unwrap).collect::<Vec<_>>().concat();
        let output = String::from_utf8(output).unwrap();
        let chunks: Vec<Value> = output
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|payload| serde_json::from_str(payload).ok())
            .collect();
        assert_eq!(chunks.len(), 2, "{output}");
        let delta = &chunks[0]["choices"][0]["delta"];
        assert_eq!(delta["content"], "hi", "flattened delta = {delta}");
        assert_eq!(delta["reasoning_content"], "hmm", "flattened delta = {delta}");
        assert_eq!(chunks[1]["choices"][0]["finish_reason"], "tool_calls", "terminal finish reason was not repaired: {output}");
        assert!(output.ends_with("data: [DONE]\n\n"), "{output}");
    }

    // go: internal/proxy/executor/mistral_vibe_test.go::TestSnapMistralVibeReasoningEffort
    #[test]
    fn vibe_effort_snapping_handles_supported_and_disabled_levels() {
        let body = json!({"model":"mistral-large","reasoning_effort":"medium","messages":[]});
        let adjusted = snap_vibe_reasoning_effort(&body, br#"{"error":{"message":"reasoning_effort 'medium' is not supported. Supported: 'none', 'high'"}}"#).unwrap();
        assert_eq!(adjusted["reasoning_effort"], "high");
        let body = json!({"model":"mistral-large-2512","reasoning_effort":"low"});
        let adjusted = snap_vibe_reasoning_effort(&body, br#"{"error":{"message":"reasoning_effort is not enabled for this model"}}"#).unwrap();
        assert!(adjusted.get("reasoning_effort").is_none());
    }

    #[test]
    fn vibe_repairs_chat_fields_and_adds_usage_label() {
        let mut body = json!({"model":"glm-4.7","stream":true,"store":false,"seed":7,"max_completion_tokens":200,"tools":[],
            "metadata":{},"messages":[{"role":"assistant","reasoning_content":"thought","index":0},{"role":"tool"}]});
        normalize_vibe_body(&mut body);
        assert_eq!(body["max_tokens"], 200);
        assert_eq!(body["random_seed"], 7);
        assert_eq!(body["metadata"]["call_source"], "vibe_code");
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["reasoning_effort"], "high");
        assert!(body["messages"][0].get("reasoning_content").is_none());
        assert!(body.get("store").is_none());
    }
}
