use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use busbar_core::{ClientFormat, Error, Result};
use busbar_providers::{
    models::{WireFormat, get_model_formats},
    registry::ProviderFormat,
};
use serde_json::Value;

use crate::{ExecBody, ExecRequest, ExecResponse, Executor, OpenAiExecutor};

pub struct KimiExecutor;

const PLATFORM_BASE_URL: &str = "https://api.moonshot.ai";

/// The lane a request travels on: a client that already speaks a lane the model serves is
/// forwarded as-is; otherwise the model's target lane. An id the registry does not publish
/// takes the Responses lane, which every Kimi Code model serves natively.
fn target_format(client: ClientFormat, model: &str) -> WireFormat {
    let Some(formats) = get_model_formats("kimi", model) else {
        return WireFormat::OpenAiResponses;
    };
    let client_wire = match client {
        ClientFormat::Responses => WireFormat::OpenAiResponses,
        _ => WireFormat::OpenAi,
    };
    if formats.supports_format(client_wire) {
        client_wire
    } else {
        formats.target_format
    }
}

#[async_trait]
impl Executor for KimiExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        let model = req
            .body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(&req.model);
        let clean_model = strip_model_prefix(model);
        normalize_reasoning_effort(&mut req.body);
        let platform_key = req.auth_type == "apikey"
            && !req.credential.is_empty()
            && !req.credential.starts_with("sk-kimi-");
        let response_lane =
            target_format(req.client_format, &clean_model) == WireFormat::OpenAiResponses;
        let base = if platform_key {
            req.conn_data
                .get("baseUrl")
                .and_then(Value::as_str)
                .unwrap_or(PLATFORM_BASE_URL)
        } else {
            req.conn_data
                .get("baseUrl")
                .and_then(Value::as_str)
                .unwrap_or(&req.upstream.url)
        };
        let base = base.trim_end_matches('/');
        let base = base
            .strip_suffix("/chat/completions")
            .or_else(|| base.strip_suffix("/responses"))
            .unwrap_or(base);
        let client_stream = req.stream;
        let client_format = req.client_format;
        let lane = if response_lane {
            "responses"
        } else {
            "chat/completions"
        };
        req.upstream.url = if platform_key {
            format!(
                "{}/v1/{lane}",
                base.trim_end_matches("/coding/v1")
                    .trim_end_matches("/v1")
                    .trim_end_matches('/'),
            )
        } else {
            format!("{base}/{lane}")
        };
        req.body["model"] = Value::String(clean_model);
        if response_lane {
            req.upstream.format = ProviderFormat::OpenAiResponses;
            if client_format != ClientFormat::Responses {
                req.body = crate::chat_request_to_responses(&req.body);
            }
            // The Responses lane is consumed frame by frame: a non-streaming caller asks for
            // the event stream and gets it re-aggregated on the way out.
            req.stream = true;
        } else {
            req.upstream.format = ProviderFormat::OpenAi;
        }
        let response = OpenAiExecutor.execute(req).await?;
        if response_lane && !client_stream && (200..300).contains(&response.status) {
            return fold_stream(response, client_format).await;
        }
        Ok(response)
    }
}

/// Re-aggregates a Responses-lane event stream into the one document a non-streaming caller
/// expects: the `response.completed` object for a Responses client, a chat completion otherwise.
async fn fold_stream(response: ExecResponse, client_format: ClientFormat) -> Result<ExecResponse> {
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
    let mut raw = Vec::new();
    while let Some(chunk) = stream.next().await {
        raw.extend_from_slice(&chunk?);
    }
    let folded = if client_format == ClientFormat::Responses {
        responses_completed(&raw)
    } else {
        super::codebuddy::sse_to_openai_json(&raw)
    };
    let folded = folded.ok_or_else(|| Error::Upstream {
        status: 502,
        body: "upstream event stream carried no completion".into(),
    })?;
    Ok(ExecResponse {
        status,
        headers,
        body: ExecBody::Buffered(Bytes::from(serde_json::to_vec(&folded)?)),
        metrics,
    })
}

/// The `response` object of the last terminal Responses event.
fn responses_completed(raw: &[u8]) -> Option<Value> {
    String::from_utf8_lossy(raw)
        .lines()
        .filter_map(|line| line.trim().strip_prefix("data:"))
        .filter_map(|payload| serde_json::from_str::<Value>(payload.trim()).ok())
        .rfind(|event| {
            matches!(
                event.get("type").and_then(Value::as_str),
                Some("response.completed" | "response.incomplete" | "response.done")
            )
        })
        .and_then(|event| event.get("response").cloned())
}

fn normalize_reasoning_effort(body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let Some(effort) = object
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .map(|effort| effort.trim().to_ascii_lowercase())
    else {
        return;
    };
    match effort.as_str() {
        "none" | "off" => {
            object.remove("reasoning_effort");
        }
        "auto" => {
            object.insert("reasoning_effort".into(), Value::String("high".into()));
        }
        "minimal" => {
            object.insert("reasoning_effort".into(), Value::String("low".into()));
        }
        "xhigh" | "max" => {
            object.insert("reasoning_effort".into(), Value::String("max".into()));
        }
        _ => {}
    };
}

fn strip_model_prefix(model: &str) -> String {
    let model = model.split_once('/').map_or(model, |(_, model)| model);
    model
        .split_once(':')
        .map_or(model, |(model, _)| model)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_provider_prefix_and_thinking_suffix() {
        assert_eq!(strip_model_prefix("kimi/kimi-k2:thinking"), "kimi-k2");
    }

    #[test]
    fn normalizes_supported_kimi_effort_values() {
        let mut body = serde_json::json!({"reasoning_effort":"xhigh"});
        normalize_reasoning_effort(&mut body);
        assert_eq!(body["reasoning_effort"], "max");
        body["reasoning_effort"] = serde_json::json!("off");
        normalize_reasoning_effort(&mut body);
        assert!(body.get("reasoning_effort").is_none());
    }
}

#[cfg(test)]
#[path = "kimi_go_test.rs"]
mod go_tests_kimi;
