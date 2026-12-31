use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::Utc;
use busbar_auth::client_routes::Principal;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::time::Duration as TokioDuration;

use crate::ApiState;

#[derive(Deserialize, Default)]
pub(super) struct PeriodQuery {
    pub(super) period: Option<String>,
    pub(super) views: Option<String>,
}

#[derive(Deserialize, Default)]
pub(super) struct DetailsQuery {
    period: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

#[derive(Deserialize, Default)]
pub(super) struct ExportQuery {
    period: Option<String>,
    format: Option<String>,
}

pub(super) fn engine_routes() -> Router<ApiState> {
    Router::new()
        .route("/usage/stream", get(usage_stream))
        .route("/usage/stats", get(super::stats::usage_stats))
        .route("/usage/chart", get(super::chart::usage_chart))
}

pub(super) fn dashboard_routes() -> Router<ApiState> {
    Router::new()
        .route("/api/usage/stream", get(usage_stream))
        .route("/api/usage/stats", get(super::stats::usage_stats))
        .route("/api/usage/chart", get(super::chart::usage_chart))
        .route(
            "/api/usage/dashboard",
            get(super::dashboard::usage_dashboard),
        )
        .route("/api/usage/request-details", get(request_details))
        .route("/api/usage/request-details/{id}", get(request_detail))
        .route("/api/usage/export", get(usage_export))
}

pub(super) fn api_error(status: StatusCode, error: impl ToString) -> Response {
    let message = error.to_string();
    let (error_type, code) = match status {
        StatusCode::UNAUTHORIZED => ("authentication_error", "invalid_api_key".to_owned()),
        StatusCode::FORBIDDEN => ("permission_error", "insufficient_quota".to_owned()),
        StatusCode::NOT_FOUND => ("invalid_request_error", "model_not_found".to_owned()),
        StatusCode::TOO_MANY_REQUESTS => ("rate_limit_error", "rate_limit_exceeded".to_owned()),
        StatusCode::INTERNAL_SERVER_ERROR => ("server_error", "internal_server_error".to_owned()),
        StatusCode::BAD_GATEWAY => ("server_error", "bad_gateway".to_owned()),
        StatusCode::SERVICE_UNAVAILABLE => ("server_error", "service_unavailable".to_owned()),
        StatusCode::GATEWAY_TIMEOUT => ("server_error", "gateway_timeout".to_owned()),
        StatusCode::BAD_REQUEST => ("invalid_request_error", "bad_request".to_owned()),
        _ => ("invalid_request_error", status.as_u16().to_string()),
    };
    (
        status,
        Json(json!({"error":{"message":message,"type":error_type,"code":code}})),
    )
        .into_response()
}

fn cached_tokens(raw: &str) -> i64 {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return 0;
    };
    [
        "cached_tokens",
        "cache_read_input_tokens",
        "prompt_tokens_details.cached_tokens",
        "input_tokens_details.cached_tokens",
        "prompt_eval_cached_count",
    ]
    .into_iter()
    .find_map(|path| {
        path.split('.')
            .try_fold(&value, |v, key| v.get(key))
            .and_then(Value::as_i64)
    })
    .unwrap_or_default()
}

/// Go `exportTokensField`: one token count out of the row's stored usage JSON, as text. A row
/// whose JSON is unreadable yields "0" rather than failing the whole export.
fn export_tokens_field(tokens_json: &str, field: &str) -> String {
    match serde_json::from_str::<Map<String, Value>>(tokens_json)
        .ok()
        .and_then(|tokens| tokens.get(field).cloned())
    {
        Some(Value::Number(count)) => count.as_f64().map_or(0, |n| n as i64).to_string(),
        Some(Value::String(count)) => count,
        _ => "0".to_owned(),
    }
}

pub(super) fn stats_api_key_mask(key: &str) -> String {
    let key = key.trim();
    if key.is_empty() || key == "local-no-key" || key == "***" {
        return String::new();
    }
    let chars = key.chars().collect::<Vec<_>>();
    if chars.len() <= 12 {
        return format!("{}***", chars[0]);
    }
    format!(
        "{}***{}",
        chars[..8].iter().collect::<String>(),
        chars[chars.len() - 4..].iter().collect::<String>()
    )
}

async fn request_details(
    State(state): State<ApiState>,
    principal: Principal,
    Query(query): Query<DetailsQuery>,
) -> Response {
    let limit = query.limit.filter(|n| (1..=100).contains(n)).unwrap_or(50);
    let offset = query.offset.filter(|n| *n >= 0).unwrap_or(0);
    let since = Some(super::period::details_since(query.period.as_deref().unwrap_or_default(), chrono::Local::now())).filter(|since| !since.is_empty());
    let client = match &principal {
        Principal::Master => None,
        Principal::Client(session) => {
            let prefixes = state.repo.get_provider_node_prefix_map();
            match super::client::owned_names(&state, session).and_then(|owned| Ok((owned, prefixes?))) {
                Ok((owned, prefixes)) => Some((super::client::detail_owner(session, &owned), owned, prefixes)),
                Err(error) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, error),
            }
        }
    };
    let result = state
        .repo
        .get_request_details_of(limit, offset, since.as_deref(), client.as_ref().map(|(owner, ..)| owner));
    let (rows, total) = match result {
        Ok(value) => value,
        Err(error) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, error),
    };
    let details = rows.into_iter().map(|mut row| {
        if let Some((_, owned, prefixes)) = &client {
            super::client::hide_operators(&mut row.provider, &mut row.connection_id, prefixes, owned);
            if row.connection_id.is_empty() {
                row.account.clear();
            }
        }
        let mut tokens = serde_json::from_str::<Map<String, Value>>(&row.tokens_json).unwrap_or_default();
        tokens.insert("cached_tokens".into(), json!(cached_tokens(&row.tokens_json)));
        let account = if row.account.is_empty() { if row.connection_id.is_empty() { "Default".to_owned() } else { row.connection_id.clone() } } else { row.account.clone() };
        json!({"id":row.id,"timestamp":row.timestamp,"provider":row.provider,"model":row.model,"connectionId":row.connection_id,"status":row.status,"latency":{"ttft":row.latency_ttft,"total":row.latency_total},"tokens":tokens,"account":account,"cost":row.cost,"unpriced":unpriced(&tokens,row.provider.as_str(),row.model.as_str(),row.cost),"combo":row.combo,"protocol":if row.protocol.is_empty(){"OpenAI-Chat"}else{&row.protocol},"loopWarning":row.loop_warning})
    }).collect::<Vec<_>>();
    // The pages that read this list say why it stays empty.
    let recording = state.repo.request_detail_policy().enabled;
    Json(json!({"details":details,"total":total,"limit":limit,"offset":offset,"recording":recording})).into_response()
}

fn unpriced(tokens: &Map<String, Value>, provider: &str, model: &str, cost: f64) -> bool {
    let count = |name: &str| tokens.get(name).and_then(Value::as_i64).unwrap_or_default();
    busbar_policy::pricing::is_unpriced(provider, model, cost, count("prompt_tokens") + count("completion_tokens"))
}

async fn request_detail(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    match state.repo.get_request_detail_by_id(&id) {
        Ok(Some(raw)) => match serde_json::from_str::<Value>(&raw) {
            Ok(mut detail) => {
                if let Some(tokens) = detail.get_mut("tokens").and_then(Value::as_object_mut) {
                    let cached = cached_tokens(&serde_json::to_string(tokens).unwrap_or_default());
                    tokens.insert("cached_tokens".into(), json!(cached));
                    let tokens = tokens.clone();
                    let text = |name: &str| detail[name].as_str().unwrap_or_default().to_owned();
                    let flag = unpriced(&tokens, &text("provider"), &text("model"), detail["cost"].as_f64().unwrap_or_default());
                    detail["unpriced"] = json!(flag);
                }
                Json(json!({"detail":detail})).into_response()
            }
            Err(_) => api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "stored request detail is unreadable",
            ),
        },
        Ok(None) => api_error(StatusCode::NOT_FOUND, "request detail not found"),
        Err(error) => api_error(StatusCode::INTERNAL_SERVER_ERROR, error),
    }
}

async fn usage_export(State(state): State<ApiState>, Query(query): Query<ExportQuery>) -> Response {
    let format = query
        .format
        .as_deref()
        .unwrap_or("csv")
        .trim()
        .to_lowercase();
    if format != "csv" && format != "json" {
        return api_error(StatusCode::BAD_REQUEST, "format must be csv or json");
    }
    let since = Some(super::period::details_since(query.period.as_deref().unwrap_or_default(), chrono::Local::now())).filter(|since| !since.is_empty());
    let (_, total) = match state.repo.get_request_details_paged(1, 0, since.as_deref()) {
        Ok(result) => result,
        Err(error) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, error),
    };
    let cap = total.min(100_000);
    let truncated = total > cap;
    let repo = state.repo.clone();
    let since = since.unwrap_or_default();
    let csv = format == "csv";
    let stream = async_stream::stream! {
        if csv {
            yield Ok::<bytes::Bytes,std::convert::Infallible>(bytes::Bytes::from_static(b"timestamp,provider,model,connection,status,ttft_ms,total_ms,prompt_tokens,completion_tokens,cost_usd,account,combo,protocol\n"));
        } else {
            yield Ok(bytes::Bytes::from_static(b"["));
        }
        let mut offset = 0_i64;
        let mut first = true;
        while offset < cap {
            let limit = (cap-offset).min(100);
            let Ok((rows,_)) = repo.get_request_details_paged(limit,offset,(!since.is_empty()).then_some(since.as_str())) else { break; };
            if rows.is_empty() { break; }
            offset += rows.len() as i64;
            for row in rows {
                let prompt = export_tokens_field(&row.tokens_json, "prompt_tokens");
                let completion = export_tokens_field(&row.tokens_json, "completion_tokens");
                let payload = if csv {
                    let fields=[row.timestamp,row.provider,row.model,row.connection_id,row.status,row.latency_ttft.to_string(),row.latency_total.to_string(),prompt,completion,format!("{:.6}",row.cost),row.account,row.combo,row.protocol];
                    fields.iter().map(|field|format!("\"{}\"",field.replace('"',"\"\"").replace('\n'," "))).collect::<Vec<_>>().join(",")+"\n"
                } else {
                    let value=json!({"timestamp":row.timestamp,"provider":row.provider,"model":row.model,"connection":row.connection_id,"status":row.status,"ttft_ms":row.latency_ttft,"total_ms":row.latency_total,"prompt_tokens":prompt,"completion_tokens":completion,"cost_usd":row.cost,"account":row.account,"combo":row.combo,"protocol":row.protocol});
                    let prefix=if first {""} else {","}; first=false;
                    format!("{prefix}{value}")
                };
                yield Ok(bytes::Bytes::from(payload));
            }
        }
        if !csv { yield Ok(bytes::Bytes::from_static(b"]")); }
    };
    let date = Utc::now().format("%Y-%m-%d");
    let mut response = Response::new(Body::from_stream(stream));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(if csv {
            "text/csv; charset=utf-8"
        } else {
            "application/json"
        }),
    );
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!(
            "attachment; filename=\"busbar-usage-{date}.{}\"",
            if csv { "csv" } else { "json" }
        ))
        .unwrap_or(HeaderValue::from_static("attachment")),
    );
    if !state.repo.request_detail_policy().enabled {
        response
            .headers_mut()
            .insert("x-request-details", HeaderValue::from_static("off"));
    }
    if truncated {
        response
            .headers_mut()
            .insert("x-export-truncated", HeaderValue::from_static("true"));
    }
    response
}

/// Go `HandleUsageStream`: the current state first, then the full state again on every tracker
/// change, with the connection names resolved from the repo like `GetActiveState`.
async fn usage_stream(State(state): State<ApiState>) -> Response {
    let tracker = state.chat.tracker.clone();
    let repo = state.repo.clone();
    let render = move || {
        let payload = tracker.active_state(Some(&repo));
        format!("data: {}\n\n", serde_json::to_string(&payload).unwrap_or_default())
    };
    // The first read seeds the recent ring (a broadcast), so subscribe after it, like Go.
    let initial = render();
    let mut updates = state.chat.tracker.subscribe();
    let stream = async_stream::stream! {
        yield Ok::<_, std::convert::Infallible>(initial);
        let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + TokioDuration::from_secs(25),TokioDuration::from_secs(25));
        loop {
            tokio::select! {
                update = updates.recv() => match update {
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => yield Ok(render()),
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
                _ = ping.tick() => yield Ok(": ping\n\n".to_string()),
            }
        }
    };
    let mut response = Response::new(Body::from_stream(stream));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("keep-alive"));
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

#[cfg(test)]
mod pool_tests {
    use super::export_tokens_field;

    // The token counts are read out of the stored usage JSON, and an unreadable blob degrades to 0
    // rather than failing the whole export.
    // go: internal/handlers/usage_export_test.go::TestExportTokensField
    #[test]
    fn export_tokens_field_reads_counts_and_degrades_to_zero() {
        for (name, input, field, want) in [
            ("float count", r#"{"prompt_tokens":1234}"#, "prompt_tokens", "1234"),
            ("string count", r#"{"prompt_tokens":"77"}"#, "prompt_tokens", "77"),
            ("missing field", r#"{"completion_tokens":5}"#, "prompt_tokens", "0"),
            ("empty json", "", "prompt_tokens", "0"),
            ("not json", "nope", "prompt_tokens", "0"),
            ("null value", r#"{"prompt_tokens":null}"#, "prompt_tokens", "0"),
        ] {
            assert_eq!(export_tokens_field(input, field), want, "{name}: export_tokens_field({input:?}, {field:?})");
        }
    }
}
