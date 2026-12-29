//! Busbar's log pages: activity log, request errors, text log, request log, timeline and proxy log
//! (`src/app/api/usage/*`), in its response shapes. Dashboard only; see `require_dashboard_auth`.

use std::collections::{BTreeMap, HashMap};

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{Path, Query, Request, State},
    http::{Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{DateTime, Local, SecondsFormat, Utc};
use busbar_chat::usage_log::mask_api_key;
use busbar_db::repo::ApiKey;
use busbar_db::usage::{LogCandidate, NewActivity, RequestLogFilter, RequestLogRow, request_errors_since};
use busbar_executor::proxy_log::{clear_proxy_logs, proxy_logs};
use busbar_policy::pricing::{TokenCounts, estimate_cost, is_unpriced};
use serde_json::{Map, Value, json};

use super::api_keys::ClientKeyIndex;
use super::history::PeriodQuery;
use crate::ApiState;
use crate::media::error_json::json_error;

const LOG_LINES: i64 = 200;
const MAX_DETAIL_BYTES: usize = 8 * 1024 * 1024;
const PAYLOAD_KEYS: [&str; 4] = ["request", "providerRequest", "providerResponse", "response"];

pub(super) fn dashboard_routes() -> Router<ApiState> {
    Router::new()
        .route("/api/usage/activity", get(activity).delete(clear_activity))
        .route("/api/usage/errors", get(errors))
        .route("/api/usage/history", get(history))
        .route("/api/usage/logs", get(text_logs))
        .route("/api/usage/request-logs", get(text_logs))
        .route("/api/usage/request-log", get(request_log).post(set_request_log).delete(clear_request_log))
        .route("/api/usage/request-log/{id}", get(request_log_detail))
        .route("/api/usage/request-timeline", get(timeline))
        .route("/api/usage/proxy-logs", get(proxy_log).delete(clear_proxy_log))
}

fn failed(message: &str, error: impl std::fmt::Display) -> Response {
    tracing::warn!(%error, "{message}");
    json_error(StatusCode::INTERNAL_SERVER_ERROR, message)
}

/// A query number as JavaScript's `Number(x) || fallback` reads it.
fn number(query: &HashMap<String, String>, name: &str) -> Option<i64> {
    query.get(name).and_then(|value| value.parse().ok()).filter(|value| *value != 0)
}

fn text<'a>(query: &'a HashMap<String, String>, name: &str) -> &'a str {
    query.get(name).map_or("", String::as_str)
}

async fn activity(State(state): State<ApiState>, Query(query): Query<HashMap<String, String>>) -> Response {
    let limit = number(&query, "limit").unwrap_or(200).clamp(1, 1000);
    let before = query.get("beforeId").and_then(|value| value.parse().ok());
    match state.repo.list_activity(limit, before, text(&query, "type")) {
        Ok((events, more)) => Json(json!({"events": events, "hasMore": more})).into_response(),
        Err(error) => failed("Failed to fetch activity", error),
    }
}

async fn clear_activity(State(state): State<ApiState>) -> Response {
    match state.repo.clear_activity() {
        Ok(()) => Json(json!({"success": true})).into_response(),
        Err(error) => failed("Failed to clear activity", error),
    }
}

async fn errors(Query(query): Query<HashMap<String, String>>) -> Response {
    let since = number(&query, "since").unwrap_or(0);
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"events": request_errors_since(since), "now": Utc::now().timestamp_millis()})),
    )
        .into_response()
}

async fn history(State(state): State<ApiState>, principal: busbar_auth::client_routes::Principal) -> Response {
    let query = PeriodQuery { period: Some("all".into()), views: None };
    super::stats::usage_stats(State(state), principal, Query(query)).await
}

async fn text_logs(State(state): State<ApiState>) -> Response {
    let rows = match state.repo.recent_usage_rows(LOG_LINES) {
        Ok(rows) => rows,
        Err(error) => return failed("Failed to fetch logs", error),
    };
    let accounts: HashMap<String, String> = state
        .repo
        .get_provider_connections("", false)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|c| c.name.or(c.email).map(|name| (c.id, name)))
        .collect();
    let lines: Vec<String> = rows
        .into_iter()
        .map(|row| {
            let time = DateTime::parse_from_rfc3339(&row.timestamp).map_or_else(
                |_| row.timestamp.clone(),
                |time| time.with_timezone(&Local).format("%d-%m-%Y %H:%M:%S").to_string(),
            );
            let connection = row.connection_id.unwrap_or_default();
            let account = accounts.get(&connection).cloned().unwrap_or_else(|| {
                if connection.is_empty() { "-".into() } else { connection.chars().take(8).collect() }
            });
            let count = |n: Option<i64>| n.map_or_else(|| "-".into(), |n| n.to_string());
            let dash = |s: Option<String>| s.filter(|s| !s.is_empty()).unwrap_or_else(|| "-".into());
            format!(
                "{time} | {} | {} | {account} | {} | {} | {}",
                dash(row.model),
                dash(row.provider).to_uppercase(),
                count(row.prompt_tokens),
                count(row.completion_tokens),
                dash(row.status),
            )
        })
        .collect();
    Json(lines).into_response()
}

async fn proxy_log(Query(query): Query<HashMap<String, String>>) -> Response {
    let limit = number(&query, "limit").and_then(|n| usize::try_from(n).ok()).unwrap_or(500);
    let since = number(&query, "sinceId").and_then(|n| u64::try_from(n).ok()).unwrap_or(0);
    let (logs, total) = proxy_logs(limit, since);
    Json(json!({"logs": logs, "total": total})).into_response()
}

async fn clear_proxy_log() -> Response {
    clear_proxy_logs();
    Json(json!({"success": true})).into_response()
}

fn observability(state: &ApiState) -> busbar_core::Result<Value> {
    let policy = state.repo.request_detail_policy();
    let mut out = json!({
        "enabled": policy.enabled,
        "maxRecords": state.repo.request_detail_row_cap(100_000),
        // 0: this database stores payloads uncut.
        "maxJsonKB": policy.max_json_bytes.map_or(0, |bytes| bytes / 1024),
        "total": state.repo.count_request_details()?,
    });
    if std::env::var_os("ENABLE_REQUEST_LOGS").is_some() {
        out["lockedByEnv"] = json!(true);
    }
    Ok(out)
}

/// Raw Claude usage (`input_tokens` without the cached part) as cache-inclusive prompt tokens.
fn canonical_tokens(tokens: &Value) -> Value {
    let get = |name: &str| tokens.get(name).and_then(Value::as_i64).unwrap_or(0);
    if tokens.get("prompt_tokens").is_some() || tokens.get("input_tokens").is_none() {
        return tokens.clone();
    }
    let (read, created) = (get("cache_read_input_tokens"), get("cache_creation_input_tokens"));
    json!({
        "prompt_tokens": get("input_tokens") + read + created,
        "completion_tokens": get("output_tokens"),
        "cached_tokens": read,
        "cache_creation_input_tokens": created,
        "reasoning_tokens": get("reasoning_tokens"),
    })
}

fn counts(tokens: &Value) -> TokenCounts {
    let get = |name: &str| tokens.get(name).and_then(Value::as_i64).unwrap_or(0);
    TokenCounts {
        prompt_tokens: get("prompt_tokens"),
        completion_tokens: get("completion_tokens"),
        cached_tokens: get("cached_tokens"),
        cache_creation_tokens: get("cache_creation_input_tokens"),
        reasoning_tokens: get("reasoning_tokens"),
        ..TokenCounts::default()
    }
}

fn millis(timestamp: &str) -> i64 {
    DateTime::parse_from_rfc3339(timestamp).map_or(0, |time| time.timestamp_millis())
}

/// The caller keys by id, under the name the owner gave each (else its masked form).
fn key_names(api_keys: &[ApiKey]) -> BTreeMap<String, String> {
    api_keys
        .iter()
        .map(|key| {
            let name = key.name.as_deref().map(str::trim).filter(|name| !name.is_empty());
            let name = name.map(str::to_owned).unwrap_or_else(|| {
                key.key_display.clone().unwrap_or_else(|| mask_api_key(&key.key))
            });
            (key.id.clone(), name)
        })
        .collect()
}

fn key_choices(names: &BTreeMap<String, String>) -> Vec<Value> {
    let mut choices: Vec<(&String, &String)> = names.iter().collect();
    choices.sort_by_key(|(_, name)| name.to_lowercase());
    choices.into_iter().map(|(id, name)| json!({"id": id, "name": name})).collect()
}

fn key_name<'a>(names: &'a BTreeMap<String, String>, id: &str) -> &'a str {
    match names.get(id) {
        Some(name) => name,
        None if id.is_empty() => "",
        None => "Deleted key",
    }
}

/// One char per char, so a position in the folded text is a position in the original.
fn fold(text: &str) -> String {
    text.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
}

/// Whether `word` is in `name` allowing a small typo or skipped letters. Both are folded.
/// Digits are never guessed: `gpt4` must not find `gpt-5`.
fn fuzzy(name: &str, word: &str) -> bool {
    if name.contains(word) {
        return true;
    }
    let word: Vec<char> = word.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let len = word.len();
    let mut digits = name.iter().filter(|c| c.is_ascii_digit());
    if len < 3 || !word.iter().filter(|c| c.is_ascii_digit()).all(|d| digits.any(|n| n == d)) {
        return false;
    }
    // Skipped letters: in order from the start of a part of the name, without spreading far.
    let skipped = (0..name.len())
        .filter(|&at| name[at] == word[0] && (at == 0 || !name[at - 1].is_alphanumeric()))
        .any(|at| {
            let mut rest = name[at..].iter().take(len * 2);
            word.iter().all(|w| rest.any(|n| n == w))
        });
    if skipped || len < 4 {
        return skipped;
    }
    // Typos: edit distance (swaps count once) of `word` to the closest substring of `name`.
    let budget = if len < 8 { 1 } else { 2 };
    let mut before: Vec<usize> = vec![0; len + 1];
    let mut previous: Vec<usize> = (0..=len).collect();
    let mut current = vec![0; len + 1];
    for (i, &n) in name.iter().enumerate() {
        current[0] = 0;
        for j in 1..=len {
            let mut cost = (previous[j - 1] + usize::from(word[j - 1] != n))
                .min(previous[j] + 1)
                .min(current[j - 1] + 1);
            if i > 0 && j > 1 && word[j - 1] == name[i - 1] && word[j - 2] == n {
                cost = cost.min(before[j - 2] + 1);
            }
            current[j] = cost;
        }
        if current[len] <= budget {
            return true;
        }
        std::mem::swap(&mut before, &mut previous);
        std::mem::swap(&mut previous, &mut current);
    }
    false
}

/// Every message and reply string of a stored payload.
fn texts<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => out.push(text),
        Value::Array(items) => items.iter().for_each(|item| texts(item, out)),
        Value::Object(map) => map
            .iter()
            .filter(|(name, _)| !matches!(name.as_str(), "role" | "type"))
            .for_each(|(_, item)| texts(item, out)),
        _ => {}
    }
}

fn snippet(text: &str, at: usize) -> String {
    let start = at.saturating_sub(30);
    let cut: String = text.chars().skip(start).take(120).collect();
    let cut = cut.split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 { format!("...{cut}") } else { cut }
}

/// Every word must be found: fuzzily in a name, or as written in the id, messages or reply.
fn search_log(words: &[String], names: &BTreeMap<String, String>, row: &LogCandidate<'_>) -> Option<String> {
    let member = |name: &str| row.data[name].as_str().unwrap_or_default();
    let short: Vec<String> = [
        row.provider,
        row.model,
        member("requestedModel"),
        member("combo"),
        member("account"),
        member("connName"),
        row.data["apiKeyId"].as_str().map_or("", |id| key_name(names, id)),
    ]
    .into_iter()
    .filter(|field| !field.is_empty())
    .map(fold)
    .collect();
    let id = fold(row.id);
    let mut body = Vec::new();
    texts(&row.data["request"], &mut body);
    // A non-stream reply is stored as the upstream's whole JSON body: only its message is text.
    let response = &row.data["response"];
    let whole: Option<Value> = response["content"].as_str().filter(|c| c.starts_with('{')).and_then(|c| serde_json::from_str(c).ok());
    match &whole {
        Some(reply) if reply["choices"].is_array() => {
            reply["choices"].as_array().into_iter().flatten().for_each(|c| texts(&c["message"], &mut body));
            texts(&response["error"], &mut body);
        }
        Some(reply) if reply["content"].is_array() => {
            texts(&reply["content"], &mut body);
            texts(&response["error"], &mut body);
        }
        _ => texts(response, &mut body),
    }
    let mut folded = None;
    let mut found = String::new();
    for word in words {
        if id.contains(word.as_str()) || short.iter().any(|field| fuzzy(field, word)) {
            continue;
        }
        let folded = folded.get_or_insert_with(|| body.iter().map(|text| fold(text)).collect::<Vec<_>>());
        let (index, at) = folded.iter().enumerate().find_map(|(i, text)| Some((i, text.find(word.as_str())?)))?;
        if found.is_empty() {
            found = snippet(body[index], folded[index][..at].chars().count());
        }
    }
    Some(found)
}

/// The last user message's text, else the request's first descriptive member.
fn preview(request: &Value) -> String {
    let cut = |text: &str| text.chars().take(120).collect::<String>();
    for message in request["messages"].as_array().into_iter().flatten().rev() {
        if message["role"] != "user" {
            continue;
        }
        let text = match &message["content"] {
            Value::String(text) => text.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|part| part.as_str().or_else(|| part["text"].as_str()))
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" "),
            _ => String::new(),
        };
        if !text.is_empty() {
            return cut(&text);
        }
    }
    for name in ["state", "prompt", "input", "query", "url", "file"] {
        match &request[name] {
            Value::Null => {}
            Value::String(text) if text.is_empty() => {}
            Value::String(text) => return cut(text),
            other => return cut(&other.to_string()),
        }
    }
    String::new()
}

fn list_item(row: RequestLogRow, names: &BTreeMap<String, String>) -> Value {
    let detail = &row.detail;
    // `null`: stored before the caller was; `""`: made without a key.
    let key = detail["apiKeyId"].as_str().map(|id| key_name(names, id));
    let number = |value: &Value| value.as_f64().unwrap_or(0.0);
    let total = number(&detail["latency"]["total"]);
    let ttft = number(&detail["latency"]["ttft"]);
    let tokens = canonical_tokens(&detail["tokens"]);
    let counts = counts(&tokens);
    let provider = row.provider.as_deref().unwrap_or_default();
    let model = row.model.as_deref().unwrap_or_default();
    let cost = detail["mediaCost"]
        .as_f64()
        .or_else(|| detail["cost"].as_f64())
        .filter(|cost| *cost > 0.0)
        .unwrap_or_else(|| estimate_cost(provider, model, &counts));
    let request = &detail["request"];
    let preview = preview(request);
    let truncated_bare = request["_truncated"] == true && preview.is_empty() && request.get("messages").is_none();
    json!({
        "id": row.id,
        "ts": millis(&row.timestamp),
        "provider": row.provider,
        "model": row.model,
        "connectionId": row.connection_id,
        "status": row.status.unwrap_or_default(),
        "durationMs": total as i64,
        "ttftMs": (ttft > 0.0 && ttft < total).then_some(ttft as i64),
        "promptTokens": counts.prompt_tokens,
        "completionTokens": counts.completion_tokens,
        "cachedTokens": counts.cached_tokens,
        "cost": cost,
        "unpriced": is_unpriced(provider, model, cost, counts.prompt_tokens + counts.completion_tokens),
        "preview": preview,
        "hasPayload": !request.is_null() && !truncated_bare,
        "keyName": key,
        "snippet": row.snippet,
    })
}

async fn request_log(State(state): State<ApiState>, Query(query): Query<HashMap<String, String>>) -> Response {
    super::blocking(move || request_log_response(&state, &query)).await
}

fn request_log_response(state: &ApiState, query: &HashMap<String, String>) -> Response {
    let page = number(query, "page").unwrap_or(1).max(1);
    let size = number(query, "pageSize").unwrap_or(50).clamp(1, 100);
    let filter = RequestLogFilter {
        provider: text(query, "provider").into(),
        model: text(query, "model").into(),
        status: text(query, "status").into(),
        api_key: text(query, "apiKey").into(),
        min_ms: number(query, "minMs").unwrap_or(0).max(0),
        slowest: text(query, "sort") == "slowest",
    };
    let names = match state.repo.get_api_keys() {
        Ok(keys) => key_names(&keys),
        Err(error) => return failed("Failed to fetch request log", error),
    };
    let words: Vec<String> = text(query, "q").split_whitespace().map(fold).collect();
    let mut search = |row: &LogCandidate<'_>| search_log(&words, &names, row);
    let search = (!words.is_empty()).then_some(&mut search as &mut busbar_db::usage::LogSearch<'_>);
    let result = state.repo.request_log_rows(&filter, search, page, size).and_then(|(rows, total)| {
        Ok((rows, total, observability(state)?, state.repo.request_log_providers()?))
    });
    match result {
        Ok((rows, total, observability, providers)) => Json(json!({
            "items": rows.into_iter().map(|row| list_item(row, &names)).collect::<Vec<_>>(),
            "pagination": {"page": page, "pageSize": size, "totalItems": total, "totalPages": (total + size - 1) / size},
            "observability": observability,
            "providers": providers,
            "apiKeys": key_choices(&names),
        }))
        .into_response(),
        Err(error) => failed("Failed to fetch request log", error),
    }
}

async fn set_request_log(State(state): State<ApiState>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    if body.get("enabled").is_some() && std::env::var_os("ENABLE_REQUEST_LOGS").is_some() {
        return json_error(StatusCode::CONFLICT, "Controlled by ENABLE_REQUEST_LOGS env");
    }
    let clamp = |name: &str, low: f64, high: f64| {
        let value = &body[name];
        value
            .as_f64()
            .or_else(|| value.as_str().filter(|s| !s.is_empty()).and_then(|s| s.parse().ok()))
            .filter(|value: &f64| value.is_finite())
            .map(|value| value.round().clamp(low, high) as i64)
    };
    let mut updates = Map::new();
    if let Some(enabled) = body["enabled"].as_bool() {
        updates.insert("enableObservability".into(), enabled.into());
        // The mode of the Settings page would keep them off.
        if enabled && state.repo.get_settings_raw().is_ok_and(|raw| raw.get("observabilityMode").is_some_and(|mode| mode == "off")) {
            updates.insert("observabilityMode".into(), "full".into());
        }
    }
    if let Some(kb) = clamp("maxJsonKB", 4.0, 1024.0) {
        updates.insert("observabilityMaxJsonSize".into(), kb.into());
    }
    if let Some(records) = clamp("maxRecords", 50.0, 5000.0) {
        updates.insert("observabilityMaxRecords".into(), records.into());
    }
    if !updates.is_empty() {
        if let Err(error) = state.repo.update_settings_raw(&updates) {
            return failed("Failed to update request logging", error);
        }
        let what = match updates.get("enableObservability").and_then(Value::as_bool) {
            Some(true) if updates.keys().all(|key| key != "observabilityMaxJsonSize" && key != "observabilityMaxRecords") => "enabled",
            Some(false) if updates.len() == 1 => "disabled",
            _ => "limits changed",
        };
        record(&state, "settings.updated", format!("Request logging {what}"), Some("observability".into()), None);
    }
    match observability(&state) {
        Ok(out) => Json(out).into_response(),
        Err(error) => failed("Failed to update request logging", error),
    }
}

async fn clear_request_log(State(state): State<ApiState>) -> Response {
    match state.repo.clear_request_details() {
        Ok(deleted) => Json(json!({"success": true, "deleted": deleted})).into_response(),
        Err(error) => failed("Failed to clear request log", error),
    }
}

/// Replaces the largest payloads by a preview until the answer fits.
fn cap_detail(detail: &mut Value) {
    let size = |value: &Value| value.to_string().len();
    let mut total = size(detail);
    while total > MAX_DETAIL_BYTES {
        let Some((key, bytes)) = PAYLOAD_KEYS
            .iter()
            .filter(|key| detail.get(**key).is_some_and(|field| field["_truncated"] != true))
            .map(|key| (*key, size(&detail[*key])))
            .max_by_key(|(_, bytes)| *bytes)
        else {
            break;
        };
        let preview: String = detail[key].to_string().chars().take(200).collect();
        detail[key] = json!({"_truncated": true, "_originalSize": bytes, "_preview": preview});
        total = size(detail);
    }
}

async fn request_log_detail(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    let raw = match state.repo.get_request_detail_by_id(&id) {
        Ok(Some(raw)) => raw,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "Not found"),
        Err(error) => return failed("Failed to fetch request detail", error),
    };
    let mut detail: Value = match serde_json::from_str::<Value>(&raw) {
        Ok(detail @ Value::Object(_)) => detail,
        Ok(_) | Err(_) => return json_error(StatusCode::NOT_FOUND, "Not found"),
    };
    let tokens = canonical_tokens(&detail["tokens"]);
    if detail["cost"].as_f64().is_none() {
        let media = detail["response"]["usage"]["search_cost_usd"]
            .as_f64()
            .or_else(|| detail["response"]["usage"]["fetch_cost_usd"].as_f64());
        let cost = media.unwrap_or_else(|| {
            estimate_cost(
                detail["provider"].as_str().unwrap_or_default(),
                detail["model"].as_str().unwrap_or_default(),
                &counts(&tokens),
            )
        });
        detail["cost"] = json!(cost);
    }
    let used = counts(&tokens);
    detail["unpriced"] = json!(is_unpriced(
        detail["provider"].as_str().unwrap_or_default(),
        detail["model"].as_str().unwrap_or_default(),
        detail["cost"].as_f64().unwrap_or_default(),
        used.prompt_tokens + used.completion_tokens,
    ));
    detail["tokens"] = if tokens.is_null() { json!({}) } else { tokens };
    cap_detail(&mut detail);
    Json(json!({"detail": detail})).into_response()
}

fn status_kind(status: &str) -> &str {
    let lower = status.to_ascii_lowercase();
    let code = |first: &[u8]| lower.len() == 3 && first.contains(&lower.as_bytes()[0]) && lower.bytes().all(|b| b.is_ascii_digit());
    if matches!(lower.as_str(), "ok" | "success" | "completed") || code(b"23") {
        "ok"
    } else if matches!(lower.as_str(), "error" | "failed" | "failure") || code(b"45") {
        "error"
    } else if status.is_empty() {
        "unknown"
    } else {
        status
    }
}

async fn timeline(State(state): State<ApiState>, Query(query): Query<HashMap<String, String>>) -> Response {
    super::blocking(move || timeline_response(&state, &query)).await
}

fn timeline_response(state: &ApiState, query: &HashMap<String, String>) -> Response {
    let now = Utc::now().timestamp_millis();
    let since = number(query, "sinceMs").filter(|since| *since > 0).unwrap_or(now - 3_600_000);
    let limit = query.get("limit").and_then(|v| v.parse::<i64>().ok()).unwrap_or(1000).clamp(1, 2000);
    let iso = |ms: i64| {
        DateTime::<Utc>::from_timestamp_millis(ms)
            .unwrap_or_default()
            .to_rfc3339_opts(SecondsFormat::Millis, true)
    };
    let api_key = text(query, "apiKey");
    let min_ms = number(query, "minMs").unwrap_or(0).max(0);
    let filtered = !api_key.is_empty() || min_ms > 0;
    let rows = state.repo.timeline_rows(&iso(since), limit, api_key, min_ms);
    // The activity log has neither caller nor duration, so filtered failures come from the
    // stored details instead.
    let result = rows.and_then(|rows| {
        let errors = if filtered { Vec::new() } else { state.repo.timeline_errors(since)? };
        let failures = if filtered {
            state.repo.timeline_failed(&iso(since), api_key, min_ms)?
        } else {
            Vec::new()
        };
        Ok((rows, errors, failures, state.repo.timeline_details(&iso(since - 10_000))?, state.repo.get_api_keys()?))
    });
    let (rows, errors, failures, details, api_keys) = match result {
        Ok(result) => result,
        Err(error) => return failed("Failed to fetch timeline", error),
    };
    let names = key_names(&api_keys);
    let index = ClientKeyIndex::new(api_keys);
    // Read after the ledger: a request leaves this set before its row is written.
    let running: Vec<Value> = state
        .chat
        .tracker
        .running()
        .into_iter()
        .filter(|r| match api_key {
            "" => true,
            "none" => r.api_key_id.is_empty(),
            id => r.api_key_id == id,
        })
        .map(|r| {
            json!({
                "id": format!("r{}", r.id),
                "ts": r.started_ms,
                "durationMs": (now - r.started_ms).max(0),
                "ttftMs": null,
                "status": "running",
                "detailId": null,
                "provider": r.provider,
                "model": r.model,
                "connectionId": r.connection_id,
                "keyName": key_name(&names, &r.api_key_id),
                "promptTokens": 0,
                "completionTokens": 0,
            })
        })
        .collect();
    // `(provider, model)` to the detail records' end times, so each bar finds its own record.
    let mut records: HashMap<(&str, &str), Vec<(i64, &str)>> = HashMap::new();
    for (id, timestamp, provider, model) in &details {
        records.entry((provider, model)).or_default().push((millis(timestamp), id));
    }
    let link = |provider: &str, model: &str, end: i64| {
        records
            .get(&(provider, model))
            .filter(|_| !model.is_empty())?
            .iter()
            .filter(|(at, _)| (at - end).abs() <= 15_000)
            .min_by_key(|(at, _)| (at - end).abs())
            .map(|(_, id)| (*id).to_owned())
    };
    let mut out = Vec::with_capacity(rows.len() + errors.len());
    for row in rows {
        // The row's timestamp is when the request ended.
        let end = millis(&row.timestamp);
        if end == 0 {
            continue;
        }
        let duration = row.ms.max(0.0);
        let status = row.status.unwrap_or_default();
        let key = if row.api_key_id.is_empty() && !row.client_key.is_empty() {
            index.name_of(&row.client_key).unwrap_or(&row.client_key)
        } else {
            key_name(&names, &row.api_key_id)
        };
        out.push(json!({
            "id": format!("u{}", row.id),
            "ts": end - duration as i64,
            "durationMs": duration as i64,
            "ttftMs": (row.ttft > 0.0 && row.ttft < duration).then_some(row.ttft as i64),
            "status": status_kind(&status),
            "detailId": link(row.provider.as_deref().unwrap_or_default(), row.model.as_deref().unwrap_or_default(), end),
            "provider": row.provider.filter(|p| !p.is_empty()),
            "model": row.model.filter(|m| !m.is_empty()),
            "connectionId": row.connection_id.filter(|c| !c.is_empty()),
            "keyName": key,
            "promptTokens": row.prompt_tokens,
            "completionTokens": row.completion_tokens,
        }));
    }
    for (id, ts, meta) in errors {
        let name = |key: &str| meta[key].as_str().filter(|s| !s.is_empty());
        out.push(json!({
            "id": format!("e{id}"),
            "ts": ts,
            "durationMs": 0,
            "ttftMs": null,
            "status": "error",
            "detailId": link(name("provider").unwrap_or_default(), name("model").unwrap_or_default(), ts),
            "provider": name("provider"),
            "model": name("model"),
            "connectionId": null,
            "promptTokens": 0,
            "completionTokens": 0,
        }));
    }
    for (id, timestamp, provider, model, ms) in failures {
        out.push(json!({
            "id": format!("f{id}"),
            "ts": millis(&timestamp) - ms,
            "durationMs": ms,
            "ttftMs": null,
            "status": "error",
            "detailId": id,
            "provider": provider,
            "model": model,
            "connectionId": null,
            "promptTokens": 0,
            "completionTokens": 0,
        }));
    }
    Json(json!({"rows": out, "running": running, "apiKeys": key_choices(&names), "now": now})).into_response()
}

fn record(state: &ApiState, kind: &'static str, summary: String, target: Option<String>, meta: Option<Value>) {
    let event = NewActivity { kind, actor: "master".into(), target, summary, meta };
    if let Err(error) = state.repo.insert_activity(&event) {
        tracing::warn!(%error, "activity write failed");
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Resource {
    Key,
    Combo,
    Connection,
    Pool,
    Settings,
}

/// The dashboard change a request makes, and the id it names.
fn change(method: &Method, path: &str) -> Option<(Resource, String)> {
    let mut parts = path.strip_prefix("/api/")?.split('/');
    let resource = match parts.next()? {
        "keys" => Resource::Key,
        "combos" => Resource::Combo,
        "connections" | "providers" => Resource::Connection,
        "proxy-pools" => Resource::Pool,
        "settings" => Resource::Settings,
        _ => return None,
    };
    let id = parts.next().unwrap_or_default();
    if parts.next().is_some() {
        return None;
    }
    let wanted = match resource {
        Resource::Settings => id.is_empty() && matches!(*method, Method::PUT | Method::PATCH),
        // `POST /api/providers` creates nothing: connections are made under `/api/connections`.
        _ => {
            (id.is_empty() && *method == Method::POST && !path.starts_with("/api/providers"))
                || (!id.is_empty() && matches!(*method, Method::PUT | Method::PATCH | Method::DELETE))
        }
    };
    wanted.then(|| (resource, id.to_owned()))
}

/// The stored name of a resource, and a connection's provider.
fn stored_name(state: &ApiState, resource: Resource, id: &str) -> (Option<String>, String) {
    let repo = &state.repo;
    match resource {
        Resource::Key => (repo.get_api_key_by_id(id).ok().flatten().and_then(|k| k.name), String::new()),
        Resource::Combo => (repo.get_combo_by_id(id).ok().flatten().map(|c| c.name), String::new()),
        Resource::Connection => repo
            .get_provider_connection_by_id(id)
            .ok()
            .flatten()
            .map_or((None, String::new()), |c| (c.name.or(c.email), c.provider)),
        Resource::Pool => (repo.get_proxy_pool(id).ok().flatten().map(|p| p.name), String::new()),
        Resource::Settings => (None, String::new()),
    }
}

fn activity_of(
    method: &Method,
    resource: Resource,
    name: &str,
    provider: &str,
    fields: &[String],
) -> (&'static str, String, Option<String>, Option<Value>) {
    let verb = if *method == Method::POST { 0 } else if *method == Method::DELETE { 2 } else { 1 };
    if resource == Resource::Settings {
        let names = fields.join(", ");
        let summary = format!("Updated settings: {}", if names.is_empty() { "none" } else { &names });
        return ("settings.updated", summary, (!names.is_empty()).then_some(names), Some(json!({"keys": fields})));
    }
    let (kinds, noun, suffix) = match resource {
        Resource::Key => (["key.created", "key.updated", "key.deleted"], "API key", String::new()),
        Resource::Combo => (["combo.created", "combo.updated", "combo.deleted"], "combo", String::new()),
        Resource::Pool => (["proxy-pool.created", "proxy-pool.updated", "proxy-pool.deleted"], "proxy pool", String::new()),
        _ => (["provider.added", "provider.updated", "provider.removed"], "provider connection", format!(" ({provider})")),
    };
    let action = match (resource, verb) {
        (Resource::Connection, 0) => "Added",
        (Resource::Connection, 2) => "Removed",
        (_, 0) => "Created",
        (_, 2) => "Deleted",
        _ => "Updated",
    };
    let target = if resource == Resource::Connection {
        format!("{provider} / {name}")
    } else {
        name.to_owned()
    };
    let meta = (verb == 1).then(|| json!({"fields": fields}));
    (kinds[verb], format!("{action} {noun} \"{name}\"{suffix}"), Some(target), meta)
}

/// Writes Busbar's activity row for each successful change to keys, combos, connections, proxy
/// pools and settings. Mounted on the dashboard routes, inside authentication.
pub async fn record_changes(State(state): State<ApiState>, request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let Some((resource, id)) = change(&method, request.uri().path()) else {
        return next.run(request).await;
    };
    let (parts, body) = request.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, 2 * 1024 * 1024).await else {
        return json_error(StatusCode::BAD_REQUEST, "failed to read body");
    };
    let body: Map<String, Value> = serde_json::from_slice(&bytes).unwrap_or_default();
    // A deleted row has no name left to read afterwards.
    let before = (method == Method::DELETE).then(|| stored_name(&state, resource, &id));
    let response = next.run(Request::from_parts(parts, Body::from(bytes))).await;
    if !response.status().is_success() {
        return response;
    }
    let (name, mut provider) = before.unwrap_or_else(|| stored_name(&state, resource, &id));
    if provider.is_empty() {
        provider = body.get("provider").and_then(Value::as_str).unwrap_or_default().to_owned();
    }
    let name = name
        .or_else(|| body.get("name").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or(id);
    let mut fields: Vec<String> = body.keys().cloned().collect();
    fields.sort();
    let (kind, summary, target, meta) = activity_of(&method, resource, &name, &provider, &fields);
    record(&state, kind, summary, target, meta);
    response
}
