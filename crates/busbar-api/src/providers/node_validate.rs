//! `POST /api/provider-nodes/validate`: probes a compatible-node base URL with a key without
//! persisting it (Go `provider_nodes_validate.go`).

use std::net::IpAddr;

use axum::{
    Json,
    extract::{Request, State},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    validate_probe::{Headers, headers, probe_do},
    vendor_validate::{chat_completions_url, compatible_node_models_url, node_network_message},
};
use crate::ApiState;

const PROBE_MESSAGE: &str = "Hi there, how are you?";

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct NodeValidationRequest {
    base_url: String,
    api_key: String,
    r#type: String,
    model_id: String,
    api_type: String,
    custom_json: Value,
}

pub(super) async fn validate_provider_node(
    State(state): State<ApiState>,
    request: Request,
) -> Response {
    let local = busbar_auth::is_local_request(&request);
    let Ok(body) = axum::body::to_bytes(request.into_body(), 1 << 20).await else {
        return crate::media::error_json::json_error(
            axum::http::StatusCode::BAD_REQUEST,
            "failed to read body",
        );
    };
    let parsed: NodeValidationRequest = if body.is_empty() {
        NodeValidationRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(_) => {
                return crate::media::error_json::json_error(
                    axum::http::StatusCode::BAD_REQUEST,
                    "invalid JSON",
                );
            }
        }
    };
    Json(run(&state, local, parsed).await).into_response()
}

async fn run(state: &ApiState, local: bool, req: NodeValidationRequest) -> Value {
    let base_url = req.base_url.trim();
    let api_key = req.api_key.trim();
    let custom_no_auth = req.api_type == busbar_policy::customjson::API_TYPE
        && req.custom_json.get("authType").and_then(Value::as_str) == Some("none");
    if base_url.is_empty() || (api_key.is_empty() && !custom_no_auth) {
        return json!({"valid":false,"error":"Base URL and API key required"});
    }
    if !is_valid_http_url(base_url) {
        return json!({"valid":false,"error":"Invalid URL format"});
    }
    // Cloud metadata is refused for every caller, loopback included.
    if is_cloud_metadata_url(base_url).await {
        return json!({"valid":false,"error":"URL not allowed"});
    }
    if !local
        && !private_networking_allowed()
        && crate::media::guard::assert_public_url(base_url)
            .await
            .is_err()
    {
        return json!({"valid":false,"error":"URL not allowed"});
    }
    let model_id = req.model_id.trim();
    if req.api_type == busbar_policy::customjson::API_TYPE {
        return match super::probe::probe_custom_json_configuration(
            &state.http,
            base_url,
            &req.custom_json,
            api_key,
            model_id,
            false,
        )
        .await
        {
            Ok(()) => json!({"valid":true}),
            Err(message) => json!({"valid":false,"error":message}),
        };
    }
    match req.r#type.trim() {
        "custom-embedding" => embedding_node(&state.http, base_url, api_key, model_id).await,
        "anthropic-compatible" => anthropic_node(&state.http, base_url, api_key, model_id).await,
        _ => openai_node(&state.http, base_url, api_key, model_id).await,
    }
}

async fn openai_node(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model_id: &str,
) -> Value {
    let base = base_url.trim_end_matches('/');
    let bearer = format!("Bearer {api_key}");
    let (status, body) = match probe_do(
        client,
        "GET",
        &compatible_node_models_url(base),
        headers([("Authorization", &bearer)]),
        None,
    )
    .await
    {
        Err(error) => return json!({"valid":false,"error":node_network_message(&error)}),
        Ok(result) => result,
    };
    if status == 401 || status == 403 {
        return json!({"valid":false,"error":"API key unauthorized"});
    }
    // A public GET /models proves nothing about the key: verify through /chat/completions.
    let mut model = model_id.to_owned();
    if model.is_empty() && !body.is_empty() {
        model = serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|value| {
                value
                    .pointer("/data/0/id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or_default();
    }
    if !model.is_empty() {
        let payload = serde_json::to_vec(&json!({
            "model": model,
            "messages": [{"role":"user","content":PROBE_MESSAGE}],
            "max_tokens": 1,
        }))
        .ok();
        let chat = probe_do(
            client,
            "POST",
            &chat_completions_url(base),
            headers([
                ("Authorization", &bearer),
                ("Content-Type", "application/json"),
            ]),
            payload,
        )
        .await;
        match chat {
            Ok((chat_status, _)) if chat_status == 401 || chat_status == 403 => {
                return json!({"valid":false,"error":"API key unauthorized"});
            }
            Err(error) if status != 200 => {
                return json!({"valid":false,"error":node_network_message(&error)});
            }
            Ok((200, _)) => return json!({"valid":true,"method":"chat"}),
            // Newer GPT models refuse the name or the size of this cap, which they only say to a good key.
            Ok((400, answer)) if String::from_utf8_lossy(&answer).contains("max_tokens") => {
                return json!({"valid":true,"method":"chat"});
            }
            Ok((chat_status, _)) if status != 200 => {
                return json!({"valid":false,"error":chat_status_message(chat_status),"method":"chat"});
            }
            _ => {}
        }
    }
    if status == 200 {
        return json!({"valid":true});
    }
    json!({"valid":false,"error":models_status_message(status)})
}

async fn anthropic_node(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model_id: &str,
) -> Value {
    let trimmed = base_url.trim();
    let base = trimmed.strip_suffix("/messages").unwrap_or(trimmed);
    let bearer = format!("Bearer {api_key}");
    let anthropic_headers = |content_type: bool| -> Headers {
        let mut out = headers([
            ("x-api-key", api_key),
            ("anthropic-version", "2023-06-01"),
            ("Authorization", &bearer),
        ]);
        if content_type {
            out.insert("Content-Type".into(), "application/json".into());
        }
        out
    };
    let status = match probe_do(
        client,
        "GET",
        &format!("{base}/models"),
        anthropic_headers(false),
        None,
    )
    .await
    {
        Err(error) => return json!({"valid":false,"error":node_network_message(&error)}),
        Ok((status, _)) => status,
    };
    if status == 200 {
        return json!({"valid":true});
    }
    if status == 401 || status == 403 {
        return json!({"valid":false,"error":"API key unauthorized"});
    }
    if !model_id.is_empty() {
        let payload = serde_json::to_vec(&json!({
            "model": model_id,
            "messages": [{"role":"user","content":PROBE_MESSAGE}],
            "max_tokens": 1,
        }))
        .ok();
        return match probe_do(
            client,
            "POST",
            &format!("{base}/chat/completions"),
            anthropic_headers(true),
            payload,
        )
        .await
        {
            Err(error) => json!({"valid":false,"error":node_network_message(&error)}),
            Ok((200, _)) => json!({"valid":true,"method":"chat"}),
            Ok((chat_status, _)) => {
                json!({"valid":false,"error":chat_status_message(chat_status),"method":"chat"})
            }
        };
    }
    json!({"valid":false,"error":models_status_message(status)})
}

async fn embedding_node(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model_id: &str,
) -> Value {
    let base = base_url.trim().trim_end_matches('/');
    if model_id.is_empty() {
        return json!({"valid":false,"error":"Model ID required for embedding validation"});
    }
    let payload = serde_json::to_vec(&json!({"model":model_id,"input":"ping"})).ok();
    match probe_do(
        client,
        "POST",
        &format!("{base}/embeddings"),
        headers([
            ("Authorization", &format!("Bearer {api_key}")),
            ("Content-Type", "application/json"),
        ]),
        payload,
    )
    .await
    {
        Err(error) => json!({"valid":false,"error":node_network_message(&error)}),
        Ok((200, body)) => {
            let dimensions = serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|value| {
                    value
                        .pointer("/data/0/embedding")
                        .and_then(Value::as_array)
                        .map(Vec::len)
                })
                .unwrap_or(0);
            if dimensions > 0 {
                json!({"valid":true,"method":"embeddings","dimensions":dimensions})
            } else {
                json!({"valid":true,"method":"embeddings"})
            }
        }
        Ok((status, _)) if status == 401 || status == 403 => {
            json!({"valid":false,"error":"API key unauthorized"})
        }
        Ok((status, body)) => {
            let mut message = format!("Embeddings request failed ({status})");
            let text = String::from_utf8_lossy(&body);
            if !text.trim().is_empty() {
                message.push_str(": ");
                message.push_str(text.trim());
            }
            json!({"valid":false,"error":message,"method":"embeddings"})
        }
    }
}

fn models_status_message(status: u16) -> String {
    match status {
        401 | 403 => "API key unauthorized".into(),
        404 => "/models endpoint not found - try chat validation with model ID".into(),
        500.. => "Server error - try again later".into(),
        _ => format!("Unexpected response ({status})"),
    }
}

fn chat_status_message(status: u16) -> String {
    match status {
        401 | 403 => "API key unauthorized".into(),
        400 => "Invalid model or bad request".into(),
        404 => "Chat endpoint not found".into(),
        500.. => "Server error - try again later".into(),
        _ => format!("Chat request failed ({status})"),
    }
}

pub(super) fn is_valid_http_url(value: &str) -> bool {
    url::Url::parse(value)
        .is_ok_and(|url| url.host_str().is_some() && matches!(url.scheme(), "http" | "https"))
}

fn is_cloud_metadata_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let octets = ip.octets();
            // 169.254.0.0/16 link-local (AWS/GCP/Azure IMDS), Alibaba, Oracle.
            octets[..2] == [169, 254]
                || octets == [100, 100, 100, 200]
                || octets == [192, 0, 0, 192]
        }
        IpAddr::V6(ip) => {
            ip.segments()[0] & 0xffc0 == 0xfe80
                || ip == std::net::Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x254)
        }
    }
}

/// Go `handlerutil.IsCloudMetadataURL`: metadata services hand out instance credentials, so no
/// caller (loopback included) may aim a node at one.
pub(crate) async fn is_cloud_metadata_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let trimmed = host.trim_matches(['[', ']']);
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return is_cloud_metadata_ip(ip);
    }
    if host == "metadata.google.internal" || host.ends_with(".metadata.google.internal") {
        return true;
    }
    for suffix in [".nip.io", ".sslip.io"] {
        if let Some(prefix) = host.strip_suffix(suffix)
            && prefix
                .replace('-', ".")
                .parse::<IpAddr>()
                .is_ok_and(is_cloud_metadata_ip)
        {
            return true;
        }
    }
    match tokio::net::lookup_host((host.as_str(), 0)).await {
        Ok(found) => found
            .into_iter()
            .any(|addr| is_cloud_metadata_ip(addr.ip())),
        Err(_) => false,
    }
}

pub(super) fn private_networking_allowed() -> bool {
    #[cfg(test)]
    if let Some(allowed) = test_override::get() {
        return allowed;
    }
    crate::media::guard::private_networking_allowed()
}

/// Per-thread stand-in for `ALLOW_PRIVATE_NETWORKING`, so tests need no process-wide env writes.
#[cfg(test)]
pub(super) mod test_override {
    use std::cell::Cell;

    thread_local! {
        static ALLOWED: Cell<Option<bool>> = const { Cell::new(None) };
    }

    pub(in crate::providers) fn get() -> Option<bool> {
        ALLOWED.with(Cell::get)
    }

    pub(in crate::providers) fn set(value: Option<bool>) {
        ALLOWED.with(|cell| cell.set(value));
    }
}

#[cfg(test)]
mod local_trust_tests {
    use super::*;
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;

    /// A tunnel visitor arrives from loopback and must not get the local caller's private-network pass.
    #[tokio::test]
    async fn a_tunnel_visitor_is_not_a_local_caller() {
        let (_file, state) = crate::providers::tests::test_state();
        test_override::set(Some(false));
        let mut request = Request::builder()
            .header("x-forwarded-for", "203.0.113.9")
            .body(axum::body::Body::from(r#"{"baseUrl":"http://10.0.0.1/v1","apiKey":"k"}"#))
            .unwrap();
        request.extensions_mut().insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1))));
        let response = validate_provider_node(State(state), request).await;
        let body = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap();
        test_override::set(None);
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["error"], "URL not allowed");
    }
}
