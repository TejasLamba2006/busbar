use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use busbar_db::usage::{EvalRun, EvalSuite};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ApiState;

pub(super) fn dashboard_routes() -> Router<ApiState> {
    Router::new()
        .route("/api/evals", get(list_evals))
        .route("/api/evals/run", post(run_evals))
        .route(
            "/api/evals/suites/{id}",
            get(get_suite).delete(delete_suite),
        )
        .route("/api/evals/suites", get(list_evals).post(save_suite))
}

fn error(status: StatusCode, message: impl ToString) -> Response {
    let message = message.to_string();
    let (kind, code) = match status {
        StatusCode::NOT_FOUND => ("invalid_request_error", "model_not_found"),
        StatusCode::INTERNAL_SERVER_ERROR => ("server_error", "internal_server_error"),
        StatusCode::CONFLICT => ("invalid_request_error", "conflict"),
        _ => ("invalid_request_error", "bad_request"),
    };
    (
        status,
        Json(json!({"error":{"message":message,"type":kind,"code":code}})),
    )
        .into_response()
}

fn builtin_suites() -> Result<Vec<EvalSuite>, serde_json::Error> {
    serde_json::from_str(include_str!("evals_builtin.json"))
}

pub(super) fn builtin_eval_suites() -> Vec<EvalSuite> {
    builtin_suites().unwrap_or_default()
}
async fn list_evals(State(state): State<ApiState>) -> Response {
    let mut suites = match builtin_suites() {
        Ok(suites) => suites,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err),
    };
    let custom = match state.repo.list_custom_eval_suites() {
        Ok(suites) => suites,
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to list eval suites",
            );
        }
    };
    suites.extend(custom);
    let runs: Vec<EvalRun> = match state.repo.list_eval_runs(20) {
        Ok(runs) => runs,
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to list eval runs",
            );
        }
    };
    let suites = suites.into_iter().map(suite_view).collect::<Vec<_>>();
    Json(json!({"suites":suites,"recentRuns":runs})).into_response()
}

async fn get_suite(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    match builtin_suites() {
        Ok(suites) => {
            if let Some(suite) = suites.into_iter().find(|suite| suite.id == id) {
                return Json(suite_view(suite)).into_response();
            }
        }
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
    match state.repo.get_custom_eval_suite(&id) {
        Ok(Some(suite)) => Json(suite_view(suite)).into_response(),
        Ok(None) => error(StatusCode::NOT_FOUND, "suite not found"),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to read eval suite",
        ),
    }
}

async fn save_suite(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let bytes = match axum::body::to_bytes(request.into_body(), 4 * 1024 * 1024).await {
        Ok(bytes) if !bytes.is_empty() => bytes,
        _ => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    let mut suite = match serde_json::from_slice::<EvalSuite>(&bytes) {
        Ok(suite) => suite,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    if let Err(message) = validate_suite(&suite) {
        return error(StatusCode::BAD_REQUEST, message);
    }
    let builtins = match builtin_suites() {
        Ok(suites) => suites,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err),
    };
    if builtins.iter().any(|builtin| builtin.id == suite.id) {
        return error(
            StatusCode::CONFLICT,
            format!(
                "a custom suite may not shadow builtin suite id {}",
                suite.id
            ),
        );
    }
    suite.source = "custom".into();
    match state.repo.save_custom_eval_suite(suite) {
        Ok(suite) => Json(suite_view(suite)).into_response(),
        Err(err) => error(StatusCode::BAD_REQUEST, err),
    }
}

async fn delete_suite(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    let builtins = match builtin_suites() {
        Ok(suites) => suites,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err),
    };
    if builtins.iter().any(|builtin| builtin.id == id) {
        return error(StatusCode::CONFLICT, "builtin suites cannot be deleted");
    }
    match state.repo.delete_custom_eval_suite(&id) {
        Ok(true) => Json(json!({"deleted":true})).into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, "suite not found"),
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to delete eval suite",
        ),
    }
}

pub(super) fn validate_suite(suite: &EvalSuite) -> Result<(), &'static str> {
    if suite.id.trim().is_empty() || suite.name.trim().is_empty() || suite.cases.is_empty() {
        return Err("suite id, name, and at least one case are required");
    }
    if suite.cases.iter().any(|case| {
        case.name.trim().is_empty()
            || case.input.messages.is_empty()
            || !busbar_db::usage::valid_eval_case_strategy(&case.expected.strategy)
            || case.expected.value.is_empty()
    }) {
        return Err("invalid eval case");
    }
    Ok(())
}

const MAX_EVAL_REGEX_BYTES: usize = 512;

pub(super) fn evaluate_eval_case(
    case: &busbar_db::usage::EvalCase,
    output: &str,
) -> busbar_db::usage::EvalCaseResult {
    let mut result = busbar_db::usage::EvalCaseResult {
        case_id: case.id.clone(),
        case_name: case.name.clone(),
        actual_snippet: output.chars().take(240).collect(),
        ..Default::default()
    };
    match case.expected.strategy.as_str() {
        "exact" => result.passed = output == case.expected.value,
        "contains" => {
            result.passed = output
                .to_lowercase()
                .contains(&case.expected.value.to_lowercase());
        }
        "regex" if case.expected.value.len() > MAX_EVAL_REGEX_BYTES => {
            result.error = "regex pattern too large for safe evaluation".into();
        }
        "regex" => match regex::Regex::new(&case.expected.value) {
            Ok(pattern) => result.passed = pattern.is_match(output),
            Err(err) => result.error = format!("regex pattern rejected: {err}"),
        },
        "custom" => result.error = "custom strategy has no executable evaluator".into(),
        strategy => result.error = format!("unknown strategy: {strategy}"),
    }
    result
}
fn suite_view(mut suite: EvalSuite) -> Value {
    let count = suite.cases.len();
    suite.source = if suite.source.is_empty() {
        "builtin".into()
    } else {
        suite.source
    };
    let mut view = serde_json::to_value(suite).unwrap_or_else(|_| json!({}));
    view["caseCount"] = json!(count);
    view
}

#[cfg(test)]
pub(super) async fn run_evals_for_test(
    state: ApiState,
    request: axum::extract::Request,
) -> Response {
    run_evals(State(state), request).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvalRunRequest {
    suite_id: String,
    #[serde(default)]
    target: EvalTarget,
    #[serde(default)]
    api_key_id: String,
}

#[derive(Default, Deserialize)]
struct EvalTarget {
    #[serde(rename = "type")]
    target_type: String,
    id: String,
}

async fn run_evals(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    use axum::{body::Body, http::Request};
    use std::time::Instant;
    use tower::ServiceExt;

    let bytes = match axum::body::to_bytes(request.into_body(), 1024 * 1024).await {
        Ok(bytes) if !bytes.is_empty() => bytes,
        Ok(_) | Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    let request = match serde_json::from_slice::<EvalRunRequest>(&bytes) {
        Ok(request) => request,
        Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    if request.suite_id.trim().is_empty() {
        return error(StatusCode::BAD_REQUEST, "suiteId is required");
    }
    if !matches!(
        request.target.target_type.as_str(),
        "" | "suite-default" | "model" | "combo"
    ) {
        return error(
            StatusCode::BAD_REQUEST,
            "target.type must be suite-default, model or combo",
        );
    }
    if matches!(request.target.target_type.as_str(), "model" | "combo")
        && request.target.id.trim().is_empty()
    {
        return error(
            StatusCode::BAD_REQUEST,
            "target.id is required for model and combo targets",
        );
    }
    let key = if request.api_key_id.is_empty() {
        None
    } else {
        match state.repo.get_api_key_by_id(&request.api_key_id) {
            Ok(Some(key)) if key.is_active == 1 => Some(key),
            _ => return error(StatusCode::BAD_REQUEST, "unknown or inactive key"),
        }
    };
    let suite = match builtin_suites() {
        Ok(suites) => suites
            .into_iter()
            .find(|suite| suite.id == request.suite_id),
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err),
    };
    let suite = match suite {
        Some(suite) => Some(suite),
        None => match state.repo.get_custom_eval_suite(&request.suite_id) {
            Ok(suite) => suite,
            Err(_) => {
                return error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "failed to read eval suite",
                );
            }
        },
    };
    let Some(suite) = suite else {
        return error(StatusCode::NOT_FOUND, "suite not found");
    };
    let target_type = if request.target.target_type.is_empty() {
        "suite-default".to_owned()
    } else {
        request.target.target_type.clone()
    };
    let target_id = request.target.id.trim();
    let mut results = Vec::with_capacity(suite.cases.len());
    let mut total_latency = 0_i64;
    for case in &suite.cases {
        let model = match target_type.as_str() {
            "model" => target_id,
            "combo" => target_id,
            _ if !case.model.is_empty() => case.model.as_str(),
            _ => "gpt-4o",
        };
        let body = json!({"model":model,"messages":case.input.messages,"max_tokens":if case.input.max_tokens > 0 {case.input.max_tokens} else {512},"stream":false});
        let request_body = match serde_json::to_vec(&body) {
            Ok(body) => body,
            Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err),
        };
        let start = Instant::now();
        let response = busbar_chat::routes()
            .with_state(state.chat.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/chat/completions")
                    .header("content-type", "application/json")
                    .body(Body::from(request_body))
                    .expect("valid eval request"),
            )
            .await;
        let elapsed = start.elapsed().as_millis() as i64;
        total_latency += elapsed;
        let (passed, error_text, snippet) = match response {
            Ok(response) if response.status().is_success() => {
                let bytes = match axum::body::to_bytes(response.into_body(), 2 * 1024 * 1024).await
                {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        results.push(busbar_db::usage::EvalCaseResult {
                            case_id: case.id.clone(),
                            case_name: case.name.clone(),
                            passed: false,
                            duration_ms: elapsed,
                            error: err.to_string(),
                            ..Default::default()
                        });
                        continue;
                    }
                };
                let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                let output = value
                    .pointer("/choices/0/message/content")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let verdict = evaluate_eval_case(case, output);
                (verdict.passed, verdict.error, verdict.actual_snippet)
            }
            Ok(response) => {
                let status = response.status();
                let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
                    .await
                    .unwrap_or_default();
                let message = serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .and_then(|value| {
                        value
                            .pointer("/error/message")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
                (false, message, String::new())
            }
            Err(_) => (false, "chat dispatch failed".into(), String::new()),
        };
        results.push(busbar_db::usage::EvalCaseResult {
            case_id: case.id.clone(),
            case_name: case.name.clone(),
            passed,
            duration_ms: elapsed,
            error: error_text,
            actual_snippet: snippet,
        });
    }
    let total = results.len() as i64;
    let passed = results.iter().filter(|result| result.passed).count() as i64;
    let failed = total - passed;
    let pass_rate = if total > 0 { (passed * 100) / total } else { 0 };
    let target_type = target_type.to_owned();
    let target_label = match target_type.as_str() {
        "model" => format!("Model: {target_id}"),
        "combo" => format!("Combo: {target_id}"),
        _ => "Suite defaults".into(),
    };
    let mut run = EvalRun {
        id: uuid::Uuid::new_v4().to_string(),
        suite_id: suite.id,
        suite_name: suite.name,
        target_type,
        target_id: target_id.into(),
        target_label,
        api_key_id: key.map_or_else(String::new, |key| key.id),
        pass_rate,
        total,
        passed,
        failed,
        avg_latency_ms: if total > 0 { total_latency / total } else { 0 },
        results,
        created_at: chrono::Utc::now().to_rfc3339(),
    };
    if let Err(err) = state.repo.save_eval_run(&mut run) {
        return error(StatusCode::INTERNAL_SERVER_ERROR, err);
    }
    let mut response = serde_json::to_value(run).unwrap_or_else(|_| json!({}));
    if let Some(fields) = response.as_object_mut() {
        fields.insert(
            "summary".into(),
            json!({"total":total,"passed":passed,"failed":failed,"passRate":pass_rate}),
        );
    }
    Json(response).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    // go: internal/handlers/dashboard/evals_test.go::TestBuiltinEvalSuitesShipWithBinary
    #[test]
    fn builtin_suites_match_dashboard_catalog() {
        let suites = builtin_suites().expect("valid built-in suites");
        assert_eq!(suites.len(), 7);
        assert_eq!(
            suites
                .iter()
                .map(|suite| suite.cases.len())
                .collect::<Vec<_>>(),
            [10, 5, 5, 5, 6, 5, 8]
        );
        assert_eq!(
            suites
                .iter()
                .filter(|suite| suite.source == "builtin")
                .count(),
            7
        );
        assert!(
            suites
                .iter()
                .flat_map(|suite| &suite.cases)
                .all(|case| !case.input.messages.is_empty()
                    && busbar_db::usage::valid_eval_case_strategy(&case.expected.strategy))
        );
    }
}
