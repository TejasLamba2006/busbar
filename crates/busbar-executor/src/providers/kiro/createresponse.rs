use std::sync::Arc;

use http::{HeaderMap, HeaderValue, header};
use busbar_core::{Error, Result};
use serde_json::{Value, json};

use super::{RUNTIME_REGIONS, live};
use crate::{ExecBody, ExecMetrics, ExecRequest, ExecResponse};

pub(super) fn create_response_mode() -> &'static str {
    let value = std::env::var("NINEROUTER_KIRO_CREATE_RESPONSE")
        .or_else(|_| std::env::var("KIRO_CREATE_RESPONSE"))
        .unwrap_or_default();
    match value.trim().to_ascii_lowercase().as_str() {
        "always" => "always",
        "off" => "off",
        _ => "auto",
    }
}

/// Backoff before the single 429 retry (Go `kiroCreateResponseRetryDelay`).
pub(super) const RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(1500);

/// One CreateResponse call; a 429 is retried once after `delay`. Any HTTP answer is returned,
/// ok or not; only a network failure is an error (Go `executeKiroCreateResponse`).
pub(super) async fn send_with_retry(
    client: &impl crate::relay::Dial,
    target: &str,
    headers: &HeaderMap,
    body: &Value,
    delay: std::time::Duration,
) -> reqwest::Result<reqwest::Response> {
    let send = || client.post(target).headers(headers.clone()).json(body).send();
    let response = send().await?;
    if response.status().as_u16() != 429 {
        return Ok(response);
    }
    drop(response);
    tokio::time::sleep(delay).await;
    send().await
}

pub(super) async fn try_create_response(
    req: &ExecRequest,
    body: &Value,
    client: &crate::relay::EgressClient,
    delay: std::time::Duration,
) -> Result<Option<ExecResponse>> {
    let region = req
        .conn_data
        .get("region")
        .and_then(Value::as_str)
        .unwrap_or("us-east-1");
    let target = req
        .conn_data
        .get("createResponseUrl")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| create_response_endpoint(region));
    let response_body = create_response_body(body, &req.model, conn_profile_arn(req));
    let headers = create_response_headers(req, body)?;
    let Ok(response) = send_with_retry(client, &target, &headers, &response_body, delay).await
    else {
        return Ok(None);
    };
    Ok(Some(finish_create_response(response, req).await?))
}

pub(super) async fn execute_create_response(
    req: ExecRequest,
    body: Value,
    client: crate::relay::EgressClient,
    delay: std::time::Duration,
) -> Result<ExecResponse> {
    let region = req
        .conn_data
        .get("region")
        .and_then(Value::as_str)
        .filter(|region| RUNTIME_REGIONS.contains(region))
        .unwrap_or("us-east-1");
    let default_target = create_response_endpoint(region);
    let target = req
        .conn_data
        .get("createResponseUrl")
        .and_then(Value::as_str)
        .unwrap_or(&default_target);
    let response_body = create_response_body(&body, &req.model, conn_profile_arn(&req));
    let headers = create_response_headers(&req, &body)?;
    let response = send_with_retry(&client, target, &headers, &response_body, delay)
        .await
        .map_err(|error| Error::Transport(error.to_string()))?;
    finish_create_response(response, &req).await
}

/// The connection's own profile ARN (Go `psd["profileArn"]`), empty when absent.
fn conn_profile_arn(req: &ExecRequest) -> &str {
    req.conn_data.get("profileArn").and_then(Value::as_str).unwrap_or("")
}

pub(super) async fn finish_create_response(
    response: reqwest::Response,
    req: &ExecRequest,
) -> Result<ExecResponse> {
    let status = response.status().as_u16();
    let metrics = Arc::new(ExecMetrics::default());
    if !(200..300).contains(&status) {
        let headers = response.headers().clone();
        let raw = response
            .bytes()
            .await
            .map_err(|error| Error::Transport(error.to_string()))?;
        return Ok(ExecResponse {
            status,
            headers,
            body: ExecBody::Buffered(raw),
            metrics,
        });
    }
    // The CreateResponse reply is SSE, never EventStream: its Responses events become chat chunks
    // as they arrive.
    let model = if req.model.is_empty() { "kiro" } else { &req.model };
    live::deliver(response, req, Box::new(live::CreateSource::new(model)), metrics).await
}

pub(super) fn create_response_endpoint(region: &str) -> String {
    let region = if RUNTIME_REGIONS.contains(&region.trim()) {
        region.trim()
    } else {
        "us-east-1"
    };
    format!("https://runtime.{region}.kiro.dev/v1/responses")
}

fn create_response_headers(req: &ExecRequest, body: &Value) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        header_value(&format!("Bearer {}", req.credential))?,
    );
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    headers.insert("x-amz-sso-bearer", header_value(&req.credential)?);
    headers.insert("x-amzn-kiro-origin", HeaderValue::from_static("AI_EDITOR"));
    headers.insert(
        "x-amzn-codewhisperer-optout",
        HeaderValue::from_static("true"),
    );
    headers.insert("x-amzn-kiro-attempt", HeaderValue::from_static("1;max=3"));
    headers.insert(
        header::USER_AGENT,
        HeaderValue::from_static("KiroIDE-1.4.154-KiroIDE/acp-client"),
    );
    // The connection's ARN wins over the translated body's (Go `buildKiroCreateResponseHeaders`).
    let arn = Some(conn_profile_arn(req))
        .filter(|arn| !arn.is_empty())
        .or_else(|| body.get("profileArn").and_then(Value::as_str).filter(|arn| !arn.is_empty()))
        .map(str::to_owned)
        .unwrap_or_else(|| super::normalize::profile_arn(req));
    let auth_method = req
        .conn_data
        .get("authMethod")
        .and_then(Value::as_str)
        .unwrap_or("");
    let account_bound = matches!(auth_method, "api_key" | "idc" | "external_idp");
    let explicit_arn = Some(conn_profile_arn(req))
        .filter(|arn| !arn.is_empty())
        .or_else(|| body.get("profileArn").and_then(Value::as_str).filter(|arn| !arn.is_empty()));
    if let Some(arn) = explicit_arn.or_else(|| (!account_bound).then_some(arn.as_str())) {
        headers.insert("x-amzn-kiro-profile", header_value(arn)?);
    }
    let token_type = match req
        .conn_data
        .get("authMethod")
        .and_then(Value::as_str)
        .unwrap_or("")
    {
        "api_key" if !req.credential.is_empty() || req.conn_data.get("apiKey").and_then(Value::as_str).is_some_and(|key| !key.is_empty()) => Some("API_KEY"),
        "external_idp" => Some("EXTERNAL_IDP"),
        _ => None,
    };
    if let Some(token_type) = token_type {
        headers.insert("TokenType", HeaderValue::from_static(token_type));
    }
    for (name, value) in &req.upstream.headers {
        headers.insert(
            http::header::HeaderName::from_bytes(name.as_bytes())
                .map_err(|error| Error::bad_request(error.to_string()))?,
            header_value(value)?,
        );
    }
    Ok(headers)
}

/// Go `buildKiroCreateResponseBody`; `psd_profile_arn` is the connection's ARN, used when the
/// translated body carries none.
fn create_response_body(body: &Value, fallback_model: &str, psd_profile_arn: &str) -> Value {
    let state = &body["conversationState"];
    let mut input = Vec::new();
    if let Some(history) = state["history"].as_array() {
        for turn in history {
            append_turn(&mut input, turn);
        }
    }
    append_turn(&mut input, &state["currentMessage"]);
    let current = &state["currentMessage"];
    let user = &current["userInputMessage"];
    let model = user
        .get("modelId")
        .and_then(Value::as_str)
        .or_else(|| body.get("_kiroUpstreamModel").and_then(Value::as_str))
        .unwrap_or(fallback_model);
    let tools = user.pointer("/userInputMessageContext/tools").and_then(Value::as_array).into_iter().flatten().filter_map(|tool| {
        let spec = tool.get("toolSpecification")?;
        let name = spec.get("name")?.as_str().filter(|name| !name.is_empty())?;
        let parameters = spec.pointer("/inputSchema/json").filter(|schema| schema.is_object()).cloned().unwrap_or_else(|| json!({}));
        Some(json!({"type":"function","name":name,"description":spec.get("description").and_then(Value::as_str).unwrap_or(""),"parameters":parameters}))
    }).collect::<Vec<_>>();
    let mut metadata = json!({"kiro:agent_mode":"vibe"});
    if let Some(id) = state.get("conversationId").and_then(Value::as_str) {
        metadata["kiro:conversation_id"] = Value::String(id.into());
    }
    let mut out = json!({"model":model,"input":input,"stream":true,"origin":user.get("origin").and_then(Value::as_str).unwrap_or("AI_EDITOR"),"metadata":metadata});
    if !tools.is_empty() {
        out["tools"] = Value::Array(tools);
    }
    let arn = body.get("profileArn").and_then(Value::as_str).filter(|arn| !arn.is_empty()).unwrap_or(psd_profile_arn);
    if !arn.is_empty() {
        out["profileArn"] = Value::String(arn.into());
    }
    if let Some(fields) = body.get("additionalModelRequestFields") {
        let mut reasoning = serde_json::Map::new();
        for (from, to) in [
            ("/thinking/type", "type"),
            ("/thinking/display", "summary"),
            ("/output_config/effort", "effort"),
        ] {
            if let Some(value) = fields.pointer(from).and_then(Value::as_str) {
                reasoning.insert(to.into(), Value::String(value.into()));
            }
        }
        if reasoning.get("effort").is_none()
            && let Some(value) = fields.pointer("/reasoning/effort").and_then(Value::as_str)
        {
            reasoning.insert("effort".into(), Value::String(value.into()));
        }
        if !reasoning.is_empty() {
            out["reasoning"] = Value::Object(reasoning);
        }
    }
    out
}

fn append_turn(input: &mut Vec<Value>, turn: &Value) {
    let user = &turn["userInputMessage"];
    if let Some(results) = user
        .pointer("/userInputMessageContext/toolResults")
        .and_then(Value::as_array)
    {
        for result in results {
            let text = result
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|part| {
                    part.get("text")
                        .and_then(Value::as_str)
                        .or_else(|| part.get("content").and_then(Value::as_str))
                })
                .collect::<Vec<_>>()
                .join("\n");
            input.push(json!({"type":"function_call_output","call_id":result.get("toolUseId"),"output":text}));
        }
    }
    let text = user.get("content").and_then(Value::as_str).unwrap_or("");
    let images = user
        .get("images")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|image| {
            let bytes = image.pointer("/source/bytes").and_then(Value::as_str).filter(|bytes| !bytes.is_empty())?;
            let format = image.get("format").and_then(Value::as_str).filter(|format| !format.is_empty()).unwrap_or("png").to_ascii_lowercase();
            Some(json!({"type":"input_image","image_url":format!("data:image/{format};base64,{bytes}")}))
        })
        .collect::<Vec<_>>();
    // Images ride in the same user message as the text.
    if !images.is_empty() {
        let mut parts = Vec::new();
        if !text.is_empty() {
            parts.push(json!({"type":"input_text","text":text}));
        }
        parts.extend(images);
        input.push(json!({"role":"user","content":parts}));
    } else if !text.is_empty() {
        input.push(json!({"role":"user","content":text}));
    }
    let assistant = &turn["assistantResponseMessage"];
    if let Some(text) = assistant
        .get("content")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    {
        input.push(json!({"role":"assistant","content":text}));
    }
    if let Some(uses) = assistant.get("toolUses").and_then(Value::as_array) {
        for call in uses {
            let args = match call.get("input") {
                Some(Value::String(text)) => text.clone(),
                Some(value) => value.to_string(),
                None => "null".into(),
            };
            input.push(json!({"type":"function_call","call_id":call.get("toolUseId"),"name":call.get("name"),"arguments":args}));
        }
    }
}

fn header_value(value: &str) -> Result<HeaderValue> {
    HeaderValue::from_str(value).map_err(|error| Error::bad_request(error.to_string()))
}

#[cfg(test)]
mod go_tests {
    use super::*;

    fn request(conn_data: serde_json::Map<String, Value>) -> ExecRequest {
        ExecRequest {
            provider: "kiro".into(), model: "claude-sonnet-4.5".into(),
            upstream: crate::Upstream { url: String::new(), format: busbar_providers::registry::ProviderFormat::OpenAi, auth_header: None, auth_scheme: busbar_providers::registry::AuthScheme::Bearer, headers: Vec::new() },
            credential: "access-token".into(), body: Value::Null, stream: false, client_format: busbar_core::ClientFormat::Chat,
            stream_recovery_enabled: false, stream_length_continuation_enabled: false,
            connection_id: String::new(), auth_type: String::new(), api_key_id: String::new(), session_id: String::new(),
            conn_data, proxy_url: None, started: std::time::Instant::now(),
        }
    }

    // go: internal/proxy/executor/kiro_createresponse_test.go::TestKiroCreateResponseEndpointValidation
    #[test]
    fn create_response_endpoint_accepts_only_runtime_regions() {
        assert_eq!(create_response_endpoint("us-east-1"), "https://runtime.us-east-1.kiro.dev/v1/responses");
        assert_eq!(create_response_endpoint("eu-central-1"), "https://runtime.eu-central-1.kiro.dev/v1/responses");
        for invalid in ["evil.host", "", "us-west-2"] {
            assert_eq!(create_response_endpoint(invalid), "https://runtime.us-east-1.kiro.dev/v1/responses");
        }
    }

    // go: internal/proxy/executor/kiro_createresponse_test.go::TestBuildKiroCreateResponseHeaders
    #[test]
    fn create_response_headers_carry_expected_identity() {
        let mut data = serde_json::Map::new();
        data.insert("authMethod".into(), json!("api_key"));
        data.insert("profileArn".into(), json!("arn:p"));
        let mut req = request(data);
        req.body = json!({});
        let headers = create_response_headers(&req, &req.body).unwrap();
        assert_eq!(headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(headers[header::AUTHORIZATION], "Bearer access-token");
        assert_eq!(headers["x-amzn-kiro-origin"], "AI_EDITOR");
        assert_eq!(headers["x-amzn-codewhisperer-optout"], "true");
        assert_eq!(headers[header::USER_AGENT], "KiroIDE-1.4.154-KiroIDE/acp-client");
        assert_eq!(headers["x-amzn-kiro-attempt"], "1;max=3");
        assert_eq!(headers["x-amzn-kiro-profile"], "arn:p");
        assert_eq!(headers["TokenType"], "API_KEY");
        assert_eq!(headers["x-amz-sso-bearer"], "access-token");
    }

    // go: internal/proxy/executor/kiro_createresponse_test.go::TestKiroCreateResponseRetryOn429
    #[tokio::test]
    async fn create_response_retries_once_after_429() {
        let upstream = crate::go_tests::support::mock(|attempt, _| {
            if attempt == 1 {
                crate::go_tests::support::Reply::new(429, "")
            } else {
                crate::go_tests::support::Reply::new(200, "data: {}\n\n")
            }
        })
        .await;
        let req = request(serde_json::Map::new());
        let body = json!({"model":"m","input":[],"stream":true});
        let headers = create_response_headers(&req, &body).unwrap();
        let response = send_with_retry(
            &reqwest::Client::new(),
            &upstream.url,
            &headers,
            &body,
            std::time::Duration::ZERO,
        )
        .await
        .unwrap();
        assert_eq!(upstream.hits(), 2);
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(response.bytes().await.unwrap().as_ref(), b"data: {}\n\n");
    }

    // go: internal/proxy/executor/kiro_createresponse_test.go::TestBuildKiroCreateResponseBody
    #[test]
    fn create_response_body_maps_a_conversation_state() {
        let body = json!({
            "conversationState": {
                "conversationId": "conv-1",
                "history": [{"assistantResponseMessage": {"content": "earlier", "toolUses": [{"toolUseId": "tu-1", "name": "read", "input": {"path": "/tmp"}}]}}],
                "currentMessage": {"userInputMessage": {
                    "content": "current question",
                    "modelId": "model-from-body",
                    "origin": "CUSTOM_ORIGIN",
                    "userInputMessageContext": {
                        "tools": [{"toolSpecification": {"name": "calc", "description": "do math", "inputSchema": {"json": {"type": "object"}}}}],
                        "toolResults": [{"toolUseId": "tu-2", "content": [{"text": "result line 1"}, {"text": "result line 2"}]}]
                    },
                    "images": [{"format": "JPEG", "source": {"bytes": "aGVsbG8="}}]
                }}
            },
            "additionalModelRequestFields": {"thinking": {"type": "enabled", "display": "summarized"}, "reasoning": {"effort": "high"}},
            "profileArn": "arn:profile:from-body"
        });
        let out = create_response_body(&body, "arg-model", "arn:profile:from-psd");
        assert_eq!(out["model"], "model-from-body");
        assert_eq!(out["origin"], "CUSTOM_ORIGIN");
        assert_eq!(out["profileArn"], "arn:profile:from-body");
        assert_eq!(out["stream"], true);
        assert_eq!(out["metadata"]["kiro:agent_mode"], "vibe");
        assert_eq!(out["metadata"]["kiro:conversation_id"], "conv-1");
        let tools = out["tools"].as_array().expect("tools");
        assert_eq!(tools.len(), 1);
        assert_eq!((tools[0]["name"].as_str(), tools[0]["type"].as_str()), (Some("calc"), Some("function")));
        let input = out["input"].as_array().expect("input");
        let found_output = input.iter().any(|item| item["type"] == "function_call_output" && item["call_id"] == "tu-2" && item["output"] == "result line 1\nresult line 2");
        let found_tool_call = input.iter().any(|item| item["type"] == "function_call" && item["name"] == "read" && item["call_id"] == "tu-1");
        let found_image = input.iter().any(|item| {
            item["content"].as_array().is_some_and(|parts| parts.iter().any(|part| part["type"] == "input_image" && part["image_url"].as_str().is_some_and(|url| url.starts_with("data:image/jpeg;base64,"))))
        });
        assert!(found_output && found_image && found_tool_call, "input missing mapped items: {out}");
        assert_eq!(out["reasoning"], json!({"type": "enabled", "summary": "summarized", "effort": "high"}));
        // The connection's ARN and the argument model fill in what the body lacks.
        let bare = json!({"conversationState": {"currentMessage": {"userInputMessage": {"content": "hi"}}}});
        let fallback = create_response_body(&bare, "arg-model", "arn:profile:from-psd");
        assert_eq!((fallback["model"].as_str(), fallback["profileArn"].as_str(), fallback["origin"].as_str()), (Some("arg-model"), Some("arn:profile:from-psd"), Some("AI_EDITOR")));
    }
}
