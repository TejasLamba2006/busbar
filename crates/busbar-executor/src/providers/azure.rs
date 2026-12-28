use async_trait::async_trait;
use busbar_core::{Error, Result};
use serde_json::Value;
use url::Url;

use crate::{ExecRequest, ExecResponse, Executor, executors::OpenAiExecutor};

pub struct AzureExecutor;

#[async_trait]
impl Executor for AzureExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        let model = req
            .body
            .get("model")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or("gpt-4");
        let env_deployment = std::env::var("AZURE_DEPLOYMENT").ok();
        let provider_data = req.conn_data.get("providerSpecificData");
        let configured_deployment = req
            .conn_data
            .get("deployment")
            .or_else(|| provider_data.and_then(|data| data.get("deployment")))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty());
        let deployment =
            if req.conn_data.get("deploymentMode").and_then(Value::as_str) == Some("pool") {
                model
            } else {
                configured_deployment
                    .or_else(|| env_deployment.as_deref().filter(|value| !value.is_empty()))
                    .unwrap_or(model)
            };
        let endpoint = req
            .conn_data
            .get("azureEndpoint")
            .or_else(|| req.conn_data.get("baseUrl"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                std::env::var("AZURE_ENDPOINT")
                    .ok()
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty())
            })
            .unwrap_or_else(|| "https://api.openai.com".into());
        let deployment_segment = crate::model_path::model_url_segment(deployment).map_err(|error| Error::Upstream {
            status: 422,
            body: serde_json::json!({"error":{"message":error.to_string().trim_start_matches("bad request: "),"type":"invalid_request_error","code":422}}).to_string(),
        })?;
        let api_version = std::env::var("AZURE_API_VERSION")
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "2024-10-01-preview".into());
        let mut url = Url::parse(&endpoint)
            .map_err(|error| Error::bad_request(format!("invalid Azure endpoint: {error}")))?;
        url.set_path(&format!(
            "/openai/deployments/{deployment_segment}/chat/completions"
        ));
        url.query_pairs_mut()
            .append_pair("api-version", &api_version);
        req.upstream.url = url.into();
        req.upstream.auth_header = Some("api-key".into());
        req.upstream.auth_scheme = busbar_providers::registry::AuthScheme::Raw;
        req.upstream.format = busbar_providers::registry::ProviderFormat::OpenAi;
        OpenAiExecutor.execute(req).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use crate::{ExecRequest, Upstream};
    use busbar_providers::registry::AuthScheme;
    use std::time::Instant;

    // go: internal/proxy/model_path_test.go::TestModelURLSegment
    #[tokio::test]
    async fn azure_refuses_invalid_deployment_before_dialing() {
        for deployment in [".", ".."] {
            let mut request = ExecRequest {
                stream_recovery_enabled: false,
                stream_length_continuation_enabled: false,
                provider: "azure".into(),
                model: "gpt-4".into(),
                upstream: Upstream {
                    url: "http://127.0.0.1:1".into(),
                    format: busbar_providers::registry::ProviderFormat::OpenAi,
                    auth_header: None,
                    auth_scheme: AuthScheme::Raw,
                    headers: Vec::new(),
                },
                credential: "key".into(),
                body: json!({"model":"gpt-4"}),
                stream: false,
                client_format: busbar_core::ClientFormat::Chat,
                connection_id: String::new(),
                auth_type: String::new(),
                api_key_id: String::new(),
                session_id: String::new(),
                conn_data: serde_json::Map::from_iter([(
                    "deployment".into(),
                    Value::String(deployment.into()),
                )]),
                proxy_url: None,
                started: Instant::now(),
            };
            assert!(
                matches!(AzureExecutor.execute(request.clone()).await, Err(Error::Upstream { status: 422, body }) if body.contains("invalid_request_error"))
            );
            request
                .conn_data
                .insert("deploymentMode".into(), Value::String("pool".into()));
            request.body["model"] = Value::String(deployment.into());
            assert!(
                matches!(AzureExecutor.execute(request).await, Err(Error::Upstream { status: 422, body }) if body.contains("invalid_request_error"))
            );
        }
    }
}
