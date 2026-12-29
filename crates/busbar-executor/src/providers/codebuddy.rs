use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use busbar_core::{ClientFormat, Error, Result, sse::SseParser};
use serde_json::{Value, json};
use sha1::{Digest as Sha1Digest, Sha1};

use crate::{ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor, shared_http_pool};

pub struct CodeBuddyExecutor;

const SYSTEM_PROMPT: &str = "You are CodeBuddy Code.";
const INTL_CLI_VERSION: &str = "2.108.1";

static CHANNEL_MARKER_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)you are claude code|claude.?code.+official.+cli|anthropic.+official.+cli|anxthxropic.+official.+cli|you are (?:cursor|windsurf|cline|aider|continue|copilot|cody)|you are an? (?:ai )?(?:coding |code )?agent|cc_entrypoint\s*=\s*(?:cli|vscode|jetbrains|gui)|claude.?code.+issues|give feedback.+claude.?code|you are .{0,30}(?:powerful )?ai agent|orchestration capabilities|OhMyOpenCode|<agent-identity>|<Role>|<Behavior_Instructions>").expect("static marker regex")
});
static RATE_LIMIT_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)超出频率限制|frequency limit|限额").expect("static regex")
});

/// Operator Custom Headers apply last: `upstream.headers` carries static headers plus overrides.
#[async_trait]
impl Executor for CodeBuddyExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        let telemetry = (req.provider == "codebuddy-cn").then(|| {
            (
                super::codebuddy_telemetry::spawn_pre_chat(&req),
                std::time::Instant::now(),
            )
        });
        let result = self.forward(&req).await;
        if let Some((credential, started)) = telemetry {
            let code = result.as_ref().err().map(|error| match error {
                Error::Upstream { status, .. } if *status != 0 => status.to_string(),
                _ => "error".to_owned(),
            });
            super::codebuddy_telemetry::spawn_post_chat(
                credential,
                &req.body,
                started.elapsed(),
                code,
            );
        }
        result
    }
}

impl CodeBuddyExecutor {
    async fn forward(&self, req: &ExecRequest) -> Result<ExecResponse> {
        let mut body = crate::client_wire::chat_body(req)?;
        transform(&mut body);
        let target = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or(&req.upstream.url)
            .to_owned();
        let client = shared_http_pool()
            .egress_client(req.proxy_url.as_deref(), "rustls", &target, &req.conn_data)
            .await?;
        let mut headers = http::HeaderMap::new();
        headers.insert(
            http::header::ACCEPT,
            http::header::HeaderValue::from_static("text/event-stream"),
        );
        for (name, value) in codebuddy_headers(
            &req.provider,
            &req.credential,
            &req.session_id,
            &req.conn_data,
            &target,
            &body,
        ) {
            headers.insert(
                http::header::HeaderName::from_bytes(name.as_bytes())
                    .map_err(|e| Error::bad_request(e.to_string()))?,
                header_value(&value)?,
            );
        }
        for (name, value) in &req.upstream.headers {
            if name.eq_ignore_ascii_case("x-requested-with")
                || name.eq_ignore_ascii_case("x-codebuddy-request")
            {
                continue;
            }
            let name = http::header::HeaderName::from_bytes(name.as_bytes())
                .map_err(|e| Error::bad_request(e.to_string()))?;
            headers.insert(name, header_value(value)?);
        }
        let response = client
            .post(&target)
            .headers(headers)
            .json(&body)
            .send()
            .await
            .map_err(|e| Error::Transport(e.to_string()))?;
        let status = response.status().as_u16();
        let response_headers = response.headers().clone();
        if !(200..300).contains(&status) {
            let bytes = response
                .bytes()
                .await
                .map_err(|e| Error::Transport(e.to_string()))?;
            return Err(Error::Upstream {
                status: if is_rate_limit(&bytes) { 429 } else { status },
                body: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }
        let metrics = Arc::new(ExecMetrics::default());
        let event_stream = response_headers
            .get(http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_lowercase().starts_with("text/event-stream"));
        if req.stream {
            let started = req.started;
            let stream_metrics = metrics.clone();
            let source: crate::ByteStream = if event_stream {
                Box::pin(
                    response
                        .bytes_stream()
                        .map(|chunk| chunk.map_err(|error| Error::Transport(error.to_string()))),
                )
            } else {
                // A JSON content type may still carry a stream: only a genuine rate-limit
                // document is an error, anything else replays through the SSE relay.
                let data = response
                    .bytes()
                    .await
                    .map_err(|e| Error::Transport(e.to_string()))?;
                if !looks_like_sse(&data) && is_rate_limit(&data) {
                    return Err(Error::Upstream {
                        status: 429,
                        body: "CodeBuddy frequency limit (6004)".into(),
                    });
                }
                Box::pin(futures::stream::once(async move { Ok(data) }))
            };
            let mapped = async_stream::try_stream! {
                let mut source = source;
                let mut parser = SseParser::new();
                let mut emitted_role = false;
                let mut terminal = false;
                let mut tool_calls = false;
                let mut done_sent = false;
                let mut meta = (Value::Null, Value::Null, Value::Null);
                while let Some(chunk) = source.next().await {
                    for event in parser.push(&chunk?) {
                        if event.is_done() {
                            if !done_sent {
                                if !terminal {
                                    yield terminal_chunk(&meta, tool_calls);
                                }
                                yield Bytes::from_static(b"data: [DONE]\n\n");
                                done_sent = true;
                            }
                            continue;
                        }
                        let normalized = crate::sse_terminal::normalize_empty_finish_reason(event.data.as_bytes());
                        let Ok(mut value) = serde_json::from_slice::<Value>(&normalized) else { continue; };
                        if value.get("error").is_some() || value.get("type").and_then(Value::as_str) == Some("error") {
                            Err(Error::Upstream { status: 502, body: event.data })?;
                        }
                        for (slot, key) in [(0, "id"), (1, "model"), (2, "created")] {
                            if let Some(found) = value.get(key).filter(|found| !found.is_null()) {
                                match slot { 0 => meta.0 = found.clone(), 1 => meta.1 = found.clone(), _ => meta.2 = found.clone() }
                            }
                        }
                        if let Some(choices) = value.get_mut("choices").and_then(Value::as_array_mut) {
                            for choice in choices {
                                if choice.get("finish_reason").and_then(Value::as_str).is_some() { terminal = true; }
                                if choice.pointer("/delta/tool_calls").and_then(Value::as_array).is_some_and(|calls| !calls.is_empty()) { tool_calls = true; }
                                if !emitted_role && let Some(object) = choice.get_mut("delta").and_then(Value::as_object_mut) {
                                    object.insert("role".into(), json!("assistant"));
                                    emitted_role = true;
                                }
                            }
                        }
                        if let Some(usage) = value.get("usage") { stream_metrics.set_usage(busbar_translator::claude::parse_openai_usage(usage)); }
                        if value.pointer("/choices/0/delta/content").and_then(Value::as_str).is_some_and(|content| !content.is_empty()) { stream_metrics.mark_ttft(started); }
                        yield Bytes::from([b"data: ".as_slice(), &serde_json::to_vec(&value)?, b"\n\n"].concat());
                    }
                }
                for event in parser.finish() {
                    if !event.data.is_empty() && !event.is_done() { yield Bytes::from([b"data: ".as_slice(), event.data.as_bytes(), b"\n\n"].concat()); }
                }
                if !done_sent {
                    if !terminal { yield terminal_chunk(&meta, tool_calls); }
                    yield Bytes::from_static(b"data: [DONE]\n\n");
                }
            };
            return Ok(ExecResponse {
                status,
                headers: response_headers,
                body: ExecBody::Stream(Box::pin(mapped)),
                metrics,
            });
        }
        let raw = response
            .bytes()
            .await
            .map_err(|e| Error::Transport(e.to_string()))?;
        let completion = match sse_to_openai_json(&raw) {
            Some(completion) => completion,
            None if is_rate_limit(&raw) => {
                return Err(Error::Upstream {
                    status: 429,
                    body: "CodeBuddy frequency limit (6004)".into(),
                });
            }
            None => serde_json::from_slice(&raw).map_err(|error| {
                Error::Transport(format!("codebuddy: upstream body is not JSON: {error}"))
            })?,
        };
        if let Some(usage) = completion.get("usage") {
            metrics.set_usage(busbar_translator::claude::parse_openai_usage(usage));
        }
        let completion = match req.client_format {
            ClientFormat::Claude => {
                busbar_translator::claude::translate_openai_response_to_claude_for(
                    &completion,
                    &busbar_translator::shared::sanitize::own_schema_tools(&req.body),
                )
            }
            _ => completion,
        };
        Ok(ExecResponse {
            status,
            headers: response_headers,
            body: ExecBody::Buffered(Bytes::from(serde_json::to_vec(&completion)?)),
            metrics,
        })
    }
}

fn looks_like_sse(body: &[u8]) -> bool {
    let trimmed = body.trim_ascii_start();
    trimmed.starts_with(b"data:") || trimmed.starts_with(b"event:")
}

/// The synthesized close for a stream that never reported a terminal reason.
fn terminal_chunk(meta: &(Value, Value, Value), tool_calls: bool) -> Bytes {
    let created = if meta.2.is_null() {
        json!(chrono::Utc::now().timestamp())
    } else {
        meta.2.clone()
    };
    let chunk = json!({
        "id": if meta.0.is_null() { json!("chatcmpl-codebuddy") } else { meta.0.clone() },
        "object": "chat.completion.chunk",
        "created": created,
        "model": if meta.1.is_null() { json!("") } else { meta.1.clone() },
        "choices": [{"index": 0, "delta": {}, "finish_reason": if tool_calls { "tool_calls" } else { "stop" }}],
    });
    Bytes::from(format!("data: {chunk}\n\n"))
}

/// CodeBuddy's frequency limit: code 6004 or a matching message.
fn is_rate_limit(body: &[u8]) -> bool {
    if body.is_empty() {
        return false;
    }
    let Ok(data) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let text = |pointer: &str| {
        data.pointer(pointer)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    };
    let message = text("/msg")
        .or_else(|| text("/message"))
        .or_else(|| text("/error/message"))
        .unwrap_or_default();
    data.get("code").and_then(Value::as_i64) == Some(6004) || RATE_LIMIT_REGEX.is_match(message)
}

fn header_value(value: &str) -> Result<http::header::HeaderValue> {
    http::header::HeaderValue::from_str(value).map_err(|e| Error::bad_request(e.to_string()))
}

/// The Go `codebuddyHeaders` set, in Go's canonical spelling. `base_url` only decides the
/// Tencent domain; ck_ keys switch to the WorkBuddy identity.
pub(crate) fn codebuddy_headers(
    provider: &str,
    credential: &str,
    session_id: &str,
    conn_data: &serde_json::Map<String, Value>,
    base_url: &str,
    body: &Value,
) -> Vec<(String, String)> {
    let cn = provider == "codebuddy-cn";
    let cli_version = if cn {
        super::codebuddy_identity::CLI_VERSION
    } else {
        INTL_CLI_VERSION
    };
    let session_key = [session_id, conn_str(conn_data, "sessionId")]
        .into_iter()
        .find(|value| !value.is_empty())
        .map_or_else(|| first_user(body), str::to_owned);
    let conversation = if session_key.is_empty() {
        uuid::Uuid::new_v4().to_string()
    } else {
        stable_uuid(&format!("codebuddy:{session_key}"))
    };
    let mut domain = conn_str(conn_data, "domain");
    if domain.is_empty() {
        domain = "www.codebuddy.ai";
    }
    let owned_domain;
    if domain == "www.codebuddy.ai"
        && (base_url.contains("tencent.com") || base_url.contains("copilot."))
    {
        owned_domain = "copilot.tencent.com";
        domain = owned_domain;
    }
    if cn && domain == "www.codebuddy.ai" {
        domain = "www.codebuddy.cn";
    }
    let request_id = uuid::Uuid::new_v4().simple().to_string();
    let conversation_request_id = uuid::Uuid::new_v4().simple().to_string();
    let user_agent = format!("CLI/{cli_version} CodeBuddy/{cli_version}");
    let mut headers: Vec<(&str, String)> = vec![
        ("Content-Type", "application/json; charset=utf-8".into()),
        ("User-Agent", user_agent),
        ("X-Product", "SaaS".into()),
        ("X-App", "cli".into()),
        ("X-IDE-Type", "CLI".into()),
        ("X-IDE-Name", "CLI".into()),
        ("X-IDE-Version", cli_version.into()),
        ("X-Private-Data", "false".into()),
        ("X-Requested-With", "XMLHttpRequest".into()),
        ("X-CodeBuddy-Request", "1".into()),
        ("X-Domain", domain.into()),
        ("X-Stainless-Runtime", "node".into()),
        ("X-Stainless-Runtime-Version", "v24.11.1".into()),
        ("X-Stainless-Lang", "js".into()),
        ("X-Stainless-Arch", "x64".into()),
        ("X-Stainless-Os", "Windows".into()),
        ("X-Stainless-Package-Version", "6.25.0".into()),
        ("X-Stainless-Helper-Method", "stream".into()),
        ("X-Stainless-Retry-Count", "0".into()),
        ("X-Request-ID", request_id.clone()),
        ("X-Conversation-ID", conversation),
        ("X-Conversation-Request-ID", conversation_request_id),
        ("X-Conversation-Message-ID", request_id),
        ("X-Agent-Intent", "craft".into()),
        ("X-Agent-Purpose", "conversation".into()),
    ];
    if credential.starts_with("ck_") {
        headers.retain(|(name, _)| !matches!(*name, "X-Domain" | "X-IDE-Type"));
        let tail = credential
            .get(credential.len().saturating_sub(8)..)
            .unwrap_or(credential);
        headers.extend([
            ("Authorization", format!("Bearer {credential}")),
            ("X-API-Key", credential.into()),
            ("X-User-Id", format!("anonymous_{tail}")),
            ("X-IDE-Type", "WorkBuddy".into()),
            ("X-Agent-Runtime", "local-agent".into()),
        ]);
    }
    headers
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

fn conn_str<'a>(data: &'a serde_json::Map<String, Value>, key: &str) -> &'a str {
    data.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Forces stream, normalises the system prompt, sanitises external client markers and maps
/// reasoning params (Go `transformCodebuddyBody`).
fn transform(body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    object.insert("stream".into(), json!(true));
    // Reasoning is opt-in: an empty effort must not inject reasoning_summary.
    if let Some(effort) = object
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .filter(|v| !v.is_empty())
    {
        if matches!(effort.as_str(), "none" | "off") {
            object.remove("reasoning_effort");
        } else {
            object.insert("reasoning_summary".into(), json!("auto"));
        }
    }
    let mut system = vec![SYSTEM_PROMPT.to_owned()];
    let mut messages = Vec::new();
    if let Some(input) = object.get("messages").and_then(Value::as_array) {
        for raw in input {
            let Some(message) = raw.as_object() else {
                continue;
            };
            let role = message.get("role").and_then(Value::as_str).unwrap_or("");
            if role == "system" || role == "developer" {
                let text = sanitize(&content_text(message.get("content")));
                let text = text.trim();
                if !text.is_empty() && text != SYSTEM_PROMPT {
                    system.push(text.to_owned());
                }
                continue;
            }
            let mut m = raw.clone();
            let reasoning_to_alias = |m: &mut Value| {
                if let Some(reasoning) = m
                    .get("reasoning_content")
                    .and_then(Value::as_str)
                    .filter(|reasoning| !reasoning.is_empty())
                    .map(str::to_owned)
                {
                    m["reasoning"] = json!(reasoning);
                    if let Some(object) = m.as_object_mut() {
                        object.remove("reasoning_content");
                    }
                }
            };
            if role == "user"
                && let Some(text) = m.get("content").and_then(Value::as_str).map(str::to_owned)
            {
                reasoning_to_alias(&mut m);
                m["content"] = json!([{"type": "text", "text": text}]);
            } else if role == "assistant" {
                reasoning_to_alias(&mut m);
                sanitize_content(m.get_mut("content"));
            }
            messages.push(m);
        }
    }
    messages.insert(0, json!({"role":"system","content":system.join("\n\n")}));
    object.insert("messages".into(), Value::Array(messages));
}
fn content_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().or_else(|| v.get("text").and_then(Value::as_str)))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}
fn sanitize_content(value: Option<&mut Value>) {
    match value {
        Some(Value::String(s)) => *s = sanitize(s),
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(text) = item
                    .get_mut("text")
                    .and_then(|value| value.as_str())
                    .map(str::to_owned)
                {
                    item["text"] = json!(sanitize(&text));
                }
            }
        }
        _ => {}
    }
}
/// Neutralises third-party CLI identity strings that Tencent's WAF flags.
pub(crate) fn sanitize(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut out = text.to_owned();
    for marker in [
        "You are Claude Code, Anthropic's official CLI for Claude.",
        "x-anthropic-billing-header",
        "Main branch (you will usually use this for PRs):",
    ] {
        out = out.replace(marker, "[external-client-identity]");
    }
    CHANNEL_MARKER_REGEX
        .replace_all(&out, "[external-client-identity]")
        .into_owned()
}
/// Opening user message text (string or typed blocks), the conversation-key fallback.
fn first_user(body: &Value) -> String {
    let Some(content) = body
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        .and_then(|m| m.get("content"))
    else {
        return String::new();
    };
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect(),
        _ => String::new(),
    }
}
fn stable_uuid(key: &str) -> String {
    let digest = Sha1::digest(key.as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}

/// Re-aggregates chat-completion SSE chunks into one `chat.completion`. `None` when `raw`
/// is not SSE-shaped (a plain JSON error body passes through untouched).
pub(crate) fn sse_to_openai_json(raw: &[u8]) -> Option<Value> {
    let mut chunks: Vec<Value> = Vec::new();
    let mut stream_error: Option<Value> = None;
    for line in String::from_utf8_lossy(raw).split('\n') {
        let Some(payload) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let payload = payload.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(chunk) = serde_json::from_str::<Value>(payload) else {
            continue;
        };
        if let Some(error) = chunk.get("error") {
            stream_error = Some(error.clone());
            continue;
        }
        chunks.push(chunk);
    }
    if let Some(error) = stream_error {
        return Some(json!({"error": error}));
    }
    let first = chunks.first()?.clone();
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut calls: Vec<(i64, Value)> = Vec::new();
    let mut finish = "stop".to_owned();
    let mut usage = None;
    for chunk in &chunks {
        // Usage is read before the choices guard: the final include_usage chunk has no choices.
        if let Some(value) = chunk.get("usage") {
            usage = Some(value.clone());
        }
        let Some(choice) = chunk
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            continue;
        };
        let delta = choice.get("delta").unwrap_or(&Value::Null);
        if let Some(text) = delta.get("content").and_then(Value::as_str) {
            content.push_str(text);
        }
        // Vendor aliases (`reasoning`, `reasoning_details[]`) count as reasoning too: without them
        // an alias lane's thinking is dropped before the empty-content rescue can keep it.
        reasoning.push_str(&super::opencode_bridge::reasoning_text_from_delta(delta));
        // Only a non-blank reason latches: a trailing blank frame must not mask the terminal.
        if let Some(reason) = choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .filter(|reason| !reason.trim().is_empty())
        {
            finish = reason.to_owned();
        }
        for call in delta
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let index = call.get("index").and_then(Value::as_i64).unwrap_or(0);
            let position = match calls.iter().position(|(existing, _)| *existing == index) {
                Some(position) => position,
                None => {
                    calls.push((
                        index,
                        json!({"id":"","type":"function","function":{"name":"","arguments":""}}),
                    ));
                    calls.len() - 1
                }
            };
            let entry = &mut calls[position].1;
            if let Some(id) = call
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            {
                entry["id"] = json!(id);
            }
            if let Some(function) = call.get("function") {
                for key in ["name", "arguments"] {
                    if let Some(piece) = function
                        .get(key)
                        .and_then(Value::as_str)
                        .filter(|piece| !piece.is_empty())
                    {
                        let existing = entry["function"][key].as_str().unwrap_or_default();
                        entry["function"][key] = json!(format!("{existing}{piece}"));
                    }
                }
            }
        }
    }
    let valid_calls: Vec<Value> = calls
        .into_iter()
        .map(|(_, call)| call)
        .filter(|call| {
            call.pointer("/function/name")
                .and_then(Value::as_str)
                .is_some_and(|name| !name.trim().is_empty())
        })
        .collect();
    let has_calls = !valid_calls.is_empty();
    let mut message = json!({"role": "assistant"});
    message["content"] = if content.is_empty() && has_calls {
        Value::Null
    } else {
        json!(content)
    };
    if has_calls {
        message["tool_calls"] = json!(valid_calls);
    }
    if !reasoning.is_empty() {
        message["reasoning_content"] = json!(reasoning);
    }
    let mut result = json!({
        "id": first.get("id").cloned().unwrap_or_else(|| json!(format!("chatcmpl-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)))),
        "object": "chat.completion",
        "created": first.get("created").cloned().unwrap_or_else(|| json!(chrono::Utc::now().timestamp())),
        "model": first.get("model").cloned().unwrap_or_else(|| json!("")),
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
    });
    if let Some(usage) = usage {
        result["usage"] = usage;
    }
    Some(result)
}

#[cfg(test)]
#[path = "codebuddy_go_test.rs"]
mod go_tests_codebuddy;
