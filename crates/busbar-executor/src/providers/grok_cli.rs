use async_trait::async_trait;
use busbar_core::{Error, Result};
use busbar_providers::registry::ProviderFormat;
use serde_json::Value;

use crate::{ExecRequest, ExecResponse, Executor, ResponsesExecutor};

pub struct GrokCliExecutor;

#[async_trait]
impl Executor for GrokCliExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        let base = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or(&req.upstream.url);
        let base = base.trim_end_matches('/');
        let root = base.strip_suffix("/v1/responses").unwrap_or(base);
        req.upstream.url = format!("{root}/v1/responses");
        req.upstream.format = ProviderFormat::OpenAiResponses;
        req.upstream.auth_header = Some("Authorization".into());
        req.upstream.headers.extend([
            (
                "User-Agent".into(),
                "grok-shell/1.0.44 (linux; x86_64)".into(),
            ),
            ("x-grok-client-identifier".into(), "grok-shell".into()),
            ("x-grok-client-version".into(), "1.0.44".into()),
        ]);
        if req.credential.is_empty() {
            return Err(Error::Unauthorized(
                "grok-cli requires an OAuth token".into(),
            ));
        }
        if req.client_format != busbar_core::ClientFormat::Responses {
            req.body = crate::client_wire::responses_body(&req)?;
        }
        // `grok-4.5-high` is Busbar's name for grok-4.5 at that effort.
        let model = req.body.get("model").and_then(Value::as_str).unwrap_or_default();
        if let Some((base, effort @ ("high" | "medium" | "low"))) = model.rsplit_once('-') {
            let (base, effort) = (base.to_owned(), effort.to_owned());
            req.body["model"] = Value::String(base);
            if req.body.pointer("/reasoning/effort").is_none() {
                req.body["reasoning"]["effort"] = Value::String(effort);
            }
        }
        ResponsesExecutor.execute(req).await
    }
}


#[cfg(test)]
mod tests {
    use std::time::Instant;

    use busbar_core::ClientFormat;
    use busbar_providers::registry::{AuthScheme, ProviderFormat};
    use serde_json::{Map, json};

    use crate::go_tests::{exec::drain, support::{Reply, mock}};
    use crate::{ExecRequest, Executor, Upstream};
    use super::GrokCliExecutor;

    fn request(base: &str) -> ExecRequest {
        let mut conn_data = Map::new();
        conn_data.insert("allowPrivateNetworking".into(), json!(true));
        ExecRequest {
            provider: "grok-cli".into(),
            model: "grok-4.6".into(),
            upstream: Upstream {
                url: base.into(),
                format: ProviderFormat::OpenAiResponses,
                auth_header: None,
                auth_scheme: AuthScheme::Bearer,
                headers: vec![],
            },
            credential: "test-key".into(),
            body: json!({"model":"grok-4.6","messages":[{"role":"user","content":"hi"}]}),
            stream: true,
            client_format: ClientFormat::Chat,
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            connection_id: "c04-grok-cli".into(),
            auth_type: "oauth".into(),
            api_key_id: String::new(),
            session_id: String::new(),
            conn_data,
            proxy_url: None,
            started: Instant::now(),
        }
    }

    // go: internal/handlers/chat/grokcli_handler_test.go::TestForwardGrokCLIRequest_Success
    // go: internal/handlers/chat/grokcli_handler_test.go::TestForwardGrokCLIRequest_EndpointPath
    #[tokio::test]
    async fn grok_cli_posts_streaming_responses_with_oauth_identity() {
        let probe = mock(|_, request| {
            assert_eq!(request.path, "/v1/responses");
            assert_eq!(request.header("authorization"), "Bearer test-key");
            assert_eq!(request.header("accept"), "text/event-stream");
            assert_eq!(request.header("user-agent"), "grok-shell/1.0.44 (linux; x86_64)");
            assert_eq!(request.header("x-grok-client-identifier"), "grok-shell");
            assert_eq!(request.header("x-grok-client-version"), "1.0.44");
            let body = request.json();
            assert_eq!(body["stream"], true);
            assert_eq!(body["store"], false);
            Reply::new(200, "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"grok response\"}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\"}\n\ndata: [DONE]\n\n")
                .header("content-type", "text/event-stream")
        }).await;
        let executor = GrokCliExecutor;
        let response = executor.execute(request(&probe.url)).await.expect("Grok CLI request");
        let (body, failed) = drain(response).await;
        assert!(!failed);
        assert!(body.contains("grok response"), "{body}");
    }

    // go: internal/handlers/chat/grokcli_handler_test.go::TestGrokCLI_BaseURL_ResponsesEndpoint
    #[test]
    fn grok_cli_registry_uses_responses_endpoint() {
        let config = busbar_providers::registry::get("grok-cli").expect("Grok CLI config");
        assert_eq!(config.base_url, Some("https://cli-chat-proxy.grok.com/v1/responses"));
    }

    // go: internal/handlers/chat/grokcli_handler_test.go::TestForwardGrokCLIRequest_UpstreamError
    #[tokio::test]
    async fn grok_cli_preserves_unauthorized_upstream_status() {
        let probe = mock(|_, _| Reply::new(401, r#"{"error":"unauthorized"}"#).header("content-type", "application/json")).await;
        let executor = GrokCliExecutor;
        let response = executor.execute(request(&probe.url)).await.expect("HTTP 401 remains a response");
        assert_eq!(response.status, 401);
        let (body, failed) = drain(response).await;
        assert!(!failed);
        assert!(body.contains("unauthorized"), "{body}");
    }
}
