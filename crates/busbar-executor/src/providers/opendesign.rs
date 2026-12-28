use async_trait::async_trait;
use bytes::Bytes;
use busbar_core::{ClientFormat, Result};
use busbar_providers::registry::{AuthScheme, ProviderFormat};
use serde_json::Value;

use super::opencode_forward::lift_aligned;
use crate::{ExecBody, ExecRequest, ExecResponse, Executor, OpenAiExecutor};

pub struct OpenDesignExecutor;

#[async_trait]
impl Executor for OpenDesignExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        if req.credential.is_empty() || req.credential.starts_with("vela_ctrl_") {
            return Err(busbar_core::Error::Unauthorized(
                "opendesign: no runtime key (sk-amr-…) configured for this connection; the Design Plan key cannot serve model requests".into(),
            ));
        }
        let model = req
            .body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(&req.model);
        let model = model
            .split_once('/')
            .map_or(model, |(_, model)| model)
            .split_once(':')
            .map_or(model, |(model, _)| model)
            .to_owned();
        let base = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or(&req.upstream.url)
            .trim_end_matches('/');
        let base = ["/chat/completions", "/responses", "/messages"]
            .iter()
            .find_map(|suffix| base.strip_suffix(suffix))
            .unwrap_or(base);
        let lane = if model.contains("glm-5.3-flash") {
            ProviderFormat::Claude
        } else if model.contains("claude-haiku-5.5") || model.contains("deepseek-v4-pro") {
            ProviderFormat::OpenAiResponses
        } else {
            ProviderFormat::OpenAi
        };
        let path = match lane {
            ProviderFormat::Claude => "/messages",
            ProviderFormat::OpenAiResponses => "/responses",
            _ => "/chat/completions",
        };
        req.upstream.url = format!("{base}{path}");
        req.upstream.format = lane;
        req.upstream.auth_header = Some(
            if lane == ProviderFormat::Claude {
                "x-api-key"
            } else {
                "Authorization"
            }
            .into(),
        );
        req.upstream.auth_scheme = if lane == ProviderFormat::Claude {
            AuthScheme::Raw
        } else {
            AuthScheme::Bearer
        };
        req.upstream.headers.extend(
            req.conn_data
                .get("headers")
                .and_then(Value::as_object)
                .into_iter()
                .flat_map(|headers| {
                    headers.iter().filter_map(|(key, value)| {
                        value.as_str().map(|value| (key.clone(), value.to_owned()))
                    })
                }),
        );
        if lane == ProviderFormat::Claude {
            req.upstream
                .headers
                .push(("anthropic-version".into(), "2023-06-01".into()));
        }
        req.body["model"] = Value::String(model);
        if lane == ProviderFormat::OpenAiResponses && req.client_format != ClientFormat::Responses {
            req.body = crate::chat_request_to_responses(&req.body);
        }
        let mut response = OpenAiExecutor.execute(req).await?;
        // The chat lane streams thinking under the vendor aliases (reasoning + reasoning_details[]);
        // lift them into reasoning_content so OpenAI-shaped clients see it. The other lanes keep
        // their own wire shape (Go `forwardOpenDesignLane`).
        if lane == ProviderFormat::OpenAi && response.status == 200 {
            response.body = match std::mem::replace(&mut response.body, ExecBody::Buffered(Bytes::new())) {
                ExecBody::Stream(stream) => ExecBody::Stream(lift_aligned(stream)),
                other => other,
            };
        }
        Ok(response)
    }
}
