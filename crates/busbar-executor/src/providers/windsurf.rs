#[path = "windsurf_codec.rs"]
pub(crate) mod codec;
use crate::providers::chat_client::{ClientWire, chunk, client_document};
use crate::{
    ByteStream, ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor, shared_http_pool,
};
use async_trait::async_trait;
use bytes::Bytes;
use codec::Chunk;
use busbar_core::{Error, Result, Usage};
use serde_json::{Value, json};
use std::sync::Arc;
pub struct WindsurfExecutor;
#[async_trait]
impl Executor for WindsurfExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        let model = req
            .body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(&req.model);
        let model = resolve_model(model);
        let target = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or(&req.upstream.url);
        let client = shared_http_pool()
            .egress_client(req.proxy_url.as_deref(), "rustls", target, &req.conn_data)
            .await?;
        let bytes = codec::frame(&codec::request(
            &req.credential,
            &model,
            req.body
                .get("messages")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default(),
        ));
        let mut request = client
            .post(target)
            .header("content-type", "application/grpc-web+proto")
            .header("accept", "application/grpc-web+proto")
            .header("x-grpc-web", "1")
            .header("user-agent", "windsurf/3.14.0")
            .body(bytes);
        if !req.credential.is_empty() {
            request = request.bearer_auth(&req.credential);
        }
        let mut headers = http::HeaderMap::new();
        for (name, value) in &req.upstream.headers {
            let name = http::header::HeaderName::from_bytes(name.as_bytes())
                .map_err(|e| Error::bad_request(e.to_string()))?;
            let value = http::header::HeaderValue::from_str(value)
                .map_err(|e| Error::bad_request(e.to_string()))?;
            headers.insert(name, value);
        }
        request = request.headers(headers);
        let response = request
            .send()
            .await
            .map_err(|e| Error::Transport(e.to_string()))?;
        let status = response.status().as_u16();
        let response_headers = response.headers().clone();
        if !(200..300).contains(&status) {
            let body = response
                .bytes()
                .await
                .map_err(|e| Error::Transport(e.to_string()))?;
            return Err(Error::Upstream {
                status,
                body: String::from_utf8_lossy(&body).into_owned(),
            });
        }
        let metrics = Arc::new(ExecMetrics::default());
        let idle = crate::executors::provider_stall_timeout(&req);
        let created = chrono::Utc::now().timestamp();
        let id = format!("chatcmpl-ws-{}", uuid::Uuid::new_v4().simple());
        let mut turn = Turn::new(metrics.clone());
        let mut upstream = Box::pin(response.bytes_stream());
        if !req.stream {
            let mut pending = Vec::new();
            loop {
                let Some(bytes) = crate::stall::next_chunk(&mut upstream, idle).await? else {
                    break;
                };
                metrics.mark_ttft(req.started);
                turn.drain(&mut pending, &bytes)?;
            }
            if let Some(message) = turn.error {
                return Err(Error::Upstream {
                    status: 502,
                    body: codec::error_json(&message).to_string(),
                });
            }
            let mut completion = json!({"id":id,"object":"chat.completion","created":created,"model":req.model,"choices":[{"index":0,"message":{"role":"assistant","content":turn.text},"finish_reason":"stop"}]});
            if let Some(usage) = turn.usage {
                completion["usage"] = usage_json(&usage);
            }
            let completion = client_document(completion, req.client_format)?;
            return Ok(ExecResponse {
                status,
                headers: response_headers,
                body: ExecBody::Buffered(Bytes::from(serde_json::to_vec(&completion)?)),
                metrics,
            });
        }
        let (client_format, model, started) = (req.client_format, req.model.clone(), req.started);
        let stream_metrics = metrics.clone();
        let stream: ByteStream = Box::pin(async_stream::try_stream! {
            let mut wire = ClientWire::new(client_format);
            let mut pending = Vec::new();
            let mut role_sent = false;
            let mut failure = None;
            loop {
                let bytes = match crate::stall::next_chunk(&mut upstream, idle).await {
                    Ok(Some(bytes)) => bytes,
                    Ok(None) => break,
                    Err(error) => {
                        failure = Some(format!("windsurf: {error}"));
                        break;
                    }
                };
                let pieces = match turn.drain_pieces(&mut pending, &bytes) {
                    Ok(pieces) => pieces,
                    Err(error) => {
                        failure = Some(format!("windsurf: {error}"));
                        break;
                    }
                };
                for piece in pieces {
                    stream_metrics.mark_ttft(started);
                    if !role_sent {
                        role_sent = true;
                        let role = chunk(&id, created, &model, json!({"role":"assistant","content":""}), None);
                        for frame in wire.chunk(&role) {
                            yield frame;
                        }
                    }
                    let delta = chunk(&id, created, &model, json!({"content": piece}), None);
                    for frame in wire.chunk(&delta) {
                        yield frame;
                    }
                }
            }
            // The status is committed: a failure travels in-band and the turn ends.
            if let Some(message) = failure.or_else(|| turn.error.clone()) {
                yield wire.error_object(json!({"message": message, "type": "windsurf_error", "code": "upstream_error"}));
                return;
            }
            let mut finish = chunk(&id, created, &model, json!({}), Some("stop"));
            if let Some(usage) = turn.usage {
                finish["usage"] = usage_json(&usage);
            }
            for frame in wire.chunk(&finish) {
                yield frame;
            }
            for frame in wire.close() {
                yield frame;
            }
        });
        Ok(ExecResponse {
            status,
            headers: response_headers,
            body: ExecBody::Stream(stream),
            metrics,
        })
    }
}

fn usage_json(usage: &Usage) -> Value {
    json!({"prompt_tokens":usage.prompt_tokens,"completion_tokens":usage.completion_tokens,"total_tokens":usage.total()})
}

/// The gRPC-web frames of one turn, decoded as they arrive (Go `wsReadFrames` and its handlers).
struct Turn {
    text: String,
    usage: Option<Usage>,
    error: Option<String>,
    metrics: Arc<ExecMetrics>,
}

/// A frame larger than this is not a chat reply.
const MAX_PENDING: usize = 32 << 20;

impl Turn {
    fn new(metrics: Arc<ExecMetrics>) -> Self {
        Self {
            text: String::new(),
            usage: None,
            error: None,
            metrics,
        }
    }

    /// Buffers `bytes` and consumes every complete frame, accumulating the text in `self.text`.
    fn drain(&mut self, pending: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
        let pieces = self.drain_pieces(pending, bytes)?;
        for piece in &pieces {
            self.text.push_str(piece);
        }
        Ok(())
    }

    /// Consumes every complete frame in `pending + bytes` and returns the text each carried.
    fn drain_pieces(&mut self, pending: &mut Vec<u8>, bytes: &[u8]) -> Result<Vec<String>> {
        pending.extend_from_slice(bytes);
        if pending.len() > MAX_PENDING {
            return Err(Error::Transport("gRPC-web frame exceeds the buffer limit".into()));
        }
        let (frames, used) = codec::frames(pending)?;
        pending.drain(..used);
        let mut pieces = Vec::new();
        for (flag, payload) in frames {
            if flag == 0x80 {
                // The trailer: a non-zero gRPC status is the turn's failure.
                if let Some(message) = codec::grpc_error(&payload) {
                    self.error = Some(message);
                }
                continue;
            }
            if flag != 0 {
                continue;
            }
            match codec::decode(&payload) {
                Chunk::Content(text) => pieces.push(text),
                Chunk::Done(prompt, completion) => {
                    let usage = Usage {
                        prompt_tokens: prompt.max(0) as u64,
                        completion_tokens: completion.max(0) as u64,
                        ..Default::default()
                    };
                    if usage.prompt_tokens > 0 || usage.completion_tokens > 0 {
                        self.metrics.set_usage(usage);
                        self.usage = Some(usage);
                    }
                }
                Chunk::Error(message) => self.error = Some(message),
                Chunk::Other => {}
            }
        }
        Ok(pieces)
    }
}

/// Go `wsModelAliases`: dashboard catalog model names to Windsurf wire names.
const MODEL_ALIASES: &[(&str, &str)] = &[
    ("swe-1.6-fast", "swe-1-6-fast"),
    ("swe-1.6", "swe-1-6"),
    ("swe-1.5-fast", "swe-1-5-fast"),
    ("swe-1.5", "swe-1-5"),
    ("claude-opus-4.7-max", "claude-opus-4-7-max"),
    ("claude-opus-4.7-xhigh", "claude-opus-4-7-xhigh"),
    ("claude-opus-4.7-high", "claude-opus-4-7-high"),
    ("claude-opus-4.7-medium", "claude-opus-4-7-medium"),
    ("claude-opus-4.7-low", "claude-opus-4-7-low"),
    ("claude-opus-4.7-review", "opus-4-7-review"),
    ("claude-sonnet-4.6-thinking-1m", "claude-sonnet-4-6-thinking-1m"),
    ("claude-sonnet-4.6-1m", "claude-sonnet-4-6-1m"),
    ("claude-sonnet-4.6-thinking", "claude-sonnet-4-6-thinking"),
    ("claude-sonnet-4.6", "claude-sonnet-4-6"),
    ("claude-opus-4.6-thinking", "claude-opus-4-6-thinking"),
    ("claude-opus-4.6", "claude-opus-4-6"),
    ("claude-opus-4.5-thinking", "MODEL_CLAUDE_4_5_OPUS_THINKING"),
    ("claude-opus-4.5", "MODEL_CLAUDE_4_5_OPUS"),
    ("claude-sonnet-4.5-thinking", "MODEL_PRIVATE_3"),
    ("claude-sonnet-4.5", "MODEL_PRIVATE_2"),
    ("claude-haiku-4.5", "MODEL_PRIVATE_11"),
    ("gpt-5.5-xhigh-fast", "gpt-5-5-xhigh-priority"),
    ("gpt-5.5-high-fast", "gpt-5-5-high-priority"),
    ("gpt-5.5-medium-fast", "gpt-5-5-medium-priority"),
    ("gpt-5.5-low-fast", "gpt-5-5-low-priority"),
    ("gpt-5.5-none-fast", "gpt-5-5-none-priority"),
    ("gpt-5.5-xhigh", "gpt-5-5-xhigh"),
    ("gpt-5.5-high", "gpt-5-5-high"),
    ("gpt-5.5-medium", "gpt-5-5-medium"),
    ("gpt-5.5-low", "gpt-5-5-low"),
    ("gpt-5.5-none", "gpt-5-5-none"),
    ("gpt-5.5-review", "gpt-5-5-review"),
    ("gpt-5.5", "gpt-5-5-medium"),
    ("gpt-5.4-xhigh-fast", "gpt-5-4-xhigh-priority"),
    ("gpt-5.4-high-fast", "gpt-5-4-high-priority"),
    ("gpt-5.4-medium-fast", "gpt-5-4-medium-priority"),
    ("gpt-5.4-low-fast", "gpt-5-4-low-priority"),
    ("gpt-5.4-none-fast", "gpt-5-4-none-priority"),
    ("gpt-5.4-xhigh", "gpt-5-4-xhigh"),
    ("gpt-5.4-high", "gpt-5-4-high"),
    ("gpt-5.4-medium", "gpt-5-4-medium"),
    ("gpt-5.4-low", "gpt-5-4-low"),
    ("gpt-5.4-none", "gpt-5-4-none"),
    ("gpt-5.4-mini-xhigh", "gpt-5-4-mini-xhigh"),
    ("gpt-5.4-mini-high", "gpt-5-4-mini-high"),
    ("gpt-5.4-mini-medium", "gpt-5-4-mini-medium"),
    ("gpt-5.4-mini-low", "gpt-5-4-mini-low"),
    ("gpt-5.4", "gpt-5-4-medium"),
    ("gpt-5.3-codex-xhigh-fast", "gpt-5-3-codex-xhigh-priority"),
    ("gpt-5.3-codex-high-fast", "gpt-5-3-codex-high-priority"),
    ("gpt-5.3-codex-medium-fast", "gpt-5-3-codex-medium-priority"),
    ("gpt-5.3-codex-low-fast", "gpt-5-3-codex-low-priority"),
    ("gpt-5.3-codex-xhigh", "gpt-5-3-codex-xhigh"),
    ("gpt-5.3-codex-high", "gpt-5-3-codex-high"),
    ("gpt-5.3-codex-medium", "gpt-5-3-codex-medium"),
    ("gpt-5.3-codex-low", "gpt-5-3-codex-low"),
    ("gpt-5.3-codex", "gpt-5-3-codex-medium"),
    ("gpt-5.2-xhigh", "MODEL_GPT_5_2_XHIGH"),
    ("gpt-5.2-high", "MODEL_GPT_5_2_HIGH"),
    ("gpt-5.2-medium", "MODEL_GPT_5_2_MEDIUM"),
    ("gpt-5.2-low", "MODEL_GPT_5_2_LOW"),
    ("gpt-5.2-none", "MODEL_GPT_5_2_NONE"),
    ("gpt-5.2", "MODEL_GPT_5_2_MEDIUM"),
    ("gpt-5", "gpt-5"),
    ("gpt-4.1", "MODEL_CHAT_GPT_4_1_2025_04_14"),
    ("gpt-4.1-mini", "gpt-4.1-mini"),
    ("gpt-4o", "MODEL_CHAT_GPT_4O_2024_08_06"),
    ("gemini-3.1-pro-high", "gemini-3-1-pro-high"),
    ("gemini-3.1-pro-low", "gemini-3-1-pro-low"),
    ("gemini-3.1-pro", "gemini-3-1-pro-high"),
    ("gemini-3.0-flash-high", "MODEL_GOOGLE_GEMINI_3_0_FLASH_HIGH"),
    ("gemini-3.0-flash-medium", "MODEL_GOOGLE_GEMINI_3_0_FLASH_MEDIUM"),
    ("gemini-3.0-flash-low", "MODEL_GOOGLE_GEMINI_3_0_FLASH_LOW"),
    ("gemini-3.0-flash-minimal", "MODEL_GOOGLE_GEMINI_3_0_FLASH_MINIMAL"),
    ("gemini-3.0-flash", "MODEL_GOOGLE_GEMINI_3_0_FLASH_HIGH"),
    ("gemini-2.5-pro", "MODEL_GOOGLE_GEMINI_2_5_PRO"),
    ("deepseek-v4", "deepseek-v4"),
    ("kimi-k2.6", "kimi-k2-6"),
    ("kimi-k2.5", "kimi-k2-5"),
    ("glm-5.1", "glm-5-1"),
];

fn resolve_model(model: &str) -> String {
    MODEL_ALIASES
        .iter()
        .find(|(alias, _)| *alias == model)
        .map_or(model, |(_, wire)| *wire)
        .to_owned()
}
#[cfg(test)]
mod tests {
    use super::*;
    use busbar_core::ClientFormat;

    #[test]
    fn model_alias_table_matches_go() {
        assert_eq!(MODEL_ALIASES.len(), 80, "Go wsModelAliases has 80 entries");
        let unique: std::collections::HashSet<_> = MODEL_ALIASES.iter().map(|(alias, _)| alias).collect();
        assert_eq!(unique.len(), MODEL_ALIASES.len(), "aliases are unique keys");
        for (alias, wire) in [
            ("claude-opus-4.7-review", "opus-4-7-review"),
            ("claude-haiku-4.5", "MODEL_PRIVATE_11"),
            ("gpt-5.3-codex-medium-fast", "gpt-5-3-codex-medium-priority"),
            ("gpt-4o", "MODEL_CHAT_GPT_4O_2024_08_06"),
            ("gemini-3.0-flash-minimal", "MODEL_GOOGLE_GEMINI_3_0_FLASH_MINIMAL"),
            ("glm-5.1", "glm-5-1"),
        ] {
            assert_eq!(resolve_model(alias), wire, "{alias}");
        }
        assert_eq!(resolve_model("unlisted-model"), "unlisted-model");
    }
    use axum::{Router, body::Bytes as BodyBytes, extract::State, http::HeaderMap, routing};
    use tokio::net::TcpListener;

    async fn capture(
        State(seen): State<Arc<parking_lot::Mutex<Vec<u8>>>>,
        headers: HeaderMap,
        body: BodyBytes,
    ) -> (HeaderMap, Vec<u8>) {
        assert_eq!(
            headers.get("content-type").and_then(|v| v.to_str().ok()),
            Some("application/grpc-web+proto")
        );
        *seen.lock() = body.to_vec();
        let mut response = codec::content_frame("Hello").to_vec();
        response.extend_from_slice(&codec::done_frame(3, 4));
        (HeaderMap::new(), response)
    }
    #[tokio::test]
    async fn test_forward_windsurf_streams_grpcweb() {
        let seen = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let app = Router::new()
            .route("/chat", routing::post(capture))
            .with_state(seen.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
        let mut conn_data = serde_json::Map::new();
        conn_data.insert("allowPrivateNetworking".into(), json!(true));
        let request = ExecRequest {
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            provider: "windsurf".into(),
            model: "m".into(),
            upstream: crate::Upstream {
                url: format!("http://{address}/chat"),
                format: busbar_providers::registry::ProviderFormat::OpenAi,
                auth_header: None,
                auth_scheme: busbar_providers::registry::AuthScheme::Bearer,
                headers: vec![],
            },
            credential: "ws-key".into(),
            body: json!({"model":"claude-opus-4.7-max","messages":[{"role":"user","content":"hi"}]}),
            stream: false,
            client_format: ClientFormat::Chat,
            connection_id: String::new(),
            auth_type: "apikey".into(),
            api_key_id: String::new(),
            session_id: String::new(),
            conn_data,
            proxy_url: None,
            started: std::time::Instant::now(),
        };
        let result = WindsurfExecutor.execute(request).await.expect("execute");
        let ExecBody::Buffered(output) = result.body else {
            panic!("buffered")
        };
        let value: Value = serde_json::from_slice(&output).expect("completion");
        assert_eq!(value["choices"][0]["message"]["content"], "Hello");
        assert_eq!(value["usage"]["total_tokens"], 7);
        assert!(
            seen.lock()
                .windows(b"claude-opus-4-7-max".len())
                .any(|w| w == b"claude-opus-4-7-max")
        );
        server.abort();
    }
}
