use async_trait::async_trait;
use bytes::Bytes;
use busbar_core::{Error, Result};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::providers::chat_client::{ClientWire, chunk, client_document};
use crate::{ByteStream, ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor};

#[path = "perplexity_web_payload.rs"]
mod payload;
#[path = "perplexity_web_stream.rs"]
mod stream;
use payload::{
    messages as parse_messages, model as resolve_model, query as build_query, session_lookup,
    store_session,
};

fn build_envelope(query: &str, mode: &str, preference: &str, backend: Option<String>) -> Value {
    json!({"query_str":query,"params":{"query_str":query,"search_focus":"internet","mode":mode,"model_preference":preference,"sources":["web"],"attachments":[],"frontend_uuid":uuid::Uuid::new_v4().to_string(),"frontend_context_uuid":uuid::Uuid::new_v4().to_string(),"version":"2.18","language":"en-US","timezone":"UTC","search_recency_filter":null,"is_incognito":true,"use_schematized_api":true,"last_backend_uuid":backend}})
}

pub struct PerplexityWebExecutor;

#[async_trait]
impl Executor for PerplexityWebExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        let messages = req
            .body
            .get("messages")
            .and_then(Value::as_array)
            .filter(|messages| !messages.is_empty())
            .ok_or_else(|| Error::bad_request("Missing or empty messages array"))?;
        let (system, history, current) = parse_messages(messages);
        let connection_id = req.connection_id.clone();
        let follow_up = session_lookup(&connection_id, &history);
        let (mode, preference) = resolve_model(
            &req.model,
            req.body.get("thinking").and_then(Value::as_bool) == Some(true)
                || req
                    .body
                    .get("reasoning_effort")
                    .and_then(Value::as_str)
                    .is_some_and(|effort| !effort.is_empty() && effort != "none"),
        );
        let query = build_query(
            &system,
            &history,
            &current,
            req.body.get("tools"),
            follow_up.is_some(),
        );
        if query.trim().is_empty() {
            return Err(Error::bad_request("Empty query after processing"));
        }
        let url = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or(&req.upstream.url);
        let client = crate::pool::shared_http_pool()
            .egress_client(req.proxy_url.as_deref(), "rustls", url, &req.conn_data)
            .await?;
        let mut request = client.post(url).header("content-type", "application/json").header("accept", "text/event-stream")
            .header("origin", "https://www.perplexity.ai").header("referer", "https://www.perplexity.ai/")
            .header("user-agent", "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36")
            .header("X-App-ApiClient", "default").header("X-App-ApiVersion", "2.18");
        if let Some(token) = req
            .conn_data
            .get("accessToken")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
        {
            request = request.bearer_auth(token);
        } else {
            request = request.header(
                "cookie",
                format!("__Secure-next-auth.session-token={}", req.credential),
            );
        }
        let envelope = build_envelope(&query, mode, &preference, follow_up);
        let response = request
            .json(&envelope)
            .send()
            .await
            .map_err(|error| Error::Transport(error.to_string()))?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let metrics = Arc::new(ExecMetrics::default());
        if !(200..300).contains(&status) {
            let message = match status {
                401 | 403 => "Perplexity auth failed — the session cookie may be expired. Re-paste your __Secure-next-auth.session-token.".to_owned(),
                429 => "Perplexity rate limited. Wait a moment and retry.".to_owned(),
                _ => format!("Perplexity returned HTTP {status}"),
            };
            return openai_error(status, &message, headers, metrics);
        }
        let idle = crate::executors::provider_stall_timeout(&req);
        let id = format!("chatcmpl-pplx-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let created = chrono::Utc::now().timestamp();
        let mut upstream = Box::pin(response.bytes_stream());
        let mut reader = stream::Reader::default();
        if req.stream {
            let (client_format, model, started) = (req.client_format, req.model.clone(), req.started);
            let stream_metrics = metrics.clone();
            let body: ByteStream = Box::pin(async_stream::try_stream! {
                let mut wire = ClientWire::new(client_format);
                let role = chunk(&id, created, &model, json!({"role":"assistant"}), None);
                for frame in wire.chunk(&role) {
                    yield frame;
                }
                let mut failure = None;
                'read: loop {
                    let events = match crate::stall::next_chunk(&mut upstream, idle).await {
                        Ok(Some(bytes)) => reader.push(&bytes),
                        Ok(None) => reader.finish(),
                        Err(error) => {
                            failure = Some(error);
                            break;
                        }
                    };
                    let ended = events.iter().any(|event| matches!(event, stream::Event::Done | stream::Event::Error(_)));
                    for event in events {
                        let delta = match event {
                            stream::Event::Thinking(text) => json!({"reasoning_content": format!("{text}\n")}),
                            stream::Event::Error(message) => json!({"content": format!("[Error: {message}]")}),
                            stream::Event::Delta(text) => match stream::clean(&text, false) {
                                cleaned if cleaned.is_empty() => continue,
                                cleaned => json!({"content": cleaned}),
                            },
                            stream::Event::Done => continue,
                        };
                        stream_metrics.mark_ttft(started);
                        for frame in wire.chunk(&chunk(&id, created, &model, delta, None)) {
                            yield frame;
                        }
                    }
                    if ended {
                        break 'read;
                    }
                }
                // A read failure is committed to the client in-band; the session is only
                // remembered for a turn that finished.
                if let Some(error) = failure {
                    yield wire.error(502, &error.to_string());
                    return;
                }
                for frame in wire.chunk(&chunk(&id, created, &model, json!({}), Some("stop"))) {
                    yield frame;
                }
                for frame in wire.close() {
                    yield frame;
                }
                store_session(&connection_id, &history, &current, &stream::clean(reader.answer(), true), Some(reader.backend().to_owned()).filter(|id| !id.is_empty()));
            });
            return Ok(ExecResponse {
                status,
                headers: rebuilt_headers(&headers, "text/event-stream"),
                body: ExecBody::Stream(body),
                metrics,
            });
        }
        let mut thinking = Vec::new();
        let mut error = None;
        'read: loop {
            let events = match crate::stall::next_chunk(&mut upstream, idle).await? {
                Some(bytes) => {
                    metrics.mark_ttft(req.started);
                    reader.push(&bytes)
                }
                None => reader.finish(),
            };
            for event in events {
                match event {
                    stream::Event::Thinking(text) => thinking.push(text),
                    stream::Event::Error(message) => error = Some(message),
                    stream::Event::Delta(_) => {}
                    stream::Event::Done => break 'read,
                }
            }
        }
        if let Some(message) = error {
            return openai_error(502, &message, headers, metrics);
        }
        let answer = stream::clean(reader.answer(), true);
        store_session(&connection_id, &history, &current, &answer, Some(reader.backend().to_owned()).filter(|id| !id.is_empty()));
        let mut message = json!({"role":"assistant","content":answer});
        if !thinking.is_empty() {
            message["reasoning_content"] = json!(thinking.join("\n"));
        }
        // Perplexity reports no counts; the estimate is the one Go reports for a folded answer.
        let usage = busbar_core::Usage {
            prompt_tokens: current.len().div_ceil(4) as u64,
            completion_tokens: answer.len().div_ceil(4) as u64,
            ..Default::default()
        };
        metrics.set_usage(usage);
        let completion = json!({"id":id,"object":"chat.completion","created":created,"model":req.model,"system_fingerprint":null,"choices":[{"index":0,"message":message,"finish_reason":"stop","logprobs":null}],"usage":{"prompt_tokens":usage.prompt_tokens,"completion_tokens":usage.completion_tokens,"total_tokens":usage.total()}});
        let completion = client_document(completion, req.client_format)?;
        Ok(ExecResponse {
            status,
            headers: rebuilt_headers(&headers, "application/json"),
            body: ExecBody::Buffered(Bytes::from(serde_json::to_vec(&completion)?)),
            metrics,
        })
    }
}

/// An error answer in the shape every OpenAI client understands (Go `writeOpenAIError`).
fn openai_error(
    status: u16,
    message: &str,
    headers: http::HeaderMap,
    metrics: Arc<ExecMetrics>,
) -> Result<ExecResponse> {
    Ok(ExecResponse {
        status,
        headers: rebuilt_headers(&headers, "application/json"),
        body: ExecBody::Buffered(Bytes::from(serde_json::to_vec(
            &json!({"error":{"message":message,"type":"upstream_error"}}),
        )?)),
        metrics,
    })
}

fn rebuilt_headers(upstream: &http::HeaderMap, content_type: &'static str) -> http::HeaderMap {
    let mut headers = upstream.clone();
    for name in [
        http::header::CONTENT_LENGTH,
        http::header::CONTENT_ENCODING,
        http::header::TRANSFER_ENCODING,
    ] {
        headers.remove(name);
    }
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static(content_type),
    );
    headers
}

#[cfg(test)]
mod tests {
    use super::*;

    // go: internal/proxy/executor/perplexity_web_test.go::TestBuildPplxEnvelopeShape
    #[test]
    fn envelope_contains_go_contract_fields() {
        let envelope = build_envelope("q", "copilot", "gpt54", None);
        let params = &envelope["params"];
        assert_eq!(params["mode"], "copilot");
        assert_eq!(params["model_preference"], "gpt54");
        assert_eq!(params["version"], "2.18");
        assert!(params["frontend_uuid"].as_str().is_some_and(|value| !value.is_empty()));
        assert!(params["last_backend_uuid"].is_null());
    }

    // go: internal/proxy/executor/perplexity_web_test.go::TestForwardPerplexityWebAuthFailure
    #[tokio::test]
    async fn auth_failure_exposes_recovery_hint() {
        let upstream = crate::go_tests::support::mock_fixed(401, "expired").await;
        let mut req = crate::go_tests::exec::exec(
            "perplexity-web", "pplx-auto", &upstream.url, busbar_providers::registry::ProviderFormat::OpenAi,
            busbar_core::ClientFormat::Chat, json!({"model":"pplx-auto","messages":[{"role":"user","content":"hi"}]}), false,
        );
        req.credential = "cookie".into();
        req.conn_data.insert("baseUrl".into(), json!(upstream.url));
        let response = PerplexityWebExecutor.execute(req).await.unwrap();
        assert_eq!(response.status, 401);
        let crate::ExecBody::Buffered(body) = response.body else { panic!("auth error must be buffered") };
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(body.contains("__Secure-next-auth.session-token"));
        assert!(body.contains("session cookie"), "error does not say how to recover: {body}");
    }

    // go: internal/proxy/executor/perplexity_web_test.go::TestForwardPerplexityWebRejectsEmptyMessages
    #[tokio::test]
    async fn rejects_empty_messages_before_upstream() {
        let upstream = crate::go_tests::support::mock_fixed(200, "").await;
        let mut req = crate::go_tests::exec::exec(
            "perplexity-web", "pplx-auto", &upstream.url, busbar_providers::registry::ProviderFormat::OpenAi,
            busbar_core::ClientFormat::Chat, json!({"model":"pplx-auto","messages":[]}), false,
        );
        req.conn_data.insert("baseUrl".into(), json!(upstream.url));
        assert!(PerplexityWebExecutor.execute(req).await.is_err());
        assert_eq!(upstream.hits(), 0);
    }

    #[test]
    fn mapped_reasoning_model_selects_perplexity_thinking_backend() {
        assert_eq!(
            payload::model("pplx-gpt", true),
            ("copilot", "gpt54_thinking".to_owned())
        );
        assert_eq!(payload::model("pplx-auto", false).0, "concise");
    }
}
