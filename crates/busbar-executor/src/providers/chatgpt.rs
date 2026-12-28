use async_trait::async_trait;
use busbar_core::{ClientFormat, Error, Result};
use serde_json::{Map, Value, json};

use crate::{ExecRequest, ExecResponse, Executor, executors::ResponsesExecutor};

const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
const OMIT_FIELDS: &[&str] = &[
    "background",
    "conversation",
    "max_output_tokens",
    "max_tokens",
    "max_completion_tokens",
    "max_tool_calls",
    "metadata",
    "moderation",
    "multi_agent",
    "prompt",
    "prompt_cache_retention",
    "safety_identifier",
    "temperature",
    "top_logprobs",
    "top_p",
    "truncation",
    "user",
    "previous_response_id",
];

pub struct ChatGptExecutor;

#[async_trait]
impl Executor for ChatGptExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        if !plan_scope_granted(&req.conn_data) {
            return Err(Error::Upstream {
                status: 403,
                body: "ChatGPT plan usage has not been authorized. Sign in again and allow plan usage.".into(),
            });
        }
        let mut body = if req.client_format == ClientFormat::Responses {
            req.body.clone()
        } else {
            crate::chat_request_to_responses(&req.body)
        };
        prepare_body(&mut body)?;
        req.body = body;
        req.stream = true;
        req.body["stream"] = json!(true);
        req.body["store"] = json!(false);
        req.upstream.format = busbar_providers::registry::ProviderFormat::OpenAiResponses;
        req.upstream.url = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
            .unwrap_or(&req.upstream.url)
            .to_owned();
        ResponsesExecutor.execute(req).await
    }
}

fn plan_scope_granted(data: &Map<String, Value>) -> bool {
    data.get("planScopeGranted")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            data.get("scopes")
                .and_then(Value::as_array)
                .is_some_and(|scopes| {
                    scopes
                        .iter()
                        .any(|scope| scope.as_str() == Some(PLAN_SCOPE))
                })
        })
}

fn prepare_body(body: &mut Value) -> Result<()> {
    let Some(object) = body.as_object_mut() else {
        return Err(Error::bad_request(
            "ChatGPT Responses request must be an object",
        ));
    };
    object.retain(|key, _| !key.starts_with('_') && !OMIT_FIELDS.contains(&key.as_str()));
    object.insert("store".into(), json!(false));
    object.insert("stream".into(), json!(true));

    let input = object.remove("input").unwrap_or_else(|| json!([]));
    let mut items = match input {
        Value::String(text) => vec![json!({"role":"user", "content":text})],
        Value::Array(items) => items,
        _ => Vec::new(),
    };
    for item in &mut items {
        if item.get("type").and_then(Value::as_str) == Some("additional_tools") {
            validate_tools(item.get("tools"), 0)?;
        }
        if item.get("role").and_then(Value::as_str) == Some("system") {
            item["role"] = json!("developer");
        }
    }
    if let Some(tools) = object.remove("tools") {
        validate_tools(Some(&tools), 0)?;
        let mut hosted = Vec::new();
        let mut client = Vec::new();
        if let Some(tools) = tools.as_array() {
            for tool in tools {
                match tool.get("type").and_then(Value::as_str) {
                    Some("function" | "custom") => client.push(tool.clone()),
                    _ => hosted.push(tool.clone()),
                }
            }
        }
        if !client.is_empty() {
            items.insert(
                0,
                json!({"type":"additional_tools", "role":"developer", "tools":client}),
            );
        }
        if !hosted.is_empty() {
            object.insert("tools".into(), Value::Array(hosted));
        }
    }
    object.insert("input".into(), Value::Array(items));
    Ok(())
}

fn validate_tools(tools: Option<&Value>, depth: usize) -> Result<()> {
    if depth > 5 {
        return Err(Error::bad_request("ChatGPT tools nested too deep"));
    }
    let Some(tools) = tools.and_then(Value::as_array) else {
        return Err(Error::bad_request("ChatGPT tools must be an array"));
    };
    for tool in tools {
        let Some(tool) = tool.as_object() else {
            return Err(Error::bad_request("ChatGPT tool entry is not an object"));
        };
        match tool.get("type").and_then(Value::as_str) {
            Some("namespace") => validate_tools(tool.get("tools"), depth + 1)?,
            Some("function" | "custom" | "web_search" | "web_search_preview") => {}
            Some(kind) => {
                return Err(Error::bad_request(format!(
                    "ChatGPT does not support tool type: {kind}"
                )));
            }
            None => return Err(Error::bad_request("ChatGPT tool type is required")),
        }
    }
    Ok(())
}
