use async_trait::async_trait;
use busbar_core::{Error, Result};
use busbar_providers::registry::ProviderFormat;
use serde_json::Value;

use crate::{ExecRequest, ExecResponse, Executor, ResponsesExecutor};

pub struct PerplexityAgentExecutor;

#[async_trait]
impl Executor for PerplexityAgentExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        if req.credential.is_empty() {
            return Err(Error::Unauthorized(
                "perplexity-agent requires an API key".into(),
            ));
        }
        let base = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or(&req.upstream.url);
        req.upstream.url = base.to_owned();
        req.upstream.format = ProviderFormat::OpenAiResponses;
        req.upstream.auth_header = Some("Authorization".into());
        ResponsesExecutor.execute(req).await
    }
}
