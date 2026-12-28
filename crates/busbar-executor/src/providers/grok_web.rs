use async_trait::async_trait;
use bytes::Bytes;
use busbar_core::{Error, Result};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::{ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor};
#[path = "grok_web_media.rs"]
mod media;
#[cfg(test)]
#[path = "grok_web_media_go_test.rs"]
mod media_go_tests;

#[path = "grok_web_tools.rs"]
mod tools;

pub struct GrokWebExecutor;

pub use media::GrokMediaResult;

/// One Grok Imagine turn for `/v1/images/generations` and `/v1/videos/generations`.
pub struct MediaJob<'a> {
    /// The connection's pasted Cookie header (or bare `sso` value).
    pub credential: &'a str,
    /// The connection's `providerSpecificData`.
    pub conn_data: &'a serde_json::Map<String, Value>,
    pub proxy_url: Option<&'a str>,
    /// The edge relay the connection's pool names; its requests are addressed to it.
    pub relay_url: Option<&'a str>,
    pub prompt: &'a str,
    /// `image` or `video`.
    pub kind: &'a str,
    pub size: &'a str,
    pub duration: f64,
    pub count: usize,
}

impl GrokWebExecutor {
    pub async fn generate_media(job: MediaJob<'_>) -> Result<Vec<GrokMediaResult>> {
        let MediaJob { credential, conn_data, proxy_url, relay_url, prompt, kind, size, duration, count } = job;
        let base = conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or("https://grok.com");
        let root = base
            .trim_end_matches("/rest/app-chat/conversations/new")
            .trim_end_matches('/');
        let chat_url = format!("{root}/rest/app-chat/conversations/new");
        let client = crate::pool::shared_http_pool()
            .client(
                proxy_url,
                "rustls",
                relay_url.unwrap_or(base),
                crate::ssrf::private_networking_allowed(conn_data),
            )
            .await?;
        let client = crate::relay::EgressClient::new((*client).clone(), relay_url.map(str::to_owned));
        media::generate(media::GenerateRequest {
            client: &client,
            chat_url: &chat_url,
            assets_base: root,
            cookie: credential,
            prompt,
            kind,
            size,
            duration,
            count,
        })
        .await
    }
}


#[path = "grok_web_payload.rs"]
mod payload;
use payload::{payload as chat_payload, prompt as build_prompt, statsig_id};

#[async_trait]
impl Executor for GrokWebExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        let cookie = cookie_header(&req.credential);
        if cookie.is_empty() {
            return Err(Error::bad_request("grok-web needs the grok.com Cookie header — paste the full Cookie value (sso=...) from a logged-in grok.com browser into the connection"));
        }
        let messages = req
            .body
            .get("messages")
            .and_then(Value::as_array)
            .filter(|messages| !messages.is_empty())
            .ok_or_else(|| Error::bad_request("grok-web: missing messages array"))?;
        let registry = tools::build_registry(&req.body);
        let prompt = if registry.enabled {
            tools::build_message(messages, &registry, req.body.get("tool_choice"))
        } else {
            build_prompt(messages)
        };
        let wire_model = req.model.rsplit('/').next().unwrap_or(&req.model);
        if prompt.trim().is_empty() {
            return Err(Error::bad_request("grok-web: empty query after processing"));
        }
        let endpoint = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or(&req.upstream.url);
        let root = endpoint
            .trim_end_matches("/rest/app-chat/conversations/new")
            .trim_end_matches('/');
        let url = format!("{root}/rest/app-chat/conversations/new");
        let client = crate::pool::shared_http_pool()
            .egress_client(req.proxy_url.as_deref(), "rustls", &url, &req.conn_data)
            .await?;
        let request_id = uuid::Uuid::new_v4().to_string();
        let browser_id = uuid::Uuid::new_v4().to_string();
        let trace_id = uuid::Uuid::new_v4().simple().to_string();
        let span_id = uuid::Uuid::new_v4().simple().to_string();
        let response = client.post(url)
            .header("accept", "*/*")
            .header("accept-language", "en-US,en;q=0.9")
            .header("baggage", "sentry-environment=production,sentry-release=d6add6fb0460641fd482d767a335ef72b9b6abb8,sentry-public_key=b311e0f2690c81f25e2c4cf6d4f7ce1c")
            .header("cache-control", "no-cache")
            .header("content-type", "application/json")
            .header("origin", "https://grok.com")
            .header("pragma", "no-cache")
            .header("referer", "https://grok.com/")
            .header("sec-ch-ua", "\"Chromium\";v=\"146\", \"Not(A:Brand\";v=\"24\"")
            .header("sec-ch-ua-mobile", "?0")
            .header("sec-ch-ua-platform", "\"macOS\"")
            .header("sec-fetch-dest", "empty")
            .header("sec-fetch-mode", "cors")
            .header("sec-fetch-site", "same-origin")
            .header("user-agent", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/155.0.0.0 Safari/537.36")
            .header("x-statsig-id", statsig_id())
            .header("browser-id", &browser_id)
            .header("x-xai-request-id", &request_id)
            .header("traceparent", format!("00-{trace_id}-{}-00", &span_id[..16]))
            .header("cookie", &cookie)
            .json(&chat_payload(wire_model, prompt))
            .send().await.map_err(|error| Error::Transport(error.to_string()))?;
        let status = response.status().as_u16();
        let mut headers = response.headers().clone();
        // The body is rebuilt below: the upstream's framing headers no longer describe it.
        headers.remove(http::header::CONTENT_LENGTH);
        headers.remove(http::header::CONTENT_ENCODING);
        if status != 200 {
            let snippet = read_prefix(response, 4096).await?;
            return Err(status_failure(status, &String::from_utf8_lossy(&snippet)));
        }
        let turn = Turn {
            registry,
            model: req.model.clone(),
            id: format!("chatcmpl-grok-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
            created: chrono::Utc::now().timestamp(),
        };
        let metrics = Arc::new(ExecMetrics::default());
        if req.stream {
            headers.insert(http::header::CONTENT_TYPE, http::HeaderValue::from_static("text/event-stream"));
            let body: crate::ByteStream = Box::pin(stream_turn(response.bytes_stream(), turn, metrics.clone(), req.started));
            return Ok(ExecResponse { status, headers, body: ExecBody::Stream(body), metrics });
        }
        headers.insert(http::header::CONTENT_TYPE, http::HeaderValue::from_static("application/json"));
        let body = collect_turn(response, &turn).await?;
        Ok(ExecResponse { status, headers, body: ExecBody::Buffered(Bytes::from(serde_json::to_vec(&body)?)), metrics })
    }
}

/// Go `grokStatusFailure`: a refused turn as the failure the router acts on, with the message the
/// operator can do something about.
fn status_failure(status: u16, body: &str) -> Error {
    let lower = body.to_ascii_lowercase();
    let message = if lower.contains("just a moment") || lower.contains("cf-chl-") {
        "grok-web returned a Cloudflare challenge — the cf_clearance in the pasted Cookie header no longer matches this machine. Re-copy the full Cookie header from a logged-in grok.com browser on this machine.".to_owned()
    } else if status == 401 || status == 403 {
        "grok-web auth failed — the SSO cookie may be expired. Re-paste your sso cookie value from grok.com.".to_owned()
    } else if status == 429 {
        "grok-web rate limited. Wait a moment and retry, or rotate cookies.".to_owned()
    } else {
        let first = body.trim();
        let first = first.char_indices().nth(200).map_or(first, |(end, _)| &first[..end]);
        format!("grok-web returned HTTP {status} {first}")
    };
    Error::Upstream { status, body: message }
}

/// At most `limit` bytes of a body.
async fn read_prefix(response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    use futures::StreamExt as _;
    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        body.extend_from_slice(&chunk.map_err(|error| Error::Transport(error.to_string()))?);
        if body.len() >= limit {
            body.truncate(limit);
            break;
        }
    }
    Ok(body)
}

/// What one grok.com turn answers with, and what its reply is wrapped in.
struct Turn {
    registry: tools::ToolRegistry,
    model: String,
    id: String,
    created: i64,
}

impl Turn {
    fn frame(&self, delta: Value, finish: Value) -> Bytes {
        let chunk = json!({"id":self.id,"object":"chat.completion.chunk","created":self.created,"model":self.model,"choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
        Bytes::from(format!("data: {chunk}\n\n"))
    }
}

/// One decoded NDJSON line (Go `grokChunk`).
enum Chunk {
    Error(String),
    Event { delta: String, full: String, card: Option<(serde_json::Map<String, Value>, String)> },
}

/// Go `grokScanNDJSON`'s line decoder: lines that are not a JSON object with `result.response` are
/// skipped the way upstream's reader skips them.
fn decode_line(line: &str) -> Option<Chunk> {
    let line = line.trim();
    if !line.starts_with('{') {
        return None;
    }
    let event: Value = serde_json::from_str(line).ok()?;
    let response = event.pointer("/result/response").filter(|response| !response.is_null())?;
    if let Some(error) = event.get("error").filter(|error| !error.is_null()) {
        let message = error.get("message").and_then(Value::as_str).filter(|message| !message.is_empty());
        return Some(Chunk::Error(message.map_or_else(
            || format!("Grok error: {}", error.get("code").map_or_else(|| "<nil>".to_owned(), tools::display)),
            str::to_owned,
        )));
    }
    Some(Chunk::Event {
        delta: response.get("token").and_then(Value::as_str).unwrap_or_default().to_owned(),
        full: response.pointer("/modelResponse/message").and_then(Value::as_str).unwrap_or_default().to_owned(),
        card: response.get("toolUsageCard").and_then(Value::as_object).map(|card| {
            (card.clone(), response.get("toolUsageCardId").and_then(Value::as_str).unwrap_or_default().to_owned())
        }),
    })
}

/// Splits a byte stream into lines, holding the partial tail until its newline arrives.
#[derive(Default)]
struct Lines(Vec<u8>);

impl Lines {
    fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.0.extend_from_slice(bytes);
        let mut lines = Vec::new();
        while let Some(end) = self.0.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.0.drain(..=end).collect();
            lines.push(String::from_utf8_lossy(&line).into_owned());
        }
        lines
    }

    fn finish(&mut self) -> Option<String> {
        (!self.0.is_empty()).then(|| String::from_utf8_lossy(&std::mem::take(&mut self.0)).into_owned())
    }
}

/// Go `grokStreamToClient`: the NDJSON reply as OpenAI chunks. With client tools declared, content
/// is held back while a `<tool_call>` block may be opening across chunk boundaries, and the
/// buffered tail is resolved into tool_calls at the end: markup first, native cards as the fallback.
fn stream_turn(
    upstream: impl futures::Stream<Item = reqwest::Result<Bytes>> + Send + 'static,
    turn: Turn,
    metrics: Arc<ExecMetrics>,
    started: std::time::Instant,
) -> impl futures::Stream<Item = Result<Bytes>> + Send + 'static {
    use futures::StreamExt as _;
    async_stream::try_stream! {
        let mut upstream = Box::pin(upstream);
        macro_rules! emit {
            ($delta:expr, $finish:expr) => {{
                metrics.mark_ttft(started);
                turn.frame($delta, $finish)
            }};
        }
        yield emit!(json!({"role":"assistant"}), Value::Null);
        let mut lines = Lines::default();
        let mut pending = String::new();
        let mut holding = false;
        let mut native_calls = Vec::new();
        let mut failed = None;
        'upstream: loop {
            let mut ended = false;
            let batch: Vec<String> = match upstream.next().await {
                Some(Ok(bytes)) => lines.push(&bytes),
                Some(Err(error)) => {
                    failed = Some(error.to_string());
                    break;
                }
                None => {
                    ended = true;
                    lines.finish().into_iter().collect()
                }
            };
            for line in &batch {
                match decode_line(line) {
                    None => {}
                    Some(Chunk::Error(message)) => {
                        yield emit!(json!({"content": format!("[Error: {message}]")}), Value::Null);
                        break 'upstream;
                    }
                    Some(Chunk::Event { card: Some((card, id)), .. }) if turn.registry.enabled => {
                        if let Some(call) = tools::map_native_tool_card(&card, &id, &turn.registry) {
                            native_calls.push(call);
                        }
                    }
                    Some(Chunk::Event { delta, full, .. }) => {
                        if !full.is_empty() && turn.registry.enabled {
                            // A snapshot replaces the buffered tail.
                            pending = full;
                            continue;
                        }
                        if !full.is_empty() {
                            yield emit!(json!({"content": full}), Value::Null);
                            continue;
                        }
                        if delta.is_empty() {
                            continue;
                        }
                        if !turn.registry.enabled {
                            yield emit!(json!({"content": delta}), Value::Null);
                            continue;
                        }
                        pending.push_str(&delta);
                        if tools::has_open_tool_call_markup(&pending) {
                            holding = true;
                            continue;
                        }
                        if holding {
                            continue;
                        }
                        // Flush the safe prefix, keep a small tail in case a <tool_call> opens across chunks.
                        let mut cut = pending.len().saturating_sub(12);
                        while !pending.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        if cut > 0 {
                            let flush: String = pending.drain(..cut).collect();
                            yield emit!(json!({"content": flush}), Value::Null);
                        }
                    }
                }
            }
            if ended {
                break;
            }
        }
        if let Some(message) = failed {
            yield Bytes::from(format!("data: {}\n\ndata: [DONE]\n\n", json!({"error":{"message":format!("grok-web: {message}"),"type":"upstream_error","code":502}})));
            return;
        }
        let calls = tools::parse_client_tool_call_markup(&pending, &turn.registry).unwrap_or(native_calls);
        if calls.is_empty() {
            if !pending.is_empty() {
                yield emit!(json!({"content": pending}), Value::Null);
            }
            yield emit!(json!({}), json!("stop"));
        } else {
            for (index, call) in calls.iter().enumerate() {
                yield emit!(json!({"tool_calls":[{"index":index,"id":call.id,"type":"function","function":{"name":call.name,"arguments":call.arguments}}]}), Value::Null);
            }
            yield emit!(json!({}), json!("tool_calls"));
        }
        yield Bytes::from_static(b"data: [DONE]\n\n");
    }
}

/// Go `grokCollectToClient`: the NDJSON reply drained into one `chat.completion`.
async fn collect_turn(response: reqwest::Response, turn: &Turn) -> Result<Value> {
    use futures::StreamExt as _;
    let mut upstream = response.bytes_stream();
    let mut lines = Lines::default();
    let mut content = String::new();
    let mut native_calls = Vec::new();
    let mut absorb = |line: &str| match decode_line(line) {
        Some(Chunk::Event { card: Some((card, id)), .. }) if turn.registry.enabled => {
            if let Some(call) = tools::map_native_tool_card(&card, &id, &turn.registry) {
                native_calls.push(call);
            }
        }
        Some(Chunk::Event { delta, full, .. }) => {
            if !full.is_empty() {
                content = full;
            }
            content.push_str(&delta);
        }
        // The collect path has no chunk-level error handling upstream either.
        Some(Chunk::Error(_)) | None => {}
    };
    while let Some(chunk) = upstream.next().await {
        let chunk = chunk.map_err(|error| Error::Transport(format!("grok-web: {error}")))?;
        for line in lines.push(&chunk) {
            absorb(&line);
        }
    }
    if let Some(line) = lines.finish() {
        absorb(&line);
    }
    let calls = tools::parse_client_tool_call_markup(&content, &turn.registry).unwrap_or(native_calls);
    let mut message = json!({"role":"assistant","content":content});
    let mut finish = "stop";
    if !calls.is_empty() {
        message["content"] = json!(tools::strip_tool_call_markup(&content));
        message["tool_calls"] = Value::Array(calls.iter().map(tools::ToolCall::to_json).collect());
        finish = "tool_calls";
    }
    let tokens = content.len().div_ceil(4);
    Ok(json!({
        "id": turn.id, "object": "chat.completion", "created": turn.created, "model": turn.model,
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": {"prompt_tokens": tokens, "completion_tokens": tokens, "total_tokens": tokens * 2},
    }))
}

fn cookie_header(raw: &str) -> String {
    let raw = raw.trim();
    let raw = raw
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("bearer "))
        .map(|_| raw[7..].trim())
        .unwrap_or(raw);
    let raw = raw
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("cookie:"))
        .map(|_| raw[7..].trim())
        .unwrap_or(raw);
    let sso = raw
        .split(';')
        .find_map(|part| part.trim().strip_prefix("sso="))
        .or_else(|| (!raw.contains(';') && !raw.contains('=')).then_some(raw));
    let Some(sso) = sso.filter(|value| !value.is_empty()) else {
        return String::new();
    };
    let mut cookie = format!("sso={sso}");
    for name in ["sso-rw", "cf_clearance", "__cf_bm"] {
        if let Some(value) = raw
            .split(';')
            .find_map(|part| part.trim().strip_prefix(&format!("{name}=")))
        {
            cookie.push_str(&format!("; {name}={value}"));
        }
    }
    cookie
}

#[cfg(test)]
mod tests {
    use super::*;

    // go: internal/proxy/executor/grok_web_test.go::TestGrokBuildCookieHeader
    #[test]
    fn cookie_normalizes_sso_and_anti_bot_fields() {
        assert_eq!(
            cookie_header(
                "Bearer cookie: foo=x; sso=abc; sso-rw=rw; cf_clearance=clear; __cf_bm=bm"
            ),
            "sso=abc; sso-rw=rw; cf_clearance=clear; __cf_bm=bm"
        );
        assert!(cookie_header("foo=x; bar=y").is_empty());
        for (raw, expected) in [
            ("eyJabc", "sso=eyJabc"),
            ("sso=eyJabc", "sso=eyJabc"),
            ("foo=1; sso=eyJabc; sso-rw=rw1; cf_clearance=cf1; other=2", "sso=eyJabc; sso-rw=rw1; cf_clearance=cf1"),
            ("bearer sso=eyJabc", "sso=eyJabc"),
            ("cookie: sso=eyJabc", "sso=eyJabc"),
            ("", ""),
        ] {
            assert_eq!(cookie_header(raw), expected, "{raw:?}");
        }
    }

    #[test]
    fn ndjson_lines_are_decoded_the_way_the_reader_skips_noise() {
        assert!(decode_line("not json").is_none());
        assert!(decode_line(r#"{"result":{}}"#).is_none());
        let Some(Chunk::Event { delta, full, card }) = decode_line(r#"{"result":{"response":{"token":"partial","modelResponse":{"message":"complete"}}}}"#) else { panic!("event") };
        assert_eq!((delta.as_str(), full.as_str(), card.is_none()), ("partial", "complete", true));
        assert!(matches!(decode_line(r#"{"error":{"message":"boom"},"result":{"response":{}}}"#), Some(Chunk::Error(message)) if message == "boom"));
        let mut lines = Lines::default();
        assert_eq!(lines.push(b"{\"a\":1}\n{\"b\""), ["{\"a\":1}\n"]);
        assert_eq!(lines.push(b":2}\n"), ["{\"b\":2}\n"]);
        assert_eq!(lines.finish(), None);
    }
}
