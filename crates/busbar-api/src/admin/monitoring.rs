//! Model-breaker panel, Prometheus metrics and the routing-decision explainer.

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use busbar_resilience::modelbreaker;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ApiState;
use crate::media::error_json::json_error;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/model-breakers", get(model_breakers))
        .route("/api/model-breakers/reset", post(reset_all))
        .route(
            "/api/model-breakers/{provider}/{model}/reset",
            post(reset_one),
        )
        .route("/api/metrics", get(metrics))
        .route("/api/routing/decisions/{request_id}", get(route_decision))
}

async fn metrics() -> Response {
    busbar_resilience::observ::handler().into_response()
}

fn rank(state: modelbreaker::State) -> u8 {
    match state {
        modelbreaker::State::Disabled => 0,
        modelbreaker::State::Cooling => 1,
        modelbreaker::State::Closed => 2,
    }
}

/// Cooling and disabled rows first: that is what an operator opens the panel for.
async fn model_breakers() -> Response {
    let mut statuses = modelbreaker::all_statuses();
    statuses.sort_by_key(|s| rank(s.state));
    (StatusCode::OK, Json(json!({"models": statuses}))).into_response()
}

async fn reset_one(Path((provider, model)): Path<(String, String)>) -> Response {
    if provider.is_empty() || model.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "provider and model are required");
    }
    modelbreaker::breaker_for(&provider, &model, modelbreaker::Options::default()).reset();
    (StatusCode::OK, Json(json!({"status": "ok"}))).into_response()
}

async fn reset_all() -> Response {
    modelbreaker::reset_all();
    (StatusCode::OK, Json(json!({"status": "ok"}))).into_response()
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct StoredLatency {
    total: i64,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default, rename_all = "camelCase")]
struct StoredAttempt {
    connection_id: String,
    provider: String,
    model: String,
    status_code: i64,
    error: String,
    latency_ms: i64,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct StoredDetail {
    id: String,
    provider: String,
    model: String,
    requested_model: String,
    connection_id: String,
    account: String,
    combo: String,
    cache_source: String,
    status: String,
    timestamp: String,
    latency: StoredLatency,
    tokens: Value,
    attempts: Vec<StoredAttempt>,
    route_decision: Vec<Value>,
}

fn factor(name: &str, value: &str, status: &str, weight: f64, contribution: f64) -> Value {
    json!({"name": name, "value": value, "status": status, "weight": weight, "contribution": contribution})
}

fn or_unknown(text: &str) -> &str {
    if text.is_empty() { "unknown" } else { text }
}

/// Factors derived for a row recorded before routing decisions were stored.
fn factors_from_row(row: &StoredDetail) -> Vec<Value> {
    let target = format!("{}/{}", row.provider, row.model)
        .trim_matches('/')
        .to_owned();
    let mut factors = Vec::with_capacity(5);
    factors.push(if row.combo.is_empty() {
        factor("Direct routing", &target, "neutral", 0.25, 0.15)
    } else {
        factor("Combo routing", &row.combo, "positive", 0.25, 0.25)
    });
    let known = !row.provider.is_empty() && !row.model.is_empty();
    factors.push(if known {
        factor("Provider target", &target, "positive", 0.2, 0.2)
    } else {
        factor("Provider target", &target, "warning", 0.2, 0.08)
    });
    let (status, contribution) = match row.status.as_str() {
        "success" => ("positive", 0.2),
        "canceled" => ("neutral", 0.0),
        _ => ("negative", 0.0),
    };
    factors.push(factor(
        "Request outcome",
        &row.status,
        status,
        0.2,
        contribution,
    ));
    let (status, contribution) = match row.latency.total {
        ..=5000 => ("positive", 0.1),
        5001..=15000 => ("warning", 0.05),
        _ => ("negative", 0.02),
    };
    factors.push(factor(
        "Latency",
        &format!("{}ms", row.latency.total),
        status,
        0.1,
        contribution,
    ));
    let source = if row.cache_source.is_empty() {
        "upstream"
    } else {
        &row.cache_source
    };
    factors.push(if row.cache_source == "semantic" {
        factor("Cache", source, "positive", 0.05, 0.05)
    } else {
        factor("Cache", source, "neutral", 0.05, 0.025)
    });
    factors
}

fn resilience_section(registry: &busbar_resilience::resilience::Registry, provider: &str) -> Option<Value> {
    if provider.is_empty() {
        return None;
    }
    let prefix = format!("{provider}|");
    let breakers: Vec<Value> = registry
        .all_breaker_statuses()
        .into_iter()
        .filter(|b| b.name == provider || b.name.starts_with(&prefix))
        .map(|b| json!(b))
        .collect();
    let gate_prefix = format!("{provider}:");
    let gates: Vec<Value> = registry
        .semaphore_stats()
        .into_iter()
        .filter(|g| g.key.starts_with(&gate_prefix))
        .map(|g| {
            let mut value = json!({"key": g.key, "running": g.running, "queued": g.queued, "maxConcurrency": g.max_concurrency});
            if let Some(until) = g.blocked_until {
                value["blockedUntil"] = json!(until);
            }
            value
        })
        .collect();
    if breakers.is_empty() && gates.is_empty() {
        return None;
    }
    Some(json!({"breakers": breakers, "accountGates": gates}))
}

async fn route_decision(State(state): State<ApiState>, Path(request_id): Path<String>) -> Response {
    if request_id.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "invalid request id");
    }
    let repo = state.repo.clone();
    let id = request_id.clone();
    let stored = tokio::task::spawn_blocking(move || repo.get_request_detail_by_id(&id)).await;
    let raw = match stored {
        Ok(Ok(Some(raw))) => raw,
        Ok(Ok(None)) => return json_error(StatusCode::NOT_FOUND, "Routing decision not found"),
        Ok(Err(e)) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let Ok(row) = serde_json::from_str::<StoredDetail>(&raw) else {
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "stored request detail is unreadable",
        );
    };
    let factors = if row.route_decision.is_empty() {
        factors_from_row(&row)
    } else {
        row.route_decision.clone()
    };
    let target = format!("{}/{}", or_unknown(&row.provider), or_unknown(&row.model));
    let (route_type, summary) = if row.combo.is_empty() {
        (
            "direct",
            format!("Request {} was routed directly to {target}.", row.id),
        )
    } else {
        (
            "combo",
            format!(
                "Request {} was routed through combo {} to {target}.",
                row.id, row.combo
            ),
        )
    };
    let mut body = json!({
        "requestId": row.id,
        "generatedAt": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "routeType": route_type,
        "summary": summary,
        "model": row.model,
        "requestedModel": row.requested_model,
        "provider": row.provider,
        "connectionId": row.connection_id,
        "status": row.status,
        "durationMs": row.latency.total,
        "tokens": row.tokens,
        "factors": factors,
    });
    let optional = [
        ("account", &row.account),
        ("combo", &row.combo),
        ("cacheSource", &row.cache_source),
        ("timestamp", &row.timestamp),
    ];
    for (key, value) in optional {
        if !value.is_empty() {
            body[key] = json!(value);
        }
    }
    if !row.attempts.is_empty() {
        let attempt_json = |a: &StoredAttempt| {
            json!({"connectionId": a.connection_id, "provider": a.provider, "model": a.model,
                   "statusCode": a.status_code, "error": a.error, "latencyMs": a.latency_ms})
        };
        body["attempts"] = json!(row.attempts.iter().map(attempt_json).collect::<Vec<_>>());
        let fallbacks: Vec<Value> = row
            .attempts
            .iter()
            .filter(|a| a.status_code >= 400 || !a.error.is_empty())
            .map(|a| {
                let mut v = json!({"provider": a.provider, "model": a.model, "statusCode": a.status_code, "latencyMs": a.latency_ms});
                if !a.error.is_empty() {
                    v["error"] = json!(a.error);
                }
                v
            })
            .collect();
        if !fallbacks.is_empty() {
            body["fallbacksTriggered"] = json!(fallbacks);
        }
    }
    if let Some(section) = resilience_section(&state.chat.resilience.registry, &row.provider) {
        body["resilience"] = section;
    }
    (StatusCode::OK, Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    // go: internal/handlers/dashboard/model_breaker_test.go::TestHandleResetModelBreaker_RejectsMissingPair
    #[tokio::test]
    async fn reset_one_rejects_a_missing_provider_or_model() {
        // The router never produces an empty segment, so the handler is called directly.
        for (provider, model) in [("", "m"), ("openai", ""), ("", "")] {
            let response = reset_one(Path((provider.into(), model.into()))).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{provider:?} {model:?}");
        }
    }
}
