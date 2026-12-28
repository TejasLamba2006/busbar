//! grok.com Imagine lane (Go `internal/handlers/media/grok_web.go`): the Cloudflare-gated
//! conversations/new endpoint and the asset download live in the executor, so this side only
//! resolves the connection's cookie and hands the turn over.

use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use busbar_executor::{GrokMediaResult, GrokWebExecutor, MediaJob};
use serde_json::{Map, Value, json};

use crate::ApiState;

/// `/v1/images/generations` and `/v1/images/edits` for grok-web's `grok-image` model.
pub(super) async fn image(state: &ApiState, body: &[u8], headers: &HeaderMap) -> Response {
    let request: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let prompt = request
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if prompt.is_empty() {
        return fail("missing required field: prompt");
    }
    let count = request
        .get("n")
        .and_then(Value::as_i64)
        .unwrap_or(1)
        .clamp(1, 4) as usize;
    let size = request
        .get("size")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match run(state, headers, prompt, "image", size, 0.0, count).await {
        Ok(results) => written(&results),
        Err(response) => response,
    }
}

/// `/v1/videos/generations` for grok-web's `grok-video` model: one iteration only, video quota is
/// about one a day even on paid tiers.
pub(super) async fn video(state: &ApiState, body: &[u8], headers: &HeaderMap) -> Response {
    let request: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let prompt = request
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if prompt.is_empty() {
        return fail("missing required field: prompt");
    }
    let size = request
        .get("size")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let seconds = request
        .get("seconds")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    match run(state, headers, prompt, "video", size, seconds, 1).await {
        Ok(results) if results.is_empty() => fail("grok-web returned no video asset"),
        Ok(results) => written(&results[..1]),
        Err(response) => response,
    }
}

async fn run(
    state: &ApiState,
    headers: &HeaderMap,
    prompt: &str,
    kind: &str,
    size: &str,
    duration: f64,
    count: usize,
) -> Result<Vec<GrokMediaResult>, Response> {
    let pinned = headers
        .get("x-connection-id")
        .or_else(|| headers.get("x-provider-connection-id"))
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty());
    let connection = state
        .repo
        .get_media_connections("grok-web", true, Some(kind), state.client_id())
        .map_err(|cause| fail(cause.to_string()))?
        .into_iter()
        .find(|connection| pinned.is_none_or(|id| id == connection.id))
        .ok_or_else(|| fail("no active connection for grok-web"))?;
    crate::media::meter::note_connection(&connection);
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    let credential = data
        .get("apiKey")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .or_else(|| data.get("accessToken").and_then(Value::as_str))
        .unwrap_or_default();
    let conn_data = data
        .get("providerSpecificData")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_else(Map::new);
    let _ = state.repo.update_connection_last_used(&connection.id);
    let target = conn_data
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("https://grok.com");
    let (proxy_url, relay_url) = match busbar_chat::egress::resolve_call_egress(&state.repo, "grok-web", &connection.data, target)
        .map_err(|refusal| fail(refusal.message()))?
        .route
    {
        busbar_chat::egress::Route::Direct => (None, None),
        busbar_chat::egress::Route::Proxy { url, .. } => (Some(url), None),
        busbar_chat::egress::Route::Relay { url } => (None, Some(url)),
    };
    GrokWebExecutor::generate_media(MediaJob {
        credential,
        conn_data: &conn_data,
        proxy_url: proxy_url.as_deref(),
        relay_url: relay_url.as_deref(),
        prompt,
        kind,
        size,
        duration,
        count,
    })
    .await
    .map_err(|cause| fail(cause.to_string()))
}

fn written(results: &[GrokMediaResult]) -> Response {
    let data = results
        .iter()
        .map(|result| {
            let mut entry = json!({"b64_json": result.b64});
            if !result.mime.is_empty() {
                entry["mime_type"] = json!(result.mime);
            }
            entry
        })
        .collect::<Vec<_>>();
    Json(json!({"created": chrono::Utc::now().timestamp(), "data": data})).into_response()
}

/// Go's lane handlers return every failure to the caller as a 502.
fn fail(message: impl Into<String>) -> Response {
    crate::media::forward::error(StatusCode::BAD_GATEWAY, message)
}

#[cfg(test)]
mod tests {
    use crate::media::test_support::{call, seed_connection, serve, state};
    use axum::{
        Router,
        body::Body,
        http::{Request, StatusCode},
        routing::any,
    };
    use base64::Engine;
    use serde_json::{Value, json};

    const CHUNK: &str = r#"{"result":{"response":{"cardAttachment":{"jsonData":"{\"image_chunk\":{\"progress\":100,\"imageUrl\":\"/img/final.jpg\",\"mimeType\":\"image/jpeg\"}}"}}}}"#;

    async fn mock(uri: axum::http::Uri) -> axum::response::Response {
        let (type_, body) = if uri.path().starts_with("/img/") {
            ("image/jpeg", vec![0xff, 0xd8, 0xff, 0xe0])
        } else {
            ("text/plain", CHUNK.as_bytes().to_vec())
        };
        axum::response::Response::builder()
            .header("content-type", type_)
            .body(Body::from(body))
            .unwrap()
    }

    // go: internal/handlers/media/grok_web.go::handleGrokWebImage
    #[tokio::test]
    async fn images_route_serves_grok_web_through_the_connection_cookie() {
        let (_dir, state) = state();
        let address = serve(Router::new().fallback(any(mock))).await;
        seed_connection(
            &state,
            "gw1",
            "grok-web",
            "apikey",
            1,
            json!({"apiKey":"sso=abc","providerSpecificData":{"baseUrl":format!("http://{address}"),"allowPrivateNetworking":true}}),
        );
        let request = Request::post("/images/generations")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"model":"grok-web/grok-image","prompt":"a cat","n":9}).to_string(),
            ))
            .unwrap();
        let (status, _, body) = call(crate::media::images::routes(), &state, request).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let body: Value = serde_json::from_slice(&body).unwrap();
        let data = body["data"].as_array().unwrap();
        assert_eq!(data.len(), 4);
        assert_eq!(data[0]["mime_type"], "image/jpeg");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(data[0]["b64_json"].as_str().unwrap())
                .unwrap(),
            [0xff, 0xd8, 0xff, 0xe0]
        );
    }

    // go: internal/handlers/media/grok_web.go::grokCookie
    #[tokio::test]
    async fn images_route_reports_a_missing_grok_web_connection_as_502() {
        let (_dir, state) = state();
        let request = Request::post("/images/generations")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"model":"grok-web/grok-image","prompt":"a cat"}).to_string(),
            ))
            .unwrap();
        let (status, _, body) = call(crate::media::images::routes(), &state, request).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(String::from_utf8_lossy(&body).contains("no active connection for grok-web"));
    }

    // go: internal/handlers/media/grok_web.go::handleGrokWebVideo
    #[tokio::test]
    async fn videos_route_serves_one_grok_web_asset_and_never_loops() {
        const VIDEO_CHUNK: &str = r#"{"result":{"response":{"cardAttachment":{"jsonData":"{\"render\":{\"url\":\"/v/final.mp4\"}}"}}}}"#;
        let (_dir, state) = state();
        let address = serve(Router::new().fallback(any(|uri: axum::http::Uri| async move {
            let (type_, body) = if uri.path().starts_with("/v/") {
                ("video/mp4", b"aaaaftyp\0\0\0\0".to_vec())
            } else {
                ("text/plain", VIDEO_CHUNK.as_bytes().to_vec())
            };
            axum::response::Response::builder()
                .header("content-type", type_)
                .body(Body::from(body))
                .unwrap()
        })))
        .await;
        seed_connection(
            &state,
            "gw1",
            "grok-web",
            "apikey",
            1,
            json!({"apiKey":"sso=abc","providerSpecificData":{"baseUrl":format!("http://{address}"),"allowPrivateNetworking":true}}),
        );
        let request = Request::post("/videos/generations")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"model":"grok-web/grok-video","prompt":"a dance","size":"9:16","seconds":8}).to_string(),
            ))
            .unwrap();
        let (status, _, body) = call(super::super::video::routes(), &state, request).await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let body: Value = serde_json::from_slice(&body).unwrap();
        let data = body["data"].as_array().unwrap();
        assert_eq!(data.len(), 1);
        assert_eq!(data[0]["mime_type"], "video/mp4");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(data[0]["b64_json"].as_str().unwrap())
                .unwrap(),
            b"aaaaftyp\0\0\0\0"
        );
    }
}
