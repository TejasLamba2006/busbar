use crate::providers::chat_client::{ClientWire, chunk, client_document};
use crate::{
    ByteStream, ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor, shared_http_pool,
};
use async_trait::async_trait;
use bytes::Bytes;
use busbar_core::{Error, Result, Usage, sse::SseParser};
use serde_json::{Value, json};
use std::sync::Arc;

pub struct TraeExecutor;
#[async_trait]
impl Executor for TraeExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        let model = req
            .body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(&req.model);
        let (mode, strategy, model_name) = mode(model);
        let base = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or(&req.upstream.url)
            .trim_end_matches('/')
            .to_owned();
        let create_url = format!("{base}/chat_sessions");
        let client = shared_http_pool()
            .egress_client(req.proxy_url.as_deref(), "rustls", &create_url, &req.conn_data)
            .await?;
        let query = flatten(
            req.body
                .get("messages")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default(),
        );
        let common = json!({"language":"en-us","app_language":"en","quality":"stable","app_version":"1.0.0.1229","web_id":"","user_identity":"Free","is_freshman":"0","biz_user_id":"","user_unique_id":"","scope":"marscode-us","tenant":"marscode","region":"US-East","aiRegion":"US-East","is_privacy_mode":0,"privacy_mode":"off","solo_chat_mode":mode});
        let create_body = json!({"mode":mode,"environment_id":"default","initial_message":{"chat_session_id":"","content":[],"query":query,"model_name":model_name,"agent_type":"solo_agent_remote","model_selection_strategy":strategy,"common_params":common.to_string()},"env":"remote","auto_create_project":false,"origin":"web"});
        let mut headers = http::HeaderMap::new();
        for(name,value)in [("authorization",format!("Cloud-IDE-JWT {}",req.credential)),("content-type","application/json".into()),("x-trae-client-type","web".into()),("x-preferenced-language","en".into()),("x-user-region","US".into()),("referer","https://solo.trae.ai/".into()),("user-agent","Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36".into()),("accept",if req.stream{"text/event-stream".into()}else{"application/json".into()})]{headers.insert(http::header::HeaderName::from_bytes(name.as_bytes()).map_err(|e|Error::bad_request(e.to_string()))?,http::header::HeaderValue::from_str(&value).map_err(|e|Error::bad_request(e.to_string()))?);}
        for (name, value) in &req.upstream.headers {
            let name = http::header::HeaderName::from_bytes(name.as_bytes())
                .map_err(|e| Error::bad_request(e.to_string()))?;
            let value = http::header::HeaderValue::from_str(value)
                .map_err(|e| Error::bad_request(e.to_string()))?;
            headers.insert(name, value);
        }
        let response = client
            .post(&create_url)
            .headers(headers.clone())
            .json(&create_body)
            .send()
            .await
            .map_err(|e| Error::Transport(e.to_string()))?;
        let status = response.status().as_u16();
        let bytes = response
            .bytes()
            .await
            .map_err(|e| Error::Transport(e.to_string()))?;
        if !(200..300).contains(&status) {
            return Err(Error::Upstream {
                status,
                body: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }
        let created: Value = serde_json::from_slice(&bytes)
            .map_err(|e| Error::Transport(format!("invalid Trae session response: {e}")))?;
        let session = created
            .pointer("/data/chat_session_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::Upstream {
                status: 502,
                body: String::from_utf8_lossy(&bytes).into_owned(),
            })?;
        let message = created
            .pointer("/data/message_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::Upstream {
                status: 502,
                body: String::from_utf8_lossy(&bytes).into_owned(),
            })?;
        if created.get("code").and_then(Value::as_i64) != Some(0) {
            return Err(Error::Upstream {
                status: 502,
                body: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }
        let events_url = format!(
            "{base}/chat_sessions/{}/events?reply_to_message_id={}",
            urlencoding::encode(session),
            urlencoding::encode(message)
        );
        let response = client
            .get(events_url)
            .headers(headers)
            .send()
            .await
            .map_err(|e| Error::Transport(e.to_string()))?;
        let status = response.status().as_u16();
        let event_headers = response.headers().clone();
        if !(200..300).contains(&status) {
            let bytes = response
                .bytes()
                .await
                .map_err(|e| Error::Transport(e.to_string()))?;
            return Err(Error::Upstream {
                status,
                body: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }
        let metrics = Arc::new(ExecMetrics::default());
        let idle = crate::executors::provider_stall_timeout(&req);
        let response_id = format!("chatcmpl-trae-{}", chrono::Utc::now().timestamp_millis());
        let created = chrono::Utc::now().timestamp();
        let mut turn = Turn::new(metrics.clone());
        let mut upstream = Box::pin(response.bytes_stream());
        if !req.stream {
            let mut parser = SseParser::new();
            let mut failure = None;
            'read: loop {
                let bytes = match crate::stall::next_chunk(&mut upstream, idle).await {
                    Ok(Some(bytes)) => bytes,
                    Ok(None) => break,
                    Err(error) => {
                        failure = Some(error.to_string());
                        break;
                    }
                };
                metrics.mark_ttft(req.started);
                for event in parser.push(&bytes) {
                    turn.on_event(&event);
                    if turn.stop {
                        break 'read;
                    }
                }
            }
            if !turn.stop {
                for event in parser.finish() {
                    turn.on_event(&event);
                    if turn.stop {
                        break;
                    }
                }
            }
            if let Some(message) = failure {
                return Err(upstream_error(&format!("trae: {message}")));
            }
            if let Some(message) = turn.failure() {
                return Err(upstream_error(&message));
            }
            let mut completion = json!({"id":response_id,"object":"chat.completion","created":created,"model":req.model,"choices":[{"index":0,"message":{"role":"assistant","content":turn.full()},"finish_reason":"stop"}]});
            if let Some(usage) = turn.usage {
                completion["usage"] = usage_json(&usage);
            }
            let completion = client_document(completion, req.client_format)?;
            return Ok(ExecResponse {
                status,
                headers: event_headers,
                body: ExecBody::Buffered(Bytes::from(serde_json::to_vec(&completion)?)),
                metrics,
            });
        }
        let (client_format, model, started) = (req.client_format, req.model.clone(), req.started);
        let stream_metrics = metrics.clone();
        let stream: ByteStream = Box::pin(async_stream::try_stream! {
            let mut wire = ClientWire::new(client_format);
            let role = chunk(&response_id, created, &model, json!({"role":"assistant"}), None);
            for frame in wire.chunk(&role) {
                yield frame;
            }
            let mut parser = SseParser::new();
            let mut failure = None;
            'read: loop {
                let bytes = match crate::stall::next_chunk(&mut upstream, idle).await {
                    Ok(Some(bytes)) => bytes,
                    Ok(None) => break,
                    Err(error) => {
                        failure = Some(error.to_string());
                        break;
                    }
                };
                for event in parser.push(&bytes) {
                    if let Some(piece) = turn.on_event(&event) {
                        stream_metrics.mark_ttft(started);
                        let delta = chunk(&response_id, created, &model, json!({"content": piece}), None);
                        for frame in wire.chunk(&delta) {
                            yield frame;
                        }
                    }
                    if turn.stop {
                        break 'read;
                    }
                }
            }
            if !turn.stop && failure.is_none() {
                for event in parser.finish() {
                    if let Some(piece) = turn.on_event(&event) {
                        let delta = chunk(&response_id, created, &model, json!({"content": piece}), None);
                        for frame in wire.chunk(&delta) {
                            yield frame;
                        }
                    }
                    if turn.stop {
                        break;
                    }
                }
            }
            // The status is committed: a failure travels in-band and the turn ends.
            if let Some(message) = failure {
                yield wire.error(502, &format!("trae: {message}"));
                return;
            }
            if let Some(message) = turn.failure() {
                yield wire.error(502, &message);
                return;
            }
            let finish = chunk(&response_id, created, &model, json!({}), Some("stop"));
            for frame in wire.chunk(&finish) {
                yield frame;
            }
            if let Some(usage) = turn.usage {
                let mut trailer = chunk(&response_id, created, &model, json!({}), None);
                trailer["choices"] = json!([]);
                trailer["usage"] = usage_json(&usage);
                for frame in wire.chunk(&trailer) {
                    yield frame;
                }
            }
            for frame in wire.close() {
                yield frame;
            }
        });
        Ok(ExecResponse {
            status,
            headers: event_headers,
            body: ExecBody::Stream(stream),
            metrics,
        })
    }
}

fn upstream_error(message: &str) -> Error {
    Error::Upstream {
        status: 502,
        body: json!({"error":{"message":message,"type":"api_error","code":""}}).to_string(),
    }
}

fn usage_json(usage: &Usage) -> Value {
    json!({"prompt_tokens":usage.prompt_tokens,"completion_tokens":usage.completion_tokens,"total_tokens":usage.total()})
}

/// One Trae turn (Go `traeTextState` and the shared event handler). Assistant text arrives in
/// `plan_item` events under `thought`, cumulative per plan-item id; per id the longest wins and
/// only the tail beyond what was already sent is emitted.
struct Turn {
    order: Vec<String>,
    thoughts: std::collections::HashMap<String, String>,
    sent: usize,
    usage: Option<Usage>,
    error: Option<(String, String)>,
    stop: bool,
    metrics: Arc<ExecMetrics>,
}

impl Turn {
    fn new(metrics: Arc<ExecMetrics>) -> Self {
        Self {
            order: Vec::new(),
            thoughts: std::collections::HashMap::new(),
            sent: 0,
            usage: None,
            error: None,
            stop: false,
            metrics,
        }
    }

    fn full(&self) -> String {
        self.order
            .iter()
            .filter_map(|id| self.thoughts.get(id))
            .map(String::as_str)
            .collect()
    }

    /// Handles one event; returns the new text it carries, if any.
    fn on_event(&mut self, event: &busbar_core::sse::SseEvent) -> Option<String> {
        let name = event.event.as_deref().unwrap_or_default();
        // Data that is not JSON passes through as `{"_raw": ...}`.
        let data = serde_json::from_str::<Value>(&event.data)
            .unwrap_or_else(|_| json!({"_raw": event.data}));
        match name {
            "error" => {
                let text = |key: &str| match data.get(key) {
                    Some(Value::String(text)) => text.clone(),
                    Some(other) if !other.is_null() => other.to_string(),
                    _ => String::new(),
                };
                self.error = Some((text("code"), text("message")));
                self.stop = true;
            }
            "token_usage" => {
                let usage = parse_usage(&data);
                self.metrics.set_usage(usage);
                self.usage = Some(usage);
            }
            "plan_item" => {
                let id = data.get("id").and_then(Value::as_str).unwrap_or_default();
                let thought = data.get("thought").and_then(Value::as_str).unwrap_or_default();
                return self.render(id, thought);
            }
            "done" => self.stop = true,
            _ => {}
        }
        None
    }

    fn render(&mut self, id: &str, thought: &str) -> Option<String> {
        if id.is_empty() {
            return None;
        }
        if !self.thoughts.contains_key(id) {
            self.order.push(id.to_owned());
            self.thoughts.insert(id.to_owned(), String::new());
        }
        if !thought.is_empty() && thought.len() >= self.thoughts[id].len() {
            self.thoughts.insert(id.to_owned(), thought.to_owned());
        }
        let full = self.full();
        self.sent = self.sent.min(full.len());
        let piece = full.get(self.sent..).unwrap_or_default().to_owned();
        self.sent = full.len();
        (!piece.is_empty()).then_some(piece)
    }

    fn failure(&self) -> Option<String> {
        self.error
            .as_ref()
            .map(|(code, message)| format!("trae {code}: {message}"))
    }
}

fn mode(model: &str) -> (&'static str, &'static str, &str) {
    match model.trim().to_ascii_lowercase().as_str() {
        "work" | "auto-work" | "solo-work" => ("work", "auto", ""),
        "" | "auto" => ("code", "auto", ""),
        _ => ("code", "manual", model),
    }
}
fn flatten(messages: &[Value]) -> String {
    let parts = messages
        .iter()
        .map(|message| {
            let role = message.get("role").and_then(Value::as_str).unwrap_or("");
            let content = match message.get("content") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Array(parts)) => parts
                    .iter()
                    .filter_map(|part| {
                        part.as_str()
                            .or_else(|| part.get("text").and_then(Value::as_str))
                    })
                    .collect(),
                _ => String::new(),
            };
            match role {
                "system" => format!("[System]\n{content}"),
                "assistant" => format!("[Assistant]\n{content}"),
                _ => content,
            }
        })
        .collect::<Vec<String>>()
        .join("\n\n");
    serde_json::to_string(&[json!({"type":"text","data":{"content":parts}})]).unwrap_or_default()
}
fn parse_usage(value: &Value) -> Usage {
    Usage {
        prompt_tokens: value
            .get("prompt_tokens")
            .and_then(Value::as_u64)
            .unwrap_or_default(),
        completion_tokens: value
            .get("completion_tokens")
            .and_then(Value::as_u64)
            .unwrap_or_default(),
        ..Default::default()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        body::Bytes as BodyBytes,
        extract::State,
        routing::{get, post},
    };
    use tokio::net::TcpListener;

    async fn create_session(
        State(seen): State<Arc<std::sync::Mutex<bool>>>,
        body: BodyBytes,
    ) -> (http::StatusCode, String) {
        let request: Value = serde_json::from_slice(&body).expect("JSON request");
        assert_eq!(
            request["initial_message"]["model_selection_strategy"],
            "auto"
        );
        *seen.lock().expect("test state lock") = true;
        (
            http::StatusCode::OK,
            json!({"code":0,"data":{"chat_session_id":"sess","message_id":"msg"}}).to_string(),
        )
    }
    async fn event_stream() -> (http::StatusCode, String) {
        (http::StatusCode::OK, "event: plan_item\ndata: {\"id\":\"p1\",\"thought\":\"Hello\"}\n\nevent: token_usage\ndata: {\"prompt_tokens\":2,\"completion_tokens\":11,\"total_tokens\":13}\n\nevent: done\ndata: {}\n\n".to_owned())
    }
    #[tokio::test]
    async fn test_forward_trae_non_stream_mock_server() {
        let seen = Arc::new(std::sync::Mutex::new(false));
        let app = Router::new()
            .route("/chat_sessions", post(create_session))
            .route("/chat_sessions/{id}/events", get(event_stream))
            .with_state(seen.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move { axum::serve(listener, app).await.expect("server") });
        let mut conn_data = serde_json::Map::new();
        conn_data.insert("allowPrivateNetworking".into(), json!(true));
        let request = ExecRequest {
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            provider: "trae".into(),
            model: "auto".into(),
            upstream: crate::Upstream {
                url: format!("http://{address}"),
                format: busbar_providers::registry::ProviderFormat::OpenAi,
                auth_header: None,
                auth_scheme: busbar_providers::registry::AuthScheme::Bearer,
                headers: vec![],
            },
            credential: "jwt-token".into(),
            body: json!({"model":"auto","messages":[{"role":"user","content":"hi"}]}),
            stream: false,
            client_format: busbar_core::ClientFormat::Chat,
            connection_id: String::new(),
            auth_type: "apikey".into(),
            api_key_id: String::new(),
            session_id: String::new(),
            conn_data,
            proxy_url: None,
            started: std::time::Instant::now(),
        };
        let result = TraeExecutor
            .execute(request)
            .await
            .expect("executor response");
        let ExecBody::Buffered(bytes) = result.body else {
            panic!("expected buffered completion");
        };
        let completion: Value = serde_json::from_slice(&bytes).expect("completion JSON");
        assert!(*seen.lock().expect("test state lock"));
        assert_eq!(completion["choices"][0]["message"]["content"], "Hello");
        assert_eq!(completion["usage"]["total_tokens"], 13);
        server.abort();
    }
}
