use async_trait::async_trait;
use busbar_core::{ClientFormat, Error, Result};
use busbar_providers::{
    models::{WireFormat, get_model_formats},
    registry::{self, AuthScheme, ProviderFormat},
};

use crate::{ClaudeExecutor, ExecRequest, ExecResponse, Executor, OpenAiExecutor};

/// AgentRouter serves GPT models on `/responses` only and Claude models on `/messages` only
/// (Busbar `agentrouter.js`: per-model `supportedFormats`); every other id follows the client's wire.
pub struct AgentRouterExecutor;

fn lane(client: ClientFormat, model: &str) -> WireFormat {
    let wanted = match client {
        ClientFormat::Claude => WireFormat::Claude,
        ClientFormat::Responses => WireFormat::OpenAiResponses,
        _ => WireFormat::OpenAi,
    };
    match get_model_formats("agentrouter", model) {
        Some(formats) if !formats.supports_format(wanted) => formats.target_format,
        _ => wanted,
    }
}

#[async_trait]
impl Executor for AgentRouterExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        let config = registry::get("agentrouter").ok_or_else(|| Error::Upstream {
            status: 501,
            body: "agentrouter is not registered".into(),
        })?;
        let wire = lane(req.client_format, &req.model);
        // The chat layer resolved the host (the registry's or the connection's own); the model picks the path.
        let url = req.upstream.url.trim_end_matches('/');
        let base = ["/chat/completions", "/responses", "/messages"]
            .iter()
            .find_map(|suffix| url.strip_suffix(suffix))
            .unwrap_or(url);
        let (path, format) = match wire {
            WireFormat::Claude => ("/messages", ProviderFormat::Claude),
            WireFormat::OpenAiResponses => ("/responses", ProviderFormat::OpenAiResponses),
            _ => ("/chat/completions", ProviderFormat::OpenAi),
        };
        req.upstream.url = format!("{base}{path}");
        req.upstream.format = format;
        if wire == WireFormat::Claude {
            req.upstream.auth_header = config.claude_auth_header.map(str::to_owned);
            req.upstream.auth_scheme = config.claude_auth_scheme.unwrap_or(AuthScheme::Raw);
            if !req
                .upstream
                .headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("anthropic-version"))
            {
                req.upstream
                    .headers
                    .push(("anthropic-version".into(), "2023-06-01".into()));
            }
            ClaudeExecutor.execute(req).await
        } else {
            req.upstream.auth_header = config.auth_header.map(str::to_owned);
            req.upstream.auth_scheme = config.auth_scheme.unwrap_or(AuthScheme::Bearer);
            OpenAiExecutor.execute(req).await
        }
    }
}
