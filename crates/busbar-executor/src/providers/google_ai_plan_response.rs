use http::HeaderMap;
use busbar_core::Error;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Default)]
struct OpenStep {
    kind: String,
    signature: String,
    id: String,
    name: String,
    arguments: String,
}

pub(super) struct InteractionFold {
    model: String,
    id: String,
    open: BTreeMap<usize, OpenStep>,
    parts: Vec<Value>,
    pending_thoughts: Vec<String>,
    usage: Option<Value>,
    finish_reason: Option<String>,
    pub completed: bool,
    pub(super) failure: Option<(u16, String)>,
}

impl InteractionFold {
    pub(super) fn new(model: &str) -> Self {
        Self {
            model: model.to_owned(),
            id: format!("gaip-{}", chrono::Utc::now().timestamp_millis()),
            open: BTreeMap::new(),
            parts: Vec::new(),
            pending_thoughts: Vec::new(),
            usage: None,
            finish_reason: None,
            completed: false,
            failure: None,
        }
    }

    pub(super) fn feed(&mut self, event: &Value) -> Option<Value> {
        match event
            .get("event_type")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "step.start" => {
                let index = event.get("index").and_then(Value::as_u64)? as usize;
                let step = event.get("step")?;
                let kind = match step.get("type").and_then(Value::as_str)? {
                    "thought" => "thought",
                    "model_output" => "text",
                    "function_call" => "call",
                    _ => return None,
                };
                let mut open = OpenStep {
                    kind: kind.to_owned(),
                    signature: text(step, "signature"),
                    id: text(step, "id"),
                    name: text(step, "name"),
                    ..Default::default()
                };
                if kind == "call"
                    && let Some(arguments) = step.get("arguments")
                {
                    open.arguments = arguments.to_string();
                }
                self.open.insert(index, open);
                let content_key = if kind == "thought" {
                    "summary"
                } else {
                    "content"
                };
                let parts = step.get(content_key).and_then(Value::as_array)?;
                let mut emitted = Vec::new();
                for part in parts {
                    let text = text(part, "text");
                    if !text.is_empty() {
                        let emitted_part = json!({"text":text,"thought":kind == "thought"});
                        self.parts.push(emitted_part.clone());
                        emitted.push(emitted_part);
                    }
                }
                (!emitted.is_empty()).then(|| self.chunk(emitted, None))
            }
            "step.delta" => {
                let index = event.get("index").and_then(Value::as_u64)? as usize;
                let delta = event.get("delta")?;
                let delta_type = text(delta, "type");
                let kind = match delta_type.as_str() {
                    "text" => "text",
                    "arguments_delta" => "call",
                    "thought_summary" | "thought_signature" => "thought",
                    _ => return None,
                };
                let open = self.open.entry(index).or_insert_with(|| OpenStep {
                    kind: kind.into(),
                    ..Default::default()
                });
                match delta_type.as_str() {
                    "text" if open.kind == "text" => {
                        let text = text(delta, "text");
                        if text.is_empty() {
                            return None;
                        }
                        let part = json!({"text":text});
                        self.parts.push(part.clone());
                        Some(self.chunk(vec![part], None))
                    }
                    "arguments_delta" if open.kind == "call" => {
                        open.arguments.push_str(&text(delta, "arguments"));
                        None
                    }
                    "thought_signature" if open.kind != "text" => {
                        open.signature = text(delta, "signature");
                        None
                    }
                    "thought_summary" if open.kind == "thought" => {
                        let part = delta.get("content")?;
                        let text = text(part, "text");
                        if text.is_empty() {
                            return None;
                        }
                        let part = json!({"text":text,"thought":true});
                        self.parts.push(part.clone());
                        Some(self.chunk(vec![part], None))
                    }
                    _ => None,
                }
            }
            "step.stop" => {
                let index = event.get("index").and_then(Value::as_u64)? as usize;
                let step = self.open.remove(&index)?;
                match step.kind.as_str() {
                    "thought" if real_signature(&step.signature) => {
                        self.pending_thoughts.push(step.signature)
                    }
                    "call" => {
                        let args = serde_json::from_str::<Value>(&step.arguments)
                            .unwrap_or_else(|_| json!({}));
                        let mut signature = String::from("gaip1:");
                        signature.push_str(&self.pending_thoughts.join(","));
                        signature.push(':');
                        signature.push_str(&step.signature);
                        self.pending_thoughts.clear();
                        let part = json!({"functionCall":{"id":step.id,"name":step.name,"args":args},"thoughtSignature":signature});
                        self.parts.push(part.clone());
                        return Some(self.chunk(vec![part], None));
                    }
                    _ => {}
                }
                None
            }
            "interaction.completed" => {
                let interaction = event.get("interaction").unwrap_or(&Value::Null);
                let status = text(interaction, "status");
                let finish = match status.as_str() {
                    "completed" | "requires_action" => "STOP",
                    "incomplete" => "MAX_TOKENS",
                    _ => {
                        self.failure = interaction.get("error").map(rpc_error).or_else(|| {
                            Some((
                                502,
                                format!("Google AI plan interaction ended with status {status:?}"),
                            ))
                        });
                        return None;
                    }
                };
                if let Some(usage) = interaction.get("usage") {
                    self.usage = Some(json!({
                        "promptTokenCount":usage.get("total_input_tokens").and_then(Value::as_u64).unwrap_or(0),
                        "cachedContentTokenCount":usage.get("total_cached_tokens").and_then(Value::as_u64).unwrap_or(0),
                        "candidatesTokenCount":usage.get("total_output_tokens").and_then(Value::as_u64).unwrap_or(0),
                        "thoughtsTokenCount":usage.get("total_thought_tokens").and_then(Value::as_u64).unwrap_or(0),
                        "totalTokenCount":usage.get("total_tokens").and_then(Value::as_u64).unwrap_or(0),
                    }));
                }
                for signature in self.pending_thoughts.drain(..) {
                    let part = json!({"thoughtSignature":signature});
                    self.parts.push(part);
                }
                self.finish_reason = Some(finish.into());
                self.completed = true;
                Some(self.chunk(Vec::new(), self.finish_reason.as_deref()))
            }
            "error" => {
                self.failure = event
                    .get("error")
                    .map(rpc_error)
                    .or_else(|| Some((502, "Google AI plan stream error".into())));
                None
            }
            _ => None,
        }
    }

    fn chunk(&self, parts: Vec<Value>, finish: Option<&str>) -> Value {
        let mut candidate = json!({"content":{"role":"model","parts":parts},"index":0});
        if let Some(finish) = finish {
            candidate["finishReason"] = json!(finish);
        }
        let mut chunk =
            json!({"candidates":[candidate],"modelVersion":self.model,"responseId":self.id});
        if let Some(usage) = &self.usage {
            chunk["usageMetadata"] = usage.clone();
        }
        chunk
    }
}

fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn real_signature(value: &str) -> bool {
    !value.is_empty()
        && value != "skip_thought_signature_validator"
        && value != busbar_translator::gemini::DEFAULT_THINKING_SIGNATURE
        && !value.starts_with("gaip1:")
}

fn rpc_error(error: &Value) -> (u16, String) {
    let status = error
        .get("code")
        .and_then(Value::as_u64)
        .filter(|code| (400..=599).contains(code))
        .map(|code| code as u16)
        .or_else(|| match text(error, "code").as_str() {
            "INVALID_ARGUMENT" | "FAILED_PRECONDITION" => Some(400),
            "UNAUTHENTICATED" => Some(401),
            "PERMISSION_DENIED" => Some(403),
            "NOT_FOUND" => Some(404),
            "RESOURCE_EXHAUSTED" => Some(429),
            "INTERNAL" => Some(500),
            "UNAVAILABLE" => Some(503),
            "DEADLINE_EXCEEDED" => Some(504),
            _ => None,
        })
        .unwrap_or(502);
    let message = text(error, "message");
    (
        status,
        if message.is_empty() {
            "Google AI plan stream error".into()
        } else {
            message
        },
    )
}

pub(super) fn fold_nonstream(body: &[u8], model: &str) -> Result<Vec<u8>, Error> {
    let mut parser = busbar_core::sse::SseParser::new();
    let mut fold = InteractionFold::new(model);
    let events = parser.push(body).into_iter().chain(parser.finish());
    for event in events {
        if let Ok(value) = serde_json::from_str::<Value>(&event.data) {
            let _ = fold.feed(&value);
            if let Some((status, message)) = fold.failure.take() {
                return Err(Error::Upstream {
                    status,
                    body: message,
                });
            }
        }
    }
    if !fold.completed {
        return Err(Error::Upstream {
            status: 502,
            body: "google-ai-plan: stream ended before the interaction completed".into(),
        });
    }
    let mut merged: Vec<Value> = Vec::new();
    for part in fold.parts.clone() {
        if let (Some(last), Some(text)) =
            (merged.last_mut(), part.get("text").and_then(Value::as_str))
            && last.get("text").and_then(Value::as_str).is_some()
            && last.get("thought") == part.get("thought")
        {
            let mut combined = last
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            combined.push_str(text);
            last["text"] = json!(combined);
            continue;
        }
        merged.push(part);
    }
    let mut response = fold.chunk(merged, fold.finish_reason.as_deref().or(Some("STOP")));
    if let Some(usage) = fold.usage {
        response["usageMetadata"] = usage;
    }
    serde_json::to_vec(&response).map_err(Into::into)
}

pub(super) fn permission_propagation(body: &[u8]) -> bool {
    String::from_utf8_lossy(body)
        .to_ascii_lowercase()
        .contains("propagation of the new permission may take a few minutes")
}

fn retry_delay_ms(error: &Value, headers: &HeaderMap) -> u64 {
    if let Some(delay) = error
        .get("details")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|detail| {
            detail
                .get("@type")
                .and_then(Value::as_str)
                .is_some_and(|kind| kind.ends_with("google.rpc.RetryInfo"))
        })
        .find_map(|detail| detail.get("retryDelay").and_then(Value::as_str))
        .and_then(|value| value.strip_suffix('s'))
        .and_then(|value| value.parse::<f64>().ok())
    {
        return (delay * 1000.0).max(0.0) as u64;
    }
    headers
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0)
        * 1000
}

pub(super) fn classify_status_error(
    status: u16,
    body: &[u8],
    headers: &HeaderMap,
) -> (u16, String) {
    let parsed = serde_json::from_slice::<Value>(body).unwrap_or(Value::Null);
    let envelope = parsed
        .as_array()
        .and_then(|items| items.first())
        .unwrap_or(&parsed);
    let error = envelope.get("error").unwrap_or(envelope);
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .filter(|message| !message.is_empty())
        .or_else(|| error.as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| String::from_utf8_lossy(body).into_owned());
    let lowered = message.to_ascii_lowercase();
    let retry_ms = retry_delay_ms(error, headers);
    let details = error.get("details").and_then(Value::as_array);
    let quota_value = details
        .into_iter()
        .flatten()
        .filter(|detail| {
            detail
                .get("@type")
                .and_then(Value::as_str)
                .is_some_and(|kind| kind.ends_with("google.rpc.QuotaFailure"))
        })
        .flat_map(|detail| {
            detail
                .get("violations")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
        .find_map(|violation| {
            let id = violation
                .get("quotaId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            violation
                .get("quotaValue")
                .and_then(|value| {
                    value
                        .as_str()
                        .and_then(|value| value.parse::<u64>().ok())
                        .or_else(|| value.as_u64())
                })
                .map(|value| (id.to_ascii_lowercase(), value))
        });
    let monthly = lowered.contains("breached your monthly") || lowered.contains("breached today's");
    let unavailable = quota_value.as_ref().is_some_and(|(id, value)| {
        *value == 0 && (id.contains("month") || id.contains("perday") || id.contains("week"))
    });
    let allowance = monthly
        || quota_value.as_ref().is_some_and(|(id, _)| {
            id.contains("month")
                || id.contains("per30days")
                || id.contains("week")
                || id.contains("perday")
        })
        || retry_ms >= 300_000;
    match status {
        429 if unavailable => (400, "This model or feature isn't available on the Google AI Ultra plan. Switch to another Gemini model.".into()),
        429 if allowance => {
            let mut message = "You've reached your monthly Google AI Ultra plan allowance in third-party apps. Every plan model shares it.".to_owned();
            if retry_ms >= 300_000 { message.push_str(&format!(" It resets in about {}s.", retry_ms / 1000)); }
            (429, message)
        }
        429 if monthly => (429, "You've reached your monthly Google AI Ultra plan allowance in third-party apps. Every plan model shares it.".into()),
        429 => (429, format!("Google is limiting requests right now: {message}")),
        403 if lowered.contains("insufficient authentication scopes") || lowered.contains("access_token_scope_insufficient") => (403, "The Google AI Ultra plan access was not granted for this Google account. Reconnect and approve access.".into()),
        403 if lowered.contains("propagation of the new permission may take a few minutes") => (503, "Google is still enabling the Google AI Ultra plan for this account. Try again in a minute.".into()),
        403 if !lowered.contains("service_disabled") && !lowered.contains("oauth client is not authorized") => (403, "This Google account doesn't have an eligible Google AI Ultra plan (https://ai.dev/ultra).".into()),
        400 if lowered.contains("not supported for per-user quota") || lowered.contains("isn't supported for this request") || lowered.contains("aren't supported for this request") => (400, "This model or feature isn't available on the Google AI Ultra plan. Switch to another Gemini model.".into()),
        400 if lowered.contains("location is not supported") || lowered.contains("not available in your current location") => (400, format!("Gemini API access isn't available in your region ({message})")),
        _ => (status, if message.is_empty() { format!("HTTP {status}") } else { message }),
    }
}
