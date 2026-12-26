use axum::{
    Router,
    body::Body,
    extract::State,
    http::{Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use chrono::DateTime;
use nr_auth::AuthenticatedApiKey;
use serde::Deserialize;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::{ApiState, media::error_json::json_error};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlaygroundRequest {
    model: String,
    messages: Vec<Value>,
    #[serde(default)]
    stream: bool,
    temperature: Option<Value>,
    max_tokens: Option<i64>,
    key_id: Option<String>,
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/playground/chat", post(chat))
}

async fn chat(State(state): State<ApiState>, body: axum::body::Bytes) -> Response {
    let Ok(request) = serde_json::from_slice::<PlaygroundRequest>(&body) else {
        return json_error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    if request.model.is_empty() || request.messages.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "model and messages are required");
    }

    let key = if let Some(key_id) = request.key_id.clone().filter(|id| !id.is_empty()) {
        let repo = state.repo.clone();
        // Go answers a failed lookup the same as a missing row: the key cannot scope the turn.
        let key = match tokio::task::spawn_blocking(move || repo.get_api_key_by_id(&key_id)).await {
            Ok(Ok(Some(key))) if key.is_active == 1 => key,
            _ => {
                return json_error(StatusCode::BAD_REQUEST, "unknown or inactive key");
            }
        };
        if let Some(expires) = key
            .extra
            .get("expiresAt")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            && DateTime::parse_from_rfc3339(expires)
                .map_or(true, |expires| chrono::Utc::now() >= expires)
        {
            return json_error(StatusCode::BAD_REQUEST, "expired API key");
        }
        if let Some(rule) = key.refused_rule() {
            return json_error(
                StatusCode::FORBIDDEN,
                format!("This API key is refused. It has {rule}."),
            );
        }
        if let Some(endpoint) = key.refused_endpoint("/chat/completions") {
            return json_error(
                StatusCode::FORBIDDEN,
                format!("API key is not authorized for endpoint {endpoint}"),
            );
        }
        Some(key)
    } else {
        None
    };

    let mut payload =
        json!({"model":request.model,"messages":request.messages,"stream":request.stream});
    if let Some(tokens) = request.max_tokens {
        payload["max_tokens"] = Value::from(tokens);
    }
    if let Some(temperature) = request.temperature {
        payload["temperature"] = temperature;
    }
    let mut inner = Request::builder()
        .method("POST")
        .uri("/chat/completions")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(&payload).unwrap_or_default()))
        .expect("static playground request is valid");
    if let Some(key) = key {
        inner.extensions_mut().insert(AuthenticatedApiKey(key));
    }
    nr_chat::routes()
        .with_state(state.chat)
        .oneshot(inner)
        .await
        .expect("infallible chat router")
        .into_response()
}
