use crate::ApiState;
use axum::{
    Json, Router,
    body::to_bytes,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use serde_json::json;

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/settings/proxy-test", post(proxy_test))
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ProxyTest {
    proxy_url: String,
    test_url: String,
    timeout_ms: u64,
}

async fn proxy_test(State(_state): State<ApiState>, request: axum::extract::Request) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = match to_bytes(body, 1024 * 1024).await {
        Ok(value) => value,
        Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read body"),
    };
    let input = match serde_json::from_slice::<ProxyTest>(&bytes) {
        Ok(value) => value,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    let proxy_url = input.proxy_url.trim();
    let proxy = match url::Url::parse(proxy_url) {
        Ok(value)
            if !value.host_str().unwrap_or_default().is_empty() && !value.scheme().is_empty() =>
        {
            value
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok":false,"error":format!("Invalid proxy URL: {proxy_url}")})),
            )
                .into_response();
        }
    };
    let test_url = if input.test_url.trim().is_empty() {
        "https://google.com/"
    } else {
        input.test_url.trim()
    };
    let target = match url::Url::parse(test_url) {
        Ok(value) if matches!(value.scheme(), "http" | "https") && value.host_str().is_some() => {
            value
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok":false,"error":format!("Invalid test URL: {test_url}")})),
            )
                .into_response();
        }
    };
    let timeout = std::time::Duration::from_millis(if input.timeout_ms == 0 {
        8_000
    } else {
        input.timeout_ms.min(30_000)
    });
    let proxy = match reqwest::Proxy::all(proxy.as_str()) {
        Ok(value) => value,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"ok":false,"error":format!("Invalid proxy URL: {proxy_url}")})),
            )
                .into_response();
        }
    };
    let client = match reqwest::Client::builder()
        .proxy(proxy)
        .timeout(timeout)
        .build()
    {
        Ok(value) => value,
        Err(err) => return error(StatusCode::BAD_REQUEST, &err.to_string()),
    };
    let started = std::time::Instant::now();
    let result = tokio::select! {
        result = client.head(target.as_str()).header(header::USER_AGENT, "9Router").timeout(timeout).send() => result,
        _ = tokio::time::sleep_until(parts.extensions.get::<tokio::time::Instant>().copied().unwrap_or_else(|| tokio::time::Instant::now() + timeout)) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok":false,"error":"context deadline exceeded"}))).into_response();
        }
    };
    match result {
        Ok(response) if response.status().is_success() => (StatusCode::OK, Json(json!({"ok":true,"status":response.status().as_u16(),"statusText":response.status().canonical_reason().unwrap_or_default(),"url":target.as_str(),"elapsedMs":started.elapsed().as_millis()}))).into_response(),
        Ok(response) => (response.status(), Json(json!({"ok":false,"error":"Proxy test failed"}))).into_response(),
        Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok":false,"error":err.to_string()}))).into_response(),
    }
}
