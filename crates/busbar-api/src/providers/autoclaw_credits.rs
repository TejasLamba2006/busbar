use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::get};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ApiState;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreditsSnapshot {
    total: i64,
    #[serde(default)]
    reward_points: Option<i64>,
    #[serde(default)]
    ledger: Vec<LedgerEntry>,
    captured_at: String,
    source: String,
}

#[derive(Deserialize)]
struct LedgerEntry {
    description: String,
    date: String,
    amount: i64,
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/usage/autoclaw-credits", get(get_credits))
}

async fn get_credits() -> impl IntoResponse {
    let path = std::env::var_os("AUTOCLAW_SNAPSHOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from("."))
                .join(".ciel/state/autoclaw-credits.json")
        });
    let unavailable = |message: &'static str| {
        (StatusCode::NOT_FOUND, Json(json!({"error":message}))).into_response()
    };
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(_) => return unavailable("autoclaw credits snapshot not found"),
    };
    let snapshot = match serde_json::from_slice::<CreditsSnapshot>(&bytes) {
        Ok(snapshot) if chrono::DateTime::parse_from_rfc3339(&snapshot.captured_at).is_ok() => {
            snapshot
        }
        _ => return unavailable("autoclaw credits snapshot unreadable"),
    };
    let mut response = Json(json!({
        "total": snapshot.total,
        "rewardPoints": snapshot.reward_points,
        "ledger": snapshot.ledger.into_iter().map(|entry| json!({"description":entry.description,"date":entry.date,"amount":entry.amount})).collect::<Vec<Value>>(),
        "capturedAt": snapshot.captured_at,
        "source": snapshot.source,
    })).into_response();
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        "no-store".parse().unwrap(),
    );
    response
}
