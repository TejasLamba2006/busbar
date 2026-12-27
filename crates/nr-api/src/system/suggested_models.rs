use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ApiState;

#[derive(Deserialize)]
struct SuggestionQuery {
    url: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Model {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_length: Option<i64>,
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/providers/suggested-models", get(suggested_models))
}

async fn suggested_models(
    State(state): State<ApiState>,
    Query(query): Query<SuggestionQuery>,
) -> axum::response::Response {
    if query.url.is_empty() || query.kind.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"Missing url or type"})),
        )
            .into_response();
    }
    if !matches!(
        query.kind.as_str(),
        "openrouter-free"
            | "opencode-free"
            | "mimo-free"
            | "airforce-free"
            | "minimax-code"
            | "nous-free"
            | "commandcode-free"
            | "commandcode-all"
            | "vercel-free"
            | "free-pi"
    ) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"Unknown filter type"})),
        )
            .into_response();
    }
    let Ok(response) = state
        .http
        .get(&query.url)
        // Cloudflare-fronted catalogues refuse a library identity.
        .header(
            axum::http::header::USER_AGENT,
            if query.kind == "free-pi" {
                nr_providers::free_pi::USER_AGENT
            } else {
                nr_policy::constants::DEFAULT_CLIENT_USER_AGENT
            },
        )
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
    else {
        return (StatusCode::OK, Json(json!({"data":[]}))).into_response();
    };
    if !response.status().is_success() {
        return (StatusCode::OK, Json(json!({"data":[]}))).into_response();
    }
    let Ok(bytes) = response.bytes().await else {
        return (StatusCode::OK, Json(json!({"data":[]}))).into_response();
    };
    if bytes.len() > 32 * 1024 * 1024 {
        return (StatusCode::OK, Json(json!({"data":[]}))).into_response();
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&bytes) else {
        return (StatusCode::OK, Json(json!({"data":[]}))).into_response();
    };
    if query.kind == "nous-free" {
        let data = nr_providers::nous::normalize_nous_free_models(&payload)
            .into_iter()
            .map(|m| Model {
                id: m.id,
                name: m.name,
                context_length: m.context_length,
            })
            .collect::<Vec<_>>();
        return (StatusCode::OK, Json(json!({"data":data}))).into_response();
    }
    let models = model_rows(&payload, &query.kind);
    let mut data = models
        .into_iter()
        .filter_map(|row| filter_model(&row, &query.kind))
        .collect::<Vec<_>>();
    match query.kind.as_str() {
        "openrouter-free" => data.sort_by_key(|m| std::cmp::Reverse(m.context_length.unwrap_or(0))),
        "airforce-free" | "commandcode-free" | "commandcode-all" | "vercel-free" => {
            data.sort_by(|a, b| a.id.cmp(&b.id));
        }
        _ => {}
    }
    (StatusCode::OK, Json(json!({"data":data}))).into_response()
}

fn model_rows(payload: &Value, kind: &str) -> Vec<Value> {
    if kind == "minimax-code" && payload.get("providers").is_some() {
        return vec![payload.clone()];
    }
    payload
        .as_array()
        .cloned()
        .or_else(|| payload.get("data").and_then(Value::as_array).cloned())
        .or_else(|| payload.get("models").and_then(Value::as_array).cloned())
        .unwrap_or_default()
}

fn number_as_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|number| number as i64))
}

fn filter_model(row: &Value, kind: &str) -> Option<Model> {
    let id = row.get("id").and_then(Value::as_str).unwrap_or_default();
    if id.is_empty() {
        return None;
    }
    let name = row
        .get("name")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .unwrap_or(id)
        .to_owned();
    let context_length = row
        .get("context_length")
        .or_else(|| row.get("context_window"))
        .and_then(number_as_i64);
    let matches = match kind {
        "openrouter-free" => {
            row.get("context_length")
                .and_then(Value::as_i64)
                .is_some_and(|n| n >= 200_000)
                && row.pointer("/pricing/prompt").and_then(Value::as_str) == Some("0")
                && row.pointer("/pricing/completion").and_then(Value::as_str) == Some("0")
        }
        "opencode-free" => {
            id != "deepseek-v4-flash-free"
                && (id.ends_with("-free")
                    || nr_providers::models::is_catalog_free_model("opencode", id))
        }
        "mimo-free" => id.starts_with("mimo") || name.to_ascii_lowercase().contains("mimo"),
        "airforce-free" => {
            (row.get("tier").and_then(Value::as_str) == Some("free") || id.ends_with(":free"))
                && row.get("supports_chat").and_then(Value::as_bool) == Some(true)
                && row
                    .get("media_type")
                    .and_then(Value::as_str)
                    .is_none_or(|v| matches!(v, "chat" | "text"))
        }
        "commandcode-free" => id.ends_with(":free") || id.ends_with("-free"),
        "commandcode-all" | "free-pi" => true,
        "minimax-code" => row
            .get("providers")
            .and_then(Value::as_array)
            .is_some_and(|providers| {
                providers.iter().any(|provider| {
                    provider.get("providerId").and_then(Value::as_str) == Some("minimax")
                })
            }),
        "vercel-free" => {
            context_length.is_some_and(|n| n >= 200_000)
                && row.pointer("/pricing/input").and_then(Value::as_str) == Some("0")
                && row.pointer("/pricing/output").and_then(Value::as_str) == Some("0")
        }
        _ => false,
    };
    matches.then_some(Model {
        id: id.to_owned(),
        name,
        context_length,
    })
}
