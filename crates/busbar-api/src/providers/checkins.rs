use axum::{Json, Router, extract::State, routing::get};
use serde_json::{Map, Value, json};

use super::checkin_ledger::CheckinLedger;
use crate::ApiState;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/qoder/checkins", get(qoder_checkins))
        .route("/api/minimax/checkins", get(minimax_checkins))
        .route("/api/autoclaw/checkins", get(autoclaw_checkins))
}

async fn qoder_checkins(State(state): State<ApiState>) -> Json<Value> {
    Json(json!({"checkins": read_ledger_rows(&state, "qoder-checkin.json")}))
}

async fn minimax_checkins(State(state): State<ApiState>) -> Json<Value> {
    Json(json!({"checkins": CheckinLedger::open(state.config.data_dir.join("minimax-checkin.json")).results()}))
}

async fn autoclaw_checkins(State(state): State<ApiState>) -> Json<Value> {
    Json(json!({"checkins": CheckinLedger::open(state.config.data_dir.join("autoclaw-checkin.json")).results()}))
}

fn read_ledger_rows(state: &ApiState, file: &str) -> Vec<Value> {
    let path = state.config.data_dir.join(file);
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let Ok(entries) = serde_json::from_slice::<Map<String, Value>>(&bytes) else {
        return Vec::new();
    };
    entries.into_values().collect()
}

