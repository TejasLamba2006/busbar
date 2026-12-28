use std::sync::Arc;

use async_trait::async_trait;
use busbar_core::{Error, Result};
use serde_json::Value;

use super::KiroExecutor;
use super::{createresponse, live, normalize, request};
use crate::{ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor, shared_http_pool};

fn normalize_translated_turn(turn: &mut Value) {
    let Some(user) = turn.get_mut("userInputMessage") else {
        return;
    };
    let empty_content = user
        .get("content")
        .and_then(Value::as_str)
        .is_none_or(|content| content.trim().is_empty());
    if !empty_content {
        return;
    }
    let has_results = user
        .pointer("/userInputMessageContext/toolResults")
        .and_then(Value::as_array)
        .is_some_and(|results| !results.is_empty());
    user["content"] = Value::String(
        if has_results {
            "Tool results provided."
        } else {
            "continue"
        }
        .into(),
    );
}

#[async_trait]
impl Executor for KiroExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        self.forward(
            req,
            createresponse::create_response_mode(),
            createresponse::RETRY_DELAY,
        )
        .await
    }
}

impl KiroExecutor {
    /// `mode` is the CreateResponse mode (`auto`, `always`, `off`), `retry_delay` its 429 backoff.
    pub(super) async fn forward(
        &self,
        req: ExecRequest,
        mode: &str,
        retry_delay: std::time::Duration,
    ) -> Result<ExecResponse> {
        let mut body = req.body.clone();
        let model = normalize::clean_model(
            body.get("model")
                .and_then(Value::as_str)
                .unwrap_or(&req.model),
        );
        if body.get("conversationState").is_none() {
            let mut translated = busbar_translator::gemini::kiro::openai_to_kiro(
                &body,
                &busbar_translator::gemini::kiro::KiroTranslateOptions {
                    model: normalize::normalize_model(&model),
                    profile_arn: normalize::profile_arn(&req),
                    ..Default::default()
                },
            )?;
            if let Some(state) = translated.get_mut("conversationState") {
                if let Some(history) = state.get_mut("history").and_then(Value::as_array_mut) {
                    for turn in history {
                        normalize_translated_turn(turn);
                    }
                }
                if let Some(current) = state.get_mut("currentMessage") {
                    normalize_translated_turn(current);
                }
            }
            body = translated;
        }
        normalize::clean_body(&mut body);
        let endpoints = request::endpoints(&req);
        let first = endpoints
            .first()
            .ok_or_else(|| Error::bad_request("Kiro has no configured endpoint"))?;
        let client = shared_http_pool()
            .egress_client(req.proxy_url.as_deref(), "rustls", first, &req.conn_data)
            .await?;
        let payload = serde_json::to_vec(&body)?;
        if mode == "always"
            && body.get("conversationState").is_some()
            && let Some(response) =
                createresponse::try_create_response(&req, &body, &client, retry_delay).await?
        {
            return Ok(response);
        }
        let response =
            request::send_with_fallback(&req, &body, &endpoints, &client, &payload).await?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let metrics = Arc::new(ExecMetrics::default());
        if status == 429 {
            let raw = response
                .bytes()
                .await
                .map_err(|error| Error::Transport(error.to_string()))?;
            if mode == "auto"
                && body.get("conversationState").is_some()
                && super::contains(&raw, b"USER_REQUEST_RATE_EXCEEDED")
            {
                return createresponse::execute_create_response(req, body, client, retry_delay)
                    .await;
            }
            return Ok(ExecResponse {
                status,
                headers,
                body: ExecBody::Buffered(raw),
                metrics,
            });
        }
        if !(200..300).contains(&status) {
            let raw = response
                .bytes()
                .await
                .map_err(|error| Error::Transport(error.to_string()))?;
            return Ok(ExecResponse {
                status,
                headers,
                body: ExecBody::Buffered(raw),
                metrics,
            });
        }
        // Go `kiroRequestModel`: the live chat path leaves the model name empty, the body has it.
        let source_model = if req.model.is_empty() {
            body.get("model").and_then(Value::as_str).unwrap_or_default()
        } else {
            &req.model
        };
        live::deliver(
            response,
            &req,
            Box::new(live::EventSource::new(source_model)),
            metrics,
        )
        .await
    }
}

#[cfg(test)]
mod go_tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use busbar_core::ClientFormat;
    use busbar_providers::registry::{AuthScheme, ProviderFormat};
    use serde_json::{Map, json};

    use super::*;
    use crate::go_tests::support::{Mock, Reply, mock};

    const CR_SSE: &str = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\ndata: {\"type\":\"response.reasoning_text.delta\",\"delta\":\"think\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":3}}}\n\ndata: [DONE]\n\n";
    const CS_BODY: &str = r#"{"conversationState":{"currentMessage":{"userInputMessage":{"content":"hi","modelId":"claude-sonnet-4.5"}},"history":[]}}"#;

    /// Legacy Kiro answers the root path, CreateResponse `/v1/responses` (Go `kiroCRTestEnv`).
    struct Env {
        server: Mock,
        legacy: Arc<AtomicUsize>,
        create: Arc<AtomicUsize>,
    }

    async fn env(legacy: (u16, &'static str), create: (u16, &'static str)) -> Env {
        let (legacy_calls, create_calls) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (l, c) = (legacy_calls.clone(), create_calls.clone());
        let server = mock(move |_, request| {
            if request.path == "/v1/responses" {
                c.fetch_add(1, Ordering::SeqCst);
                return Reply::new(create.0, create.1).header("content-type", "text/event-stream");
            }
            l.fetch_add(1, Ordering::SeqCst);
            Reply::new(legacy.0, legacy.1)
        })
        .await;
        Env { server, legacy: legacy_calls, create: create_calls }
    }

    fn request(url: &str, body: Value, stream: bool, client: ClientFormat) -> ExecRequest {
        let mut conn_data = Map::new();
        conn_data.insert("region".into(), json!("us-east-1"));
        conn_data.insert("baseUrl".into(), json!(url));
        conn_data.insert("createResponseUrl".into(), json!(format!("{url}/v1/responses")));
        conn_data.insert("allowPrivateNetworking".into(), json!(true));
        ExecRequest {
            provider: "kiro".into(),
            model: "claude-sonnet-4.5".into(),
            upstream: crate::Upstream {
                url: url.into(),
                format: ProviderFormat::OpenAi,
                auth_header: Some("Authorization".into()),
                auth_scheme: AuthScheme::Bearer,
                headers: Vec::new(),
            },
            credential: "bearer-token".into(),
            body,
            stream,
            client_format: client,
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            connection_id: String::new(),
            auth_type: String::new(),
            api_key_id: String::new(),
            session_id: String::new(),
            conn_data,
            proxy_url: None,
            started: std::time::Instant::now(),
        }
    }

    async fn run(req: ExecRequest, mode: &str) -> Result<(u16, String)> {
        let response = KiroExecutor.forward(req, mode, std::time::Duration::ZERO).await?;
        Ok((response.status, drain(response.body).await))
    }

    async fn drain(body: ExecBody) -> String {
        match body {
            ExecBody::Buffered(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            ExecBody::Stream(mut stream) => {
                let mut out = Vec::new();
                while let Some(Ok(chunk)) = futures::StreamExt::next(&mut stream).await {
                    out.extend_from_slice(&chunk);
                }
                String::from_utf8_lossy(&out).into_owned()
            }
        }
    }

    // go: internal/proxy/executor/kiro_createresponse_test.go::TestForwardKiroCreateResponseAutoFallback
    #[tokio::test]
    async fn auto_mode_falls_back_to_create_response_on_the_experiment_429() {
        let env = env((429, r#"{"message":"USER_REQUEST_RATE_EXCEEDED"}"#), (200, CR_SSE)).await;
        let body: Value = serde_json::from_str(CS_BODY).unwrap();
        let (_, out) = run(request(&env.server.url, body, true, ClientFormat::Chat), "auto").await.unwrap();
        assert_eq!((env.legacy.load(Ordering::SeqCst), env.create.load(Ordering::SeqCst)), (1, 1), "legacy and create calls");
        for want in [r#""content":"hello""#, r#""reasoning_content":"think""#, r#""finish_reason":"stop""#, "data: [DONE]"] {
            assert!(out.contains(want), "client SSE missing {want:?}: {out}");
        }
        assert_eq!(out.matches("data: [DONE]").count(), 1, "exactly one [DONE]: {out}");
    }

    // go: internal/proxy/executor/kiro_createresponse_test.go::TestForwardKiroCreateResponseAutoGeneric429NoFallback
    #[tokio::test]
    async fn auto_mode_keeps_a_generic_429() {
        let env = env((429, r#"{"message":"rate limited"}"#), (200, CR_SSE)).await;
        let body: Value = serde_json::from_str(CS_BODY).unwrap();
        let (status, out) = run(request(&env.server.url, body, true, ClientFormat::Chat), "auto").await.unwrap();
        assert_eq!(env.create.load(Ordering::SeqCst), 0, "a generic 429 must not call CreateResponse");
        assert_eq!(status, 429, "the original status is kept");
        assert!(out.contains("rate limited"), "{out}");
    }

    // go: internal/proxy/executor/kiro_createresponse_test.go::TestForwardKiroCreateResponseAutoNonOKPassthrough
    #[tokio::test]
    async fn auto_mode_reports_the_create_response_refusal() {
        let env = env(
            (429, r#"{"message":"USER_REQUEST_RATE_EXCEEDED"}"#),
            (403, r#"{"message":"bearer token expired"}"#),
        )
        .await;
        let body: Value = serde_json::from_str(CS_BODY).unwrap();
        let (status, out) = run(request(&env.server.url, body, true, ClientFormat::Chat), "auto").await.unwrap();
        assert_eq!(env.create.load(Ordering::SeqCst), 1);
        assert_eq!(status, 403, "the CreateResponse status, not the legacy 429");
        assert!(out.contains("bearer token expired"), "{out}");
    }

    // go: internal/proxy/executor/kiro_createresponse_test.go::TestForwardKiroCreateResponseOffNoFallback
    #[tokio::test]
    async fn off_mode_never_calls_create_response() {
        let env = env((429, r#"{"message":"USER_REQUEST_RATE_EXCEEDED"}"#), (200, CR_SSE)).await;
        let body: Value = serde_json::from_str(CS_BODY).unwrap();
        let (status, _) = run(request(&env.server.url, body, true, ClientFormat::Chat), "off").await.unwrap();
        assert_eq!(status, 429, "the original error");
        assert_eq!(env.create.load(Ordering::SeqCst), 0, "off mode must not call CreateResponse");
    }

    // go: internal/proxy/executor/kiro_createresponse_test.go::TestForwardKiroCreateResponseNonStreamFold
    #[tokio::test]
    async fn always_mode_folds_a_non_stream_answer_into_chat_json() {
        let env = env((200, ""), (200, CR_SSE)).await;
        let body: Value = serde_json::from_str(CS_BODY).unwrap();
        let (_, out) = run(request(&env.server.url, body, false, ClientFormat::Chat), "always").await.unwrap();
        assert!(out.contains(r#""object":"chat.completion""#), "expected folded chat.completion JSON, got {out}");
        assert!(out.contains("hello"), "folded response missing content: {out}");
    }

    // go: internal/proxy/executor/kiro_createresponse_test.go::TestForwardKiroCreateResponseAlwaysSkipsLegacy
    #[tokio::test]
    async fn always_mode_skips_the_legacy_endpoint() {
        let env = env((200, ""), (200, CR_SSE)).await;
        let body: Value = serde_json::from_str(CS_BODY).unwrap();
        let (_, out) = run(request(&env.server.url, body, true, ClientFormat::Chat), "always").await.unwrap();
        assert_eq!(env.legacy.load(Ordering::SeqCst), 0, "always mode must not call legacy");
        assert_eq!(env.create.load(Ordering::SeqCst), 1, "always mode must call CreateResponse once");
        assert!(out.contains("data: [DONE]"), "missing DONE: {out}");
    }

    /// One AWS EventStream frame per `(type, payload)`.
    fn frames(events: &[(&str, &str)]) -> Vec<u8> {
        events.iter().flat_map(|(kind, payload)| crate::providers::kiro::test_event(kind, payload)).collect()
    }

    async fn legacy_upstream(status: u16, content_type: &'static str, body: Vec<u8>) -> (Mock, Arc<parking_lot::Mutex<Value>>) {
        let seen = Arc::new(parking_lot::Mutex::new(Value::Null));
        let log = seen.clone();
        let server = mock(move |_, request| {
            *log.lock() = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
            Reply::new(status, body.clone()).header("content-type", content_type)
        })
        .await;
        (server, seen)
    }

    const EVENTSTREAM: &str = "application/vnd.amazon.eventstream";

    // go: internal/proxy/executor/kiro_test.go::TestKiroUpstreamBody_ConvertsOpenAIToConversationState
    #[tokio::test]
    async fn an_openai_body_is_sent_as_a_conversation_state() {
        let (server, seen) = legacy_upstream(200, EVENTSTREAM, Vec::new()).await;
        let body = json!({"model":"kr/claude-sonnet-4.5","messages":[{"role":"user","content":"hi"}],"stream":false});
        // An empty eventstream is an error or an empty answer; the wire format is the point.
        let _ = run(request(&server.url, body, false, ClientFormat::Chat), "off").await;
        let sent = seen.lock().clone();
        assert!(sent.get("conversationState").is_some(), "upstream body missing conversationState (would 400): {sent}");
        assert!(sent.get("systemPrompt").is_none(), "upstream body must not carry top-level systemPrompt");
    }

    // go: internal/proxy/executor/kiro_test.go::TestKiroUpstreamBody_PassesThroughConversationState
    #[tokio::test]
    async fn a_conversation_state_body_stays_an_envelope() {
        let (server, seen) = legacy_upstream(200, EVENTSTREAM, Vec::new()).await;
        let body = json!({"conversationState":{"chatTriggerType":"MANUAL","conversationId":"x","currentMessage":{"userInputMessage":{"content":"hi","modelId":"m","origin":"AI_EDITOR"}},"history":[]}});
        let _ = run(request(&server.url, body, true, ClientFormat::Chat), "off").await;
        let sent = seen.lock().clone();
        assert!(sent["conversationState"].is_object(), "MITM passthrough lost conversationState: {sent}");
        assert!(sent.get("messages").is_none(), "MITM passthrough should not inject an OpenAI messages array");
        assert_eq!(sent["conversationState"]["conversationId"], "x");
    }

    // go: internal/proxy/executor/kiro_test.go::TestKiroUpstreamBody_StripsProviderPrefixAndSuffixes
    #[tokio::test]
    async fn the_provider_prefix_and_thinking_suffix_never_reach_upstream() {
        let (server, seen) = legacy_upstream(200, EVENTSTREAM, Vec::new()).await;
        let body = json!({"model":"kr/claude-sonnet-4.5-thinking","messages":[{"role":"user","content":"hi"}]});
        let mut req = request(&server.url, body, true, ClientFormat::Chat);
        req.model = String::new();
        let _ = run(req, "off").await;
        let sent = seen.lock().to_string();
        assert!(sent.contains(r#""modelId":"claude-sonnet-4.5""#), "expected stripped modelId claude-sonnet-4.5, got {sent}");
        assert!(!sent.contains("kr/"), "provider prefix leaked into body: {sent}");
    }

    // go: internal/proxy/executor/kiro_test.go::TestForwardKiro_NonStreamReturnsJSONCompletion
    #[tokio::test]
    async fn a_non_stream_request_is_answered_with_json() {
        let events = frames(&[
            ("assistantResponseEvent", r#"{"content":"Hey"}"#),
            ("assistantResponseEvent", r#"{"content":" there"}"#),
        ]);
        let (server, _) = legacy_upstream(200, EVENTSTREAM, events).await;
        let body = json!({"model":"kr/claude-sonnet-4.5","messages":[{"role":"user","content":"hi"}],"stream":false});
        let response = KiroExecutor
            .forward(request(&server.url, body, false, ClientFormat::Chat), "off", std::time::Duration::ZERO)
            .await
            .expect("ForwardKiro");
        assert_eq!(response.headers[http::header::CONTENT_TYPE], "application/json");
        let out: Value = serde_json::from_str(&drain(response.body).await).expect("body is JSON");
        assert_eq!(out["object"], "chat.completion");
        assert_eq!(out["choices"].as_array().map(Vec::len), Some(1));
        assert_eq!(out["choices"][0]["message"]["content"], "Hey there");
        assert_eq!(out["choices"][0]["finish_reason"], "stop");
    }

    // go: internal/proxy/executor/kiro_test.go::TestForwardKiro_StreamStillEmitsSSE
    #[tokio::test]
    async fn a_stream_request_still_answers_with_an_event_stream() {
        let events = frames(&[("assistantResponseEvent", r#"{"content":"Hey"}"#)]);
        let (server, _) = legacy_upstream(200, EVENTSTREAM, events).await;
        let body = json!({"model":"kr/claude-sonnet-4.5","messages":[{"role":"user","content":"hi"}],"stream":true});
        let response = KiroExecutor
            .forward(request(&server.url, body, true, ClientFormat::Chat), "off", std::time::Duration::ZERO)
            .await
            .expect("ForwardKiro");
        assert_eq!(response.headers[http::header::CONTENT_TYPE], "text/event-stream");
        let out = drain(response.body).await;
        assert!(out.contains(r#""content":"Hey""#), "stream body missing the assistant delta: {out}");
        assert!(out.contains("data: [DONE]"), "stream body missing the terminal frame: {out}");
    }

    // go: internal/proxy/executor/kiro_test.go::TestHandleKiroStream_ClaudeClientGetsAnthropicSSE
    #[tokio::test]
    async fn a_claude_stream_client_gets_anthropic_sse() {
        let events = frames(&[("assistantResponseEvent", r#"{"content":"KIRO-OK"}"#)]);
        let (server, _) = legacy_upstream(200, EVENTSTREAM, events).await;
        let body: Value = serde_json::from_str(CS_BODY).unwrap();
        let (_, out) = run(request(&server.url, body, true, ClientFormat::Claude), "off").await.unwrap();
        for want in ["event: message_start", "event: content_block_delta", "event: message_stop", "KIRO-OK"] {
            assert!(out.contains(want), "missing {want:?} in:\n{out}");
        }
        assert!(!out.contains("chat.completion.chunk") && !out.contains("[DONE]"), "chat-shaped SSE reached a Claude client:\n{out}");
    }

    // go: internal/proxy/executor/kiro_test.go::TestHandleKiroNonStream_ClaudeClientStillFoldsToClaudeJSON
    #[tokio::test]
    async fn a_claude_non_stream_client_gets_one_folded_document() {
        let events = frames(&[("assistantResponseEvent", r#"{"content":"KIRO-OK"}"#)]);
        let (server, _) = legacy_upstream(200, EVENTSTREAM, events).await;
        let body: Value = serde_json::from_str(CS_BODY).unwrap();
        let (_, out) = run(request(&server.url, body, false, ClientFormat::Claude), "off").await.unwrap();
        assert!(!out.contains("event: ") && !out.contains("chat.completion"), "non-streaming answer must be one folded JSON document: {out}");
        assert!(out.contains("KIRO-OK"), "answer text missing: {out}");
        serde_json::from_str::<Value>(&out).expect("one JSON document");
    }

    // go: internal/proxy/executor/kiro_test.go::TestHandleKiroStream_ContextUsageBecomesPromptTokens
    #[tokio::test]
    async fn context_usage_becomes_prompt_tokens() {
        let events = frames(&[
            ("assistantResponseEvent", r#"{"content":"ok"}"#),
            ("contextUsageEvent", r#"{"contextUsagePercentage":25}"#),
            ("meteringEvent", r#"{"unit":"credit","unitPlural":"credits","usage":4.3}"#),
        ]);
        let (server, _) = legacy_upstream(200, EVENTSTREAM, events).await;
        let window = busbar_providers::caps::get_capabilities_for_model("kiro", "claude-opus-5-5").context_window;
        if window == 0 {
            return; // Go skips: the catalog has no context window for kiro claude-opus-5-5
        }
        // The live chat path leaves the model name empty; the model comes from the body.
        let body = json!({"model":"kr/claude-opus-5-5-thinking","conversationState":{"currentMessage":{"userInputMessage":{"content":"hi","modelId":"claude-opus-5-5"}},"history":[]}});
        let mut req = request(&server.url, body, true, ClientFormat::Chat);
        req.model = String::new();
        let response = KiroExecutor
            .forward(req, "off", std::time::Duration::ZERO)
            .await
            .expect("ForwardKiro");
        let metrics = response.metrics.clone();
        drain(response.body).await;
        let usage = metrics.usage().expect("no usage recorded");
        assert_eq!(usage.prompt_tokens, u64::from(window) / 4, "25% of {window}");
    }
}
