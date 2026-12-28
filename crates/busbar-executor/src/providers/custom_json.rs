use std::{sync::Arc, time::{SystemTime, UNIX_EPOCH}};

use async_trait::async_trait;
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, header};
use busbar_core::{Error, Result};
use serde_json::{Value, json};
use uuid::Uuid;
use busbar_policy::customjson;

use crate::{ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor, shared_http_pool, providers::web_output::{ChunkSink, completion_body}};

#[cfg(test)]
#[path = "custom_json_go_test.rs"]
mod tests;

const MAX_RESPONSE_BYTES: usize = 10 << 20;

pub struct CustomJsonExecutor;

#[async_trait]
impl Executor for CustomJsonExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        let (config, endpoint) = customjson::from_connection(&req.conn_data)
            .map_err(|error| Error::Upstream {
                status: 400,
                body: format!("Custom JSON configuration: {error}"),
            })?;
        let model = req.body.get("model").and_then(Value::as_str).unwrap_or(&req.model).to_owned();
        let body = serde_json::to_vec(&req.body)?;
        let payload = customjson::build_request(&config, &model, &body).map_err(|error| {
            Error::Upstream { status: 400, body: format!("Custom JSON request: {error}") }
        })?;
        let configured = customjson::headers(&config, &req.credential)
            .map_err(|error| Error::Upstream { status: 401, body: error })?;
        let mut headers = HeaderMap::new();
        for (name, value) in configured {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|error| Error::bad_request(error.to_string()))?;
            let value = HeaderValue::from_str(&value)
                .map_err(|error| Error::bad_request(error.to_string()))?;
            headers.insert(name, value);
        }
        let allow_private = crate::ssrf::private_networking_allowed(&req.conn_data);
        let client = shared_http_pool()
            .egress_client(req.proxy_url.as_deref(), "rustls", &endpoint, &req.conn_data)
            .await?;
        let method = Method::from_bytes(config.method.as_bytes())
            .map_err(|error| Error::bad_request(error.to_string()))?;
        let timeout = crate::executors::provider_stall_timeout(&req);
        let request = client
            .request(method, &endpoint)
            .headers(headers)
            .body(payload)
            .build()
            .map_err(|error| Error::bad_request(format!("invalid custom JSON request: {error}")))?;
        let pool = shared_http_pool();
        let egress = crate::proxy::Egress::new(
            &pool,
            req.proxy_url.as_deref(),
            "rustls",
            client.dial_url(&endpoint),
            allow_private,
        );
        let response = tokio::time::timeout(timeout, egress.send_once(request))
            .await
            .map_err(|_| Error::Transport("custom JSON upstream request timed out".into()))?
            .map_err(|error| Error::Transport(format!("Custom JSON upstream: {}", error)))?;
        let status = response.status().as_u16();
        let response_headers = response.headers().clone();
        let mut upstream_body = response.bytes_stream();
        let mut response = Vec::new();
        while let Some(chunk) = tokio::time::timeout(
            timeout,
            futures::StreamExt::next(&mut upstream_body),
        )
        .await
        .map_err(|_| Error::Transport("custom JSON upstream response timed out".into()))?
        {
            let chunk = chunk.map_err(|error| Error::Transport(format!("Custom JSON read: {error}")))?;
            let remaining = MAX_RESPONSE_BYTES.saturating_sub(response.len());
            response.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
            if chunk.len() > remaining {
                break;
            }
        }
        let response = Bytes::from(response);
        if !(200..300).contains(&status) {
            return Ok(ExecResponse {
                status,
                headers: response_headers,
                body: ExecBody::Buffered(response),
                metrics: Arc::new(ExecMetrics::default()),
            });
        }
        let text = customjson::extract_text(&config, &response)
            .map_err(|error| Error::Upstream {
                status: 502,
                body: format!("Custom JSON response: {error}"),
            })?;
        let id = format!("chatcmpl-{}", Uuid::new_v4());
        let created = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let completion: Value = serde_json::from_slice(&completion(&id, created, &model, &text))?;
        let body = completion_body(req.client_format, &completion)?;
        let metrics = Arc::new(ExecMetrics::default());
        let mut headers = response_headers;
        if req.stream {
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
            let format = req.client_format;
            let stream = async_stream::stream! {
                let mut sink = ChunkSink::new(format);
                for chunk in [
                    json!({"id":id,"object":"chat.completion.chunk","created":created,"model":model,"choices":[{"index":0,"delta":{"role":"assistant","content":text}}]}),
                    json!({"id":id,"object":"chat.completion.chunk","created":created,"model":model,"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}),
                ] {
                    for frame in sink.feed(&chunk) {
                        yield Ok::<Bytes, Error>(frame);
                    }
                }
                for frame in sink.finish() {
                    yield Ok::<Bytes, Error>(frame);
                }
            };
            Ok(ExecResponse { status: 200, headers, body: ExecBody::Stream(Box::pin(stream)), metrics })
        } else {
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
            Ok(ExecResponse { status: 200, headers, body: ExecBody::Buffered(body), metrics })
        }
    }
}

fn completion(id: &str, created: i64, model: &str, text: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "id":id,"object":"chat.completion","created":created,"model":model,
        "choices":[{"index":0,"message":{"role":"assistant","content":text},"finish_reason":"stop"}]
    })).unwrap_or_default()
}

