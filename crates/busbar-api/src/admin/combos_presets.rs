use crate::ApiState;
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeSet;

#[derive(serde::Serialize)]
struct Item {
    name: String,
    models: Vec<String>,
    exists: bool,
}
#[derive(Deserialize, Default)]
struct SourceQuery {
    source: String,
}
#[derive(Deserialize, Default)]
struct SourceBody {
    #[serde(default)]
    source: String,
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/combos/presets", get(list).post(create))
}
fn error(status: StatusCode, message: impl Into<String>) -> Response {
    crate::media::error_json::json_error(status, message)
}
fn build(source: &str, existing: &BTreeSet<String>) -> Result<Vec<Item>, String> {
    let provider = match source {
        "cursor" => "cu",
        "claude" => "cc",
        _ => return Err("source must be 'cursor' or 'claude'".into()),
    };
    let aliases: &[(&str, &str)] = if source == "claude" {
        &[
            ("fable", "cc/claude-fable-5"),
            ("opus", "cc/claude-opus-5"),
            ("sonnet", "cc/claude-sonnet-5"),
            ("haiku", "cc/claude-haiku-4-5-20251001"),
        ]
    } else {
        &[]
    };
    let extra: &[(&str, &str)] = if source == "claude" {
        &[
            ("default", "cc/claude-sonnet-5"),
            ("opusplan", "cc/claude-opus-5"),
        ]
    } else {
        &[]
    };
    let mut taken = BTreeSet::new();
    let mut items = Vec::new();
    if let Some(models) = busbar_providers::models::provider_models_for(provider) {
        for model in models {
            if !model.is_empty() && taken.insert(model.clone()) {
                items.push(Item {
                    name: model.clone(),
                    models: vec![format!("{provider}/{model}")],
                    exists: existing.contains(model),
                });
            }
        }
    }
    for (name, target) in aliases.iter().chain(extra.iter()) {
        if taken.insert((*name).to_owned()) {
            items.push(Item {
                name: (*name).into(),
                models: vec![(*target).into()],
                exists: existing.contains(*name),
            });
        }
    }
    Ok(items)
}
async fn items(state: &ApiState, source: &str) -> Result<Vec<Item>, Response> {
    let combos = state
        .repo
        .get_combos()
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let existing = combos
        .into_iter()
        .map(|combo| combo.name.trim().to_owned())
        .collect::<BTreeSet<_>>();
    build(source, &existing).map_err(|e| error(StatusCode::BAD_REQUEST, e))
}
async fn list(Query(query): Query<SourceQuery>, State(state): State<ApiState>) -> Response {
    let items = match items(&state, &query.source).await {
        Ok(items) => items,
        Err(err) => return err,
    };
    let to_create = items.iter().filter(|item| !item.exists).count();
    let to_skip = items.len() - to_create;
    (
        StatusCode::OK,
        Json(json!({"source":query.source,"items":items,"toCreate":to_create,"toSkip":to_skip})),
    )
        .into_response()
}
async fn create(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let bytes = match to_bytes(request.into_body(), 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read body"),
    };
    let request = if bytes.is_empty() {
        SourceBody::default()
    } else {
        match serde_json::from_slice::<SourceBody>(&bytes) {
            Ok(value) => value,
            Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
        }
    };
    let items = match items(&state, &request.source).await {
        Ok(items) => items,
        Err(err) => return err,
    };
    let mut created = Vec::new();
    let mut skipped = Vec::new();
    for item in items {
        if item.exists {
            skipped.push(item.name);
            continue;
        }
        let models = match serde_json::to_string(&item.models) {
            Ok(value) => value,
            Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        };
        if let Err(err) = state.repo.create_combo(
            &uuid::Uuid::new_v4().to_string(),
            &item.name,
            None,
            &models,
            "",
            "fallback",
        ) {
            return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string());
        }
        created.push(item.name)
    }
    (StatusCode::OK,Json(json!({"source":request.source,"created":created,"skipped":skipped,"createdCount":created.len(),"skippedCount":skipped.len()}))).into_response()
}
