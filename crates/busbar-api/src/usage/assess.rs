use async_trait::async_trait;
use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use tower::ServiceExt;

use super::assessment::{Assessor, Config, DispatchError, Level, ProbeDispatch};
use crate::ApiState;

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct AssessRequest {
    scope: AssessScope,
    level: String,
    trigger: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct AssessScope {
    #[serde(rename = "type")]
    scope_type: String,
    provider_id: String,
    model_id: String,
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/assess", get(get_assessments).post(assess))
}

fn error(status: StatusCode, message: impl AsRef<str>) -> Response {
    busbar_auth::errors::json_error(status, message.as_ref())
}

/// One sweep at a time, so two dashboard tabs cannot double-probe the same pairs.
static RUN_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Probes travel the same chat dispatch real traffic uses.
struct ChatDispatch(busbar_chat::ChatState);

#[async_trait]
impl ProbeDispatch for ChatDispatch {
    async fn dispatch(&self, body: Vec<u8>) -> Result<(u16, Vec<u8>), DispatchError> {
        let request = Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header("content-type", "application/json")
            .body(Body::from(body))
            .expect("static chat dispatch request is valid");
        let response = busbar_chat::routes()
            .with_state(self.0.clone())
            .oneshot(request)
            .await
            .unwrap_or_else(|never| match never {});
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .map_err(|e| DispatchError::Failed(e.to_string()))?;
        Ok((status, bytes.to_vec()))
    }
}

async fn get_assessments(State(state): State<ApiState>) -> Response {
    match state.repo.list_assessments() {
        Ok(rows) => Json(json!({"data": rows})).into_response(),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn assess(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let dispatch = Arc::new(ChatDispatch(state.chat.clone()));
    let body = match axum::body::to_bytes(request.into_body(), 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read body"),
    };
    run_assess(&state, &body, dispatch, Config::default()).await
}

fn is_llm_type(model_type: &str) -> bool {
    matches!(model_type.trim(), "" | "llm" | "chat" | "completion")
}

/// The run's provider/model pairs: custom-model rows (the ones an operator routes), chat kinds
/// only. A model scope may address a pair that has no custom row.
fn targets(state: &ApiState, scope: &AssessScope) -> Result<Vec<(String, String)>, String> {
    let mut found = Vec::new();
    for model in state.repo.get_custom_models().map_err(|e| e.to_string())? {
        if model.id.is_empty() || model.provider_alias.is_empty() || !is_llm_type(&model.model_type)
        {
            continue;
        }
        let wanted = match scope.scope_type.as_str() {
            "provider" => model.provider_alias == scope.provider_id,
            "model" => {
                model.id == scope.model_id
                    && (scope.provider_id.is_empty() || model.provider_alias == scope.provider_id)
            }
            _ => true,
        };
        if wanted {
            found.push((model.provider_alias, model.id));
        }
    }
    if scope.scope_type == "model" && !scope.provider_id.is_empty() && found.is_empty() {
        found.push((scope.provider_id.clone(), scope.model_id.clone()));
    }
    Ok(found)
}

pub(super) async fn run_assess(
    state: &ApiState,
    body: &[u8],
    dispatch: Arc<dyn ProbeDispatch>,
    config: Config,
) -> Response {
    let req = if body.is_empty() {
        AssessRequest::default()
    } else {
        match serde_json::from_slice::<AssessRequest>(body) {
            Ok(req) => req,
            Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
        }
    };
    let scope = &req.scope;
    match scope.scope_type.as_str() {
        "all" => {}
        "provider" if scope.provider_id.is_empty() => {
            return error(StatusCode::BAD_REQUEST, "provider scope needs providerId");
        }
        "provider" => {}
        "model" if scope.model_id.is_empty() => {
            return error(StatusCode::BAD_REQUEST, "model scope needs modelId");
        }
        "model" => {}
        other => {
            return error(
                StatusCode::BAD_REQUEST,
                format!("unknown scope type: {other}"),
            );
        }
    }
    let pairs = match targets(state, scope) {
        Ok(pairs) => pairs,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let level = if req.level.is_empty() {
        Level::Quick
    } else {
        match Level::parse(&req.level) {
            Some(level) => level,
            None => {
                return error(
                    StatusCode::BAD_REQUEST,
                    format!("unknown level: {}", req.level),
                );
            }
        }
    };
    let trigger = if req.trigger.is_empty() {
        "on_demand"
    } else {
        req.trigger.as_str()
    };
    let Ok(_running) = RUN_LOCK.try_lock() else {
        return error(StatusCode::CONFLICT, "assessment already running");
    };
    let engine = Assessor {
        dispatch: Some(dispatch),
        store: Some(state.repo.clone()),
        config,
    };
    let run = match engine.run_assessment(&pairs, level, trigger).await {
        Ok(run) => run,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    match state.repo.list_assessments() {
        Ok(rows) => Json(json!({"run": run, "data": rows})).into_response(),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}
