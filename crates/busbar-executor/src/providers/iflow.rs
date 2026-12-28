use async_trait::async_trait;
use hmac::{Hmac, Mac};
use busbar_core::{Error, Result};
use serde_json::{Value, json};
use sha2::Sha256;

use crate::{ExecRequest, ExecResponse, Executor, OpenAiExecutor};

type HmacSha256 = Hmac<Sha256>;

pub struct IFlowExecutor;

#[async_trait]
impl Executor for IFlowExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        let object = req
            .body
            .as_object_mut()
            .ok_or_else(|| Error::bad_request("iFlow request body must be an object"))?;
        if req.stream {
            object.insert("stream".into(), Value::Bool(true));
            if let Some(options) = object.get_mut("stream_options") {
                if options.is_null() {
                    *options = json!({"include_usage":true});
                }
            } else {
                object.insert("stream_options".into(), json!({"include_usage":true}));
            }
        }

        let session_id = format!("session-{}", uuid::Uuid::new_v4());
        let timestamp = chrono::Utc::now().timestamp_millis().to_string();
        let user_agent = "iFlow-Cli";
        let signature = sign(&req.credential, user_agent, &session_id, &timestamp)?;
        req.upstream.auth_header = None;
        req.upstream.headers.retain(|(name, _)| {
            !matches!(
                name.to_ascii_lowercase().as_str(),
                "authorization"
                    | "x-iflow-signature"
                    | "x-iflow-timestamp"
                    | "session-id"
                    | "user-agent"
                    | "x-stream-options"
            )
        });
        req.upstream.headers.extend([
            ("User-Agent".into(), user_agent.into()),
            ("session-id".into(), session_id),
            ("x-iflow-timestamp".into(), timestamp),
            ("x-iflow-signature".into(), signature),
        ]);
        if req.stream {
            req.upstream
                .headers
                .push(("X-Stream-Options".into(), "include-usage".into()));
        }
        OpenAiExecutor.execute(req).await
    }
}

fn sign(secret: &str, user_agent: &str, session_id: &str, timestamp: &str) -> Result<String> {
    let payload = format!("{user_agent}:{session_id}:{timestamp}");
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .map_err(|error| Error::bad_request(format!("invalid iFlow HMAC key: {error}")))?;
    mac.update(payload.as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::test_support::{MockResp, header, spawn_mock};
    use crate::{ExecBody, Upstream};
    use futures::StreamExt;
    use http::HeaderMap;
    use busbar_providers::registry::{AuthScheme, ProviderFormat};
    use parking_lot::Mutex;
    use std::sync::Arc;

    type Seen = Arc<Mutex<Vec<(HeaderMap, Value)>>>;

    fn request(url: &str, stream: bool) -> ExecRequest {
        ExecRequest {
            provider: "iflow".into(),
            model: "qwen3-coder-plus".into(),
            upstream: Upstream {
                url: url.into(),
                format: ProviderFormat::OpenAi,
                auth_header: Some("Authorization".into()),
                auth_scheme: AuthScheme::Bearer,
                headers: vec![("x-iflow-signature".into(), "stale".into())],
            },
            credential: "secret".into(),
            body: json!({"model":"qwen3-coder-plus","messages":[{"role":"user","content":"hi"}]}),
            stream,
            client_format: busbar_core::ClientFormat::Chat,
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            connection_id: "iflow-test".into(),
            auth_type: "apikey".into(),
            api_key_id: String::new(),
            session_id: String::new(),
            conn_data: Default::default(),
            proxy_url: None,
            started: std::time::Instant::now(),
        }
    }

    async fn upstream(reply: fn() -> MockResp) -> (String, Seen) {
        let seen = Seen::default();
        let sink = seen.clone();
        let url = spawn_mock(move |req| {
            let body = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            sink.lock().push((req.headers, body));
            reply()
        })
        .await;
        (url, seen)
    }

    fn ok_completion() -> MockResp {
        MockResp::json(200, r#"{"choices":[{"message":{"role":"assistant","content":"answer"}}]}"#)
    }

    fn iflow_stream() -> MockResp {
        MockResp::sse("data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{\"content\":\"hello from iflow\"}}]}\n\ndata: [DONE]\n\n")
    }

    // go: internal/handlers/chat/iflow_handler_test.go::TestForwardIflowRequest_Stream
    #[tokio::test]
    async fn iflow_stream_request_sets_signed_identity_and_usage_options() {
        let (url, seen) = upstream(iflow_stream).await;
        let response = IFlowExecutor.execute(request(&url, true)).await.expect("iFlow response");
        assert_eq!(response.status, 200);
        let ExecBody::Stream(mut stream) = response.body else { panic!("expected SSE stream") };
        while stream.next().await.is_some() {}
        let seen = seen.lock();
        let (headers, body) = &seen[0];
        assert_eq!(header(headers, "user-agent"), "iFlow-Cli");
        for name in ["session-id", "x-iflow-timestamp", "x-iflow-signature"] {
            assert!(!header(headers, name).is_empty(), "{name}");
        }
        assert_ne!(header(headers, "x-iflow-signature"), "stale");
        assert_eq!(header(headers, "x-stream-options"), "include-usage");
        assert_eq!(body["stream_options"]["include_usage"], true);
    }

    // go: internal/handlers/chat/iflow_handler_test.go::TestForwardIflowRequest_NonStream
    #[tokio::test]
    async fn iflow_nonstream_request_keeps_stream_disabled() {
        let (url, seen) = upstream(ok_completion).await;
        let response = IFlowExecutor.execute(request(&url, false)).await.expect("iFlow response");
        assert_eq!(response.status, 200);
        let seen = seen.lock();
        assert!(seen[0].1.get("stream").is_none());
        assert_eq!(header(&seen[0].0, "user-agent"), "iFlow-Cli");
    }

    // go: internal/handlers/chat/iflow_handler_test.go::TestForwardIflowRequest_UpstreamError
    #[tokio::test]
    async fn iflow_upstream_error_status_is_preserved() {
        let (url, _) = upstream(|| MockResp::json(401, "denied")).await;
        let response = IFlowExecutor.execute(request(&url, false)).await.expect("HTTP errors are responses");
        assert_eq!(response.status, 401);
    }

    // go: internal/handlers/chat/iflow_handler_test.go::TestForwardIflowRequest_ForceStreamOptions
    #[tokio::test]
    async fn iflow_stream_forces_include_usage_when_options_are_null() {
        let (url, seen) = upstream(iflow_stream).await;
        let mut req = request(&url, true);
        req.body["stream_options"] = Value::Null;
        let response = IFlowExecutor.execute(req).await.expect("iFlow response");
        assert_eq!(response.status, 200);
        if let ExecBody::Stream(mut stream) = response.body {
            while stream.next().await.is_some() {}
        }
        assert_eq!(seen.lock()[0].1["stream_options"]["include_usage"], true);
    }

    #[test]
    fn stream_requests_include_usage_options() {
        let mut body = serde_json::json!({"stream":false});
        let object = body.as_object_mut().unwrap();
        object.insert("stream".into(), Value::Bool(true));
        if !object.contains_key("stream_options") {
            object.insert("stream_options".into(), json!({"include_usage":true}));
        }
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
    }

    #[test]
    fn signs_iflow_identity_fields() {
        assert_eq!(
            sign("secret", "iFlow-Cli", "session-id", "123").unwrap(),
            "d6ba00c8fcc90271b5686d5cc477b123fcdbd72e1dc21e4b8c4e5e9fb99296bb"
        );
    }
}
