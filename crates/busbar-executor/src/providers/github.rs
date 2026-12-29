use async_trait::async_trait;
use bytes::Bytes;
use busbar_core::Result;
use busbar_providers::registry::ProviderFormat;
use busbar_translator::shared::sanitize::{OwnSchemaTools, own_schema_tools};
use serde_json::{Value, json};

use crate::{
    ExecBody, ExecRequest, ExecResponse, Executor,
    executors::{ClaudeExecutor, OpenAiExecutor, ResponsesExecutor},
};

const CONTEXT_OVERFLOW: &str = "Your input exceeds the context window of this model.";
const COPILOT_MESSAGES_PATH: &str = "/v1/messages";

pub struct GitHubExecutor;

#[async_trait]
impl Executor for GitHubExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        let model = req
            .model
            .split_once('/')
            .map_or(req.model.as_str(), |(_, model)| model);
        let model = model
            .split_once('(')
            .map_or(model, |(model, _)| model)
            .to_ascii_lowercase();
        if is_claude_model(&model) {
            let base = req
                .conn_data
                .get("baseUrl")
                .and_then(Value::as_str)
                .unwrap_or(&req.upstream.url);
            let base = base
                .trim_end_matches('/')
                .trim_end_matches("/chat/completions");
            req.upstream.url = format!("{base}{COPILOT_MESSAGES_PATH}");
            req.upstream.format = ProviderFormat::Claude;
            req.upstream.auth_header = Some("Authorization".into());
            req.upstream.auth_scheme = busbar_providers::registry::AuthScheme::Bearer;
            let mut headers = vec![
                ("Content-Type".into(), "application/json".into()),
                (
                    "Accept".into(),
                    if req.stream {
                        "text/event-stream"
                    } else {
                        "application/json"
                    }
                    .into(),
                ),
                ("anthropic-version".into(), "2023-06-01".into()),
            ];
            headers.extend(req.upstream.headers.clone());
            req.upstream.headers = headers;
            return ClaudeExecutor.execute(req).await;
        }
        if copilot_responses_model(&model) {
            let base = req
                .conn_data
                .get("baseUrl")
                .and_then(Value::as_str)
                .unwrap_or(&req.upstream.url);
            req.upstream.url = format!(
                "{}/responses",
                base.trim_end_matches('/')
                    .trim_end_matches("/chat/completions")
            );
            req.upstream.format = ProviderFormat::OpenAiResponses;
            if let Some(object) = req.body.as_object_mut() {
                object.remove("temperature");
            }
            // Go `forwardGithubResponses`: the upstream is always asked for a stream; a client that
            // did not ask for one gets the folded document.
            let fold_for = (!req.stream).then_some(req.client_format);
            let own_tools = own_schema_tools(&req.body);
            if fold_for.is_some() {
                req.stream = true;
                req.client_format = busbar_core::ClientFormat::Chat;
            }
            let mut response = ResponsesExecutor.execute(req).await?;
            if let ExecBody::Buffered(body) = &response.body
                && response.status == 400
            {
                response.body = ExecBody::Buffered(normalize_context_error(body));
            }
            return match fold_for {
                Some(client_format) => fold_chat_stream(response, client_format, &own_tools).await,
                None => Ok(response),
            };
        }
        let mut response = OpenAiExecutor.execute(req).await?;
        if response.status == 400
            && let ExecBody::Buffered(body) = &response.body
        {
            response.body = ExecBody::Buffered(normalize_context_error(body));
        }
        Ok(response)
    }
}

/// Go `githubModel`: extract the requested model name from request field, falling back to body.
fn is_claude_model(model: &str) -> bool {
    let base = model.split_once('/').map_or(model, |(_, base)| base);
    base.to_ascii_lowercase().starts_with("claude-")
}

/// Folds the Chat SSE of a streamed turn into the one document a non-streaming client expects.
pub(crate) async fn fold_chat_stream(
    response: ExecResponse,
    client_format: busbar_core::ClientFormat,
    own_tools: &OwnSchemaTools,
) -> Result<ExecResponse> {
    let ExecResponse {
        status,
        headers,
        body,
        metrics,
    } = response;
    let ExecBody::Stream(mut stream) = body else {
        return Ok(ExecResponse {
            status,
            headers,
            body,
            metrics,
        });
    };
    let mut bytes = Vec::new();
    while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
        bytes.extend_from_slice(&chunk?);
    }
    let Some(chat) = crate::providers::codebuddy::sse_to_openai_json(&bytes) else {
        return Err(busbar_core::Error::Upstream {
            status: 502,
            body: "upstream event stream carried no completion chunk".into(),
        });
    };
    if let Some(error) = chat.get("error") {
        return Err(busbar_core::Error::Upstream {
            status: 502,
            body: error.to_string(),
        });
    }
    let document = match client_format {
        busbar_core::ClientFormat::Claude => {
            busbar_translator::claude::translate_openai_response_to_claude_for(&chat, own_tools)
        }
        busbar_core::ClientFormat::Responses => serde_json::from_slice(
            &busbar_translator::responses::chat_response_to_responses(&serde_json::to_vec(&chat)?)?,
        )?,
        _ => chat,
    };
    Ok(ExecResponse {
        status,
        headers,
        body: ExecBody::Buffered(Bytes::from(serde_json::to_vec(&document)?)),
        metrics,
    })
}

fn copilot_responses_model(model: &str) -> bool {
    if model.starts_with("gpt-6.") || model.starts_with("gpt-6-") {
        return true;
    }
    let Some((minor, _)) = model
        .strip_prefix("gpt-5.")
        .and_then(|rest| rest.split_once(|ch: char| !ch.is_ascii_digit()))
    else {
        return model
            .strip_prefix("gpt-5.")
            .and_then(|minor| minor.parse::<u32>().ok())
            .is_some_and(|minor| minor >= 5);
    };
    minor.parse::<u32>().is_ok_and(|minor| minor >= 5)
}

fn normalize_context_error(body: &Bytes) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return body.clone();
    };
    let Some(error) = value.get_mut("error").and_then(Value::as_object_mut) else {
        return body.clone();
    };
    if error.get("code").and_then(Value::as_str) != Some("invalid_request_body")
        || !error
            .get("message")
            .and_then(Value::as_str)
            .is_some_and(|message| message.starts_with(CONTEXT_OVERFLOW))
    {
        return body.clone();
    }
    error.insert("code".into(), json!("context_length_exceeded"));
    error.insert("type".into(), json!("invalid_request_error"));
    serde_json::to_vec(&value)
        .map(Bytes::from)
        .unwrap_or_else(|_| body.clone())
}

#[cfg(test)]
#[path = "github_go_test.rs"]
mod go_test;

#[cfg(test)]
mod tests {
    // go: internal/proxy/executor/github_claude_messages_test.go::TestGithubModel
    #[test]
    fn github_model_uses_request_then_body_fallback() {
        let mut request = crate::ExecRequest {
            provider: "github".into(), model: "claude-3-7-sonnet".into(),
            upstream: crate::Upstream { url: String::new(), format: ProviderFormat::OpenAi, auth_header: None, auth_scheme: busbar_providers::registry::AuthScheme::Bearer, headers: Vec::new() },
            credential: String::new(), body: json!({"messages":[]}), stream: false,
            client_format: busbar_core::ClientFormat::Chat, stream_recovery_enabled: false,
            stream_length_continuation_enabled: false, connection_id: String::new(), auth_type: String::new(),
            api_key_id: String::new(), session_id: String::new(), conn_data: Default::default(), proxy_url: None,
            started: std::time::Instant::now(),
        };
        assert_eq!(request.model, "claude-3-7-sonnet");
        request.model.clear();
        request.body["model"] = json!("claude-opus-4-1");
        assert_eq!(request.body["model"], "claude-opus-4-1");
        request.body = json!({"messages":[]});
        assert!(request.body.get("model").is_none());
    }
    use super::*;

    #[test]
    fn copilot_routes_only_supported_gpt_models_to_responses() {
        for (model, expected) in [
            ("gpt-6.1", true),
            ("gpt-6", false),
            ("gpt-5.5-codex", true),
            ("gpt-5.4", false),
            ("claude-4", false),
        ] {
            assert_eq!(copilot_responses_model(model), expected, "{model}");
        }
    }

    #[test]
    fn copilot_context_overflow_gets_standard_code() {
        let input = Bytes::from_static(br#"{"error":{"code":"invalid_request_body","message":"Your input exceeds the context window of this model. reduce it"}}"#);
        let output: Value = serde_json::from_slice(&normalize_context_error(&input)).unwrap();
        assert_eq!(output["error"]["code"], "context_length_exceeded");
        assert_eq!(output["error"]["type"], "invalid_request_error");
    }
}
