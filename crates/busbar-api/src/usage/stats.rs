//! `GET /api/usage/stats` (Go `handlers/usage_stats*.go`): the usage totals and
//! breakdowns the dashboard Overview draws.
//!
//! Daily windows fold `usageDaily` rollups; sub-day windows are served from the
//! raw-history window cache (see [`super::window_cache`]).

use std::collections::{BTreeMap, HashMap, HashSet};

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{Duration, Local, SecondsFormat, Utc};
use busbar_auth::client_routes::Principal;
use busbar_db::{repo::Repo, usage::FailedCalls};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    history::{PeriodQuery, api_error, stats_api_key_mask},
    period::{UsagePeriod, resolve_usage_period},
    window_cache::{RawAggregate, raw_windows, resolve_tokens_counts},
};
use crate::ApiState;

fn is_zero(n: &i64) -> bool {
    *n == 0
}

/// A provider bucket; `lastUsed` stays empty for a daily window (a rollup row is
/// keyed by date and carries no time of day).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProviderUsageItem {
    pub requests: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub errors: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cost: f64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_used: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelUsageItem {
    pub requests: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cost: f64,
    /// Tokens at no cost because nothing prices the model, not because it is free.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unpriced: bool,
    pub raw_model: String,
    pub provider: String,
    pub last_used: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_tps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_speed: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AccountUsageItem {
    pub requests: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cost: f64,
    pub raw_model: String,
    pub provider: String,
    pub connection_id: String,
    pub account_name: String,
    pub last_used: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ApiKeyUsageItem {
    pub requests: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cost: f64,
    pub raw_model: String,
    pub provider: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_key_masked: String,
    pub key_name: String,
    pub api_key_key: String,
    pub last_used: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EndpointUsageItem {
    pub requests: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cost: f64,
    pub endpoint: String,
    pub raw_model: String,
    pub provider: String,
    pub last_used: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UsageStatsResponse {
    pub total_requests: i64,
    pub total_errors: i64,
    pub success_rate: Option<f64>,
    pub total_prompt_tokens: i64,
    pub total_completion_tokens: i64,
    pub total_cached_tokens: i64,
    pub total_cost: f64,
    pub by_provider: BTreeMap<String, ProviderUsageItem>,
    pub by_model: BTreeMap<String, ModelUsageItem>,
    pub by_account: BTreeMap<String, AccountUsageItem>,
    pub by_api_key: BTreeMap<String, ApiKeyUsageItem>,
    pub by_endpoint: BTreeMap<String, EndpointUsageItem>,
    pub active_requests: Vec<Value>,
    pub recent_requests: Vec<Value>,
    pub error_provider: String,
    pub pending: Value,
}

/// The breakdowns a caller wants built. `byProvider` is always built because the
/// totals are summed from it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UsageStatsViews {
    pub provider: bool,
    pub model: bool,
    pub account: bool,
    pub api_key: bool,
    pub endpoint: bool,
}

/// The default: no `?views=` means everything.
pub const ALL_USAGE_STATS_VIEWS: UsageStatsViews = UsageStatsViews {
    provider: true,
    model: true,
    account: true,
    api_key: true,
    endpoint: true,
};

/// Reads the comma-separated `?views=` list. Unknown names are ignored rather
/// than rejected: the endpoint is a display feed.
pub fn parse_usage_stats_views(raw: &str) -> UsageStatsViews {
    if raw.trim().is_empty() {
        return ALL_USAGE_STATS_VIEWS;
    }
    let mut views = UsageStatsViews {
        provider: true,
        model: false,
        account: false,
        api_key: false,
        endpoint: false,
    };
    for name in raw.split(',') {
        match name.trim() {
            // Totals only, which is what the five-second poll asks for.
            "none" => {
                return UsageStatsViews {
                    provider: true,
                    model: false,
                    account: false,
                    api_key: false,
                    endpoint: false,
                };
            }
            "model" => views.model = true,
            "account" => views.account = true,
            "apiKey" => views.api_key = true,
            "endpoint" => views.endpoint = true,
            _ => {}
        }
    }
    views
}

/// The three display-name maps: connection id to account name, provider node id
/// to its dashboard name, and every stored API-key form to the key's name.
#[derive(Default)]
pub struct UsageNames {
    pub connections: HashMap<String, String>,
    pub nodes: HashMap<String, String>,
    pub keys: HashMap<String, String>,
}

pub fn load_usage_stats_names(repo: &Repo) -> UsageNames {
    let mut names = UsageNames::default();
    if let Ok(connections) = repo.get_provider_connections("", true) {
        for connection in connections {
            let name = connection
                .name
                .filter(|name| !name.is_empty())
                .or(connection.email.filter(|email| !email.is_empty()))
                .unwrap_or_else(|| connection.id.clone());
            names.connections.insert(connection.id, name);
        }
    }
    if let Ok(nodes) = repo.get_provider_nodes() {
        for node in nodes {
            if let Some(name) = node.name.filter(|name| !name.is_empty())
                && !node.id.is_empty()
            {
                names.nodes.insert(node.id, name);
            }
        }
    }
    // The stored value is not uniform across the shared database: rows this build
    // writes keep the masked key, rows the Next.js dashboard wrote keep the full
    // one. Index both forms so a stored row resolves either way.
    if let Ok(keys) = repo.get_api_keys() {
        for key in keys {
            let Some(name) = key.name.filter(|name| !name.is_empty()) else {
                continue;
            };
            let trimmed = key.key.trim();
            if !trimmed.is_empty() {
                names.keys.insert(trimmed.to_owned(), name.clone());
                let mask = stats_api_key_mask(trimmed);
                if !mask.is_empty() {
                    names.keys.insert(mask, name.clone());
                }
            }
            let mask = stats_api_key_mask(&key.key);
            names.keys.insert(key.key, name.clone());
            if !mask.is_empty() {
                names.keys.insert(mask, name);
            }
        }
    }
    names
}

fn display_provider_name(provider: &str, nodes: &HashMap<String, String>) -> String {
    nodes
        .get(provider)
        .filter(|name| !name.is_empty())
        .cloned()
        .unwrap_or_else(|| provider.to_owned())
}

/// The account label, falling back to a truncated id for a deleted connection.
fn friendly_account_name(connection_id: &str, connections: &HashMap<String, String>) -> String {
    if let Some(name) = connections.get(connection_id).filter(|name| !name.is_empty()) {
        return name.clone();
    }
    if connection_id.len() > 8 {
        format!("Account {}...", connection_id.get(..8).unwrap_or(connection_id))
    } else {
        format!("Account {connection_id}")
    }
}

/// The label an API key is shown under.
fn api_key_display_name(stored: &str, key_names: &HashMap<String, String>) -> String {
    let trimmed = stored.trim();
    if let Some(name) = key_names.get(trimmed).filter(|name| !name.is_empty()) {
        return name.clone();
    }
    if let Some(name) = key_names.get(stored).filter(|name| !name.is_empty()) {
        return name.clone();
    }
    if matches!(trimmed, "local-no-key" | "" | "***") {
        return "Local (No Key)".into();
    }
    let masked = stats_api_key_mask(trimmed);
    if masked.is_empty() { "Local (No Key)".into() } else { masked }
}

/// Copies a cached fold onto the response, applying the display names that
/// depend on connections and nodes rather than on the ledger. Only the
/// breakdowns the caller asked for are materialised.
pub fn apply_raw_aggregate(
    resp: &mut UsageStatsResponse,
    agg: &RawAggregate,
    node_names: &HashMap<String, String>,
    connections: &HashMap<String, String>,
    key_names: &HashMap<String, String>,
    views: UsageStatsViews,
) {
    for (key, t) in &agg.by_provider.totals {
        let item = resp.by_provider.entry(key.clone()).or_default();
        item.requests = t.requests;
        item.errors = t.errors;
        item.prompt_tokens = t.prompt_tokens;
        item.completion_tokens = t.completion_tokens;
        item.cached_tokens = t.cached_tokens;
        item.cost = t.cost;
        item.last_used.clone_from(&t.last_used);
    }
    if views.model {
        for (key, t) in &agg.by_model.totals {
            let meta = agg.by_model.meta.get(key).cloned().unwrap_or_default();
            resp.by_model.insert(
                key.clone(),
                ModelUsageItem {
                    requests: t.requests,
                    prompt_tokens: t.prompt_tokens,
                    completion_tokens: t.completion_tokens,
                    cached_tokens: t.cached_tokens,
                    cost: t.cost,
                    raw_model: meta.raw_model,
                    provider: display_provider_name(&meta.provider, node_names),
                    last_used: t.last_used.clone(),
                    ..ModelUsageItem::default()
                },
            );
        }
    }
    if views.account {
        for (key, t) in &agg.by_account.totals {
            let meta = agg.by_account.meta.get(key).cloned().unwrap_or_default();
            let account_name = friendly_account_name(&meta.connection_id, connections);
            let account_key = format!("{} ({} - {account_name})", meta.raw_model, meta.provider);
            resp.by_account.insert(
                account_key,
                AccountUsageItem {
                    requests: t.requests,
                    prompt_tokens: t.prompt_tokens,
                    completion_tokens: t.completion_tokens,
                    cached_tokens: t.cached_tokens,
                    cost: t.cost,
                    raw_model: meta.raw_model,
                    provider: display_provider_name(&meta.provider, node_names),
                    connection_id: meta.connection_id,
                    account_name,
                    last_used: t.last_used.clone(),
                },
            );
        }
    }
    if views.api_key {
        for (key, t) in &agg.by_api_key.totals {
            let meta = agg.by_api_key.meta.get(key).cloned().unwrap_or_default();
            let mut masked = stats_api_key_mask(&meta.api_key);
            if masked.is_empty() {
                masked = "local-no-key".into();
            }
            resp.by_api_key.insert(
                key.clone(),
                ApiKeyUsageItem {
                    requests: t.requests,
                    prompt_tokens: t.prompt_tokens,
                    completion_tokens: t.completion_tokens,
                    cached_tokens: t.cached_tokens,
                    cost: t.cost,
                    raw_model: meta.raw_model,
                    provider: display_provider_name(&meta.provider, node_names),
                    key_name: api_key_display_name(&meta.api_key, key_names),
                    api_key_key: masked.clone(),
                    api_key_masked: masked,
                    last_used: t.last_used.clone(),
                },
            );
        }
    }
    if views.endpoint {
        for (key, t) in &agg.by_endpoint.totals {
            let meta = agg.by_endpoint.meta.get(key).cloned().unwrap_or_default();
            resp.by_endpoint.insert(
                key.clone(),
                EndpointUsageItem {
                    requests: t.requests,
                    prompt_tokens: t.prompt_tokens,
                    completion_tokens: t.completion_tokens,
                    cached_tokens: t.cached_tokens,
                    cost: t.cost,
                    endpoint: meta.endpoint,
                    raw_model: meta.raw_model,
                    provider: display_provider_name(&meta.provider, node_names),
                    last_used: t.last_used.clone(),
                },
            );
        }
    }
}

/// Adds the failed calls that have no usage row, as the daily totals already do.
fn add_failed_calls(
    resp: &mut UsageStatsResponse,
    failed: &[FailedCalls],
    node_names: &HashMap<String, String>,
    views: UsageStatsViews,
) {
    for calls in failed {
        let item = resp.by_provider.entry(calls.provider.clone()).or_default();
        item.requests += calls.requests;
        item.errors += calls.requests;
        if calls.last > item.last_used {
            item.last_used.clone_from(&calls.last);
        }
        if views.model {
            let key = if calls.provider.is_empty() {
                calls.model.clone()
            } else {
                format!("{} ({})", calls.model, calls.provider)
            };
            let item = resp.by_model.entry(key).or_insert_with(|| ModelUsageItem {
                raw_model: calls.model.clone(),
                provider: display_provider_name(&calls.provider, node_names),
                ..ModelUsageItem::default()
            });
            item.requests += calls.requests;
            if calls.last > item.last_used {
                item.last_used.clone_from(&calls.last);
            }
        }
    }
}

/// Rolls the per-provider buckets up into the response totals. A bucket's requests include its own
/// errors.
pub fn apply_usage_stats_totals(resp: &mut UsageStatsResponse) {
    for item in resp.by_model.values_mut() {
        let tokens = item.prompt_tokens + item.completion_tokens;
        item.unpriced = busbar_policy::pricing::is_unpriced(&item.provider, &item.raw_model, item.cost, tokens);
    }
    let (mut successful, mut errors) = (0, 0);
    for item in resp.by_provider.values() {
        successful += item.requests - item.errors;
        errors += item.errors;
        resp.total_prompt_tokens += item.prompt_tokens;
        resp.total_completion_tokens += item.completion_tokens;
        resp.total_cached_tokens += item.cached_tokens;
        resp.total_cost += item.cost;
    }
    resp.total_errors = resp.total_errors.max(errors);
    resp.total_requests = successful + resp.total_errors;
    if resp.total_requests > 0 {
        resp.success_rate =
            Some((successful as f64 / resp.total_requests as f64 * 1000.0).round() / 10.0);
    }
}

fn int(map: &Value, key: &str) -> i64 {
    map.get(key).and_then(Value::as_f64).map_or(0, |n| n as i64)
}

fn float(map: &Value, key: &str) -> f64 {
    map.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn text<'a>(map: &'a Value, key: &str) -> &'a str {
    map.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Folds one API-key bucket. The bucket is keyed by the stored key value, not by a
/// freshly derived mask: every key an instance mints shares one prefix, so a
/// re-derived mask collapsed a whole key set into a single row.
fn add_api_key_usage(
    resp: &mut UsageStatsResponse,
    key_names: &HashMap<String, String>,
    stored: &str,
    (raw_model, provider, provider_display): (&str, &str, String),
    counts: (i64, i64, i64, i64, f64),
) {
    let stored = if matches!(stored.trim(), "" | "***") {
        "local-no-key"
    } else {
        stored
    };
    let bucket_key = format!("{stored}|{raw_model}|{provider}");
    let mut masked = stats_api_key_mask(stored);
    if masked.is_empty() {
        masked = "local-no-key".into();
    }
    let item = resp.by_api_key.entry(bucket_key).or_default();
    item.raw_model = raw_model.to_owned();
    item.provider = provider_display;
    item.api_key_key.clone_from(&masked);
    item.api_key_masked = masked;
    item.key_name = api_key_display_name(stored, key_names);
    item.requests += counts.0;
    item.prompt_tokens += counts.1;
    item.completion_tokens += counts.2;
    item.cached_tokens += counts.3;
    item.cost += counts.4;
}

fn fold_daily_rows(
    resp: &mut UsageStatsResponse,
    rows: &[String],
    names: &UsageNames,
    views: UsageStatsViews,
) {
    for raw in rows {
        let Ok(day) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        if let Some(providers) = day.get("byProvider").and_then(Value::as_object) {
            for (provider, value) in providers {
                if !value.is_object() {
                    continue;
                }
                let item = resp.by_provider.entry(provider.clone()).or_default();
                item.requests += int(value, "requests");
                item.errors += int(value, "errors");
                item.prompt_tokens += int(value, "promptTokens");
                item.completion_tokens += int(value, "completionTokens");
                item.cached_tokens += int(value, "cachedTokens");
                item.cost += float(value, "cost");
            }
        }
        let group = |name: &str| day.get(name).and_then(Value::as_object);
        if views.model
            && let Some(models) = group("byModel")
        {
            for (key, value) in models.iter().filter(|(_, value)| value.is_object()) {
                let mut raw_model = text(value, "rawModel").to_owned();
                let mut provider = text(value, "provider").to_owned();
                if raw_model.is_empty() {
                    let mut parts = key.split('|');
                    raw_model = parts.next().unwrap_or("").to_owned();
                    if let Some(part) = parts.next()
                        && provider.is_empty()
                    {
                        provider = part.to_owned();
                    }
                }
                let stats_key = if provider.is_empty() {
                    raw_model.clone()
                } else {
                    format!("{raw_model} ({provider})")
                };
                let item = resp.by_model.entry(stats_key).or_default();
                item.provider = display_provider_name(&provider, &names.nodes);
                item.raw_model = raw_model;
                item.requests += int(value, "requests");
                item.prompt_tokens += int(value, "promptTokens");
                item.completion_tokens += int(value, "completionTokens");
                item.cached_tokens += int(value, "cachedTokens");
                item.cost += float(value, "cost");
            }
        }
        if views.account
            && let Some(accounts) = group("byAccount")
        {
            for (connection_id, value) in accounts.iter().filter(|(_, value)| value.is_object()) {
                let raw_model = text(value, "rawModel");
                let provider = text(value, "provider");
                let account_name = friendly_account_name(connection_id, &names.connections);
                let key = format!("{raw_model} ({provider} - {account_name})");
                let item = resp.by_account.entry(key).or_default();
                item.raw_model = raw_model.to_owned();
                item.provider = display_provider_name(provider, &names.nodes);
                item.connection_id.clone_from(connection_id);
                item.account_name = account_name;
                item.requests += int(value, "requests");
                item.prompt_tokens += int(value, "promptTokens");
                item.completion_tokens += int(value, "completionTokens");
                item.cached_tokens += int(value, "cachedTokens");
                item.cost += float(value, "cost");
            }
        }
        // The daily payload carries no per-request timestamp (the date is the row
        // key), so lastUsed stays empty in every daily branch.
        if views.api_key
            && let Some(keys) = group("byApiKey")
        {
            for value in keys.values().filter(|value| value.is_object()) {
                let provider = text(value, "provider");
                add_api_key_usage(
                    resp,
                    &names.keys,
                    text(value, "apiKey"),
                    (
                        text(value, "rawModel"),
                        provider,
                        display_provider_name(provider, &names.nodes),
                    ),
                    (
                        int(value, "requests"),
                        int(value, "promptTokens"),
                        int(value, "completionTokens"),
                        int(value, "cachedTokens"),
                        float(value, "cost"),
                    ),
                );
            }
        }
        if views.endpoint
            && let Some(endpoints) = group("byEndpoint")
        {
            for (key, value) in endpoints.iter().filter(|(_, value)| value.is_object()) {
                let mut endpoint = text(value, "endpoint").to_owned();
                let mut raw_model = text(value, "rawModel").to_owned();
                let mut provider = text(value, "provider").to_owned();
                if endpoint.is_empty() {
                    let parts: Vec<&str> = key.split('|').collect();
                    endpoint = parts[0].to_owned();
                    if let Some(part) = parts.get(1)
                        && raw_model.is_empty()
                    {
                        raw_model = (*part).to_owned();
                    }
                    if let Some(part) = parts.get(2)
                        && provider.is_empty()
                    {
                        provider = (*part).to_owned();
                    }
                }
                let item = resp.by_endpoint.entry(key.clone()).or_default();
                item.endpoint = endpoint;
                item.raw_model = raw_model;
                item.provider = display_provider_name(&provider, &names.nodes);
                item.requests += int(value, "requests");
                item.prompt_tokens += int(value, "promptTokens");
                item.completion_tokens += int(value, "completionTokens");
                item.cached_tokens += int(value, "cachedTokens");
                item.cost += float(value, "cost");
            }
        }
    }
}

/// Up to 20 recent requests from the ledger, deduplicated per minute.
fn recent_requests(repo: &Repo) -> busbar_core::Result<Vec<Value>> {
    let mut seen = HashSet::new();
    let mut recent = Vec::new();
    for row in repo.get_recent_usage_history(60)? {
        let (prompt, completion) =
            resolve_tokens_counts(&row.tokens, row.prompt_tokens, row.completion_tokens);
        let status = if matches!(row.status.as_str(), "success" | "ok" | "") {
            "ok"
        } else {
            row.status.as_str()
        };
        if prompt == 0 && completion == 0 && status == "ok" {
            continue;
        }
        let minute = row.timestamp.get(..16).unwrap_or("");
        let dedupe = format!("{}|{}|{prompt}|{completion}|{status}|{minute}", row.model, row.provider);
        if !seen.insert(dedupe) {
            continue;
        }
        let cached = busbar_translator::shared::response_usage::cached_tokens_from_json(row.tokens.as_bytes());
        recent.push(json!({
            "timestamp": row.timestamp, "model": row.model, "provider": row.provider,
            "promptTokens": prompt, "completionTokens": completion,
            "cachedTokens": cached, "status": status,
        }));
        if recent.len() >= 20 {
            break;
        }
    }
    Ok(recent)
}

/// Builds the stats for `window`; an `Err` is a reader failure the handler turns
/// into a 500 instead of a zeroed 200.
pub fn build_usage_stats(
    repo: &Repo,
    window: &UsagePeriod,
    views: UsageStatsViews,
) -> busbar_core::Result<UsageStatsResponse> {
    let names = load_usage_stats_names(repo);
    let mut resp = UsageStatsResponse::default();
    if window.daily {
        let rows = repo.get_usage_daily_recent(window.days)?;
        fold_daily_rows(&mut resp, &rows, &names, views);
    } else {
        // Sub-day windows read raw history: a daily rollup cannot express
        // "since 14:00 yesterday".
        let agg = raw_windows().get_raw_window(repo, window)?;
        apply_raw_aggregate(&mut resp, &agg, &names.nodes, &names.connections, &names.keys, views);
        if let Some(since) = window.since {
            let failed = repo.failed_calls_since(&since.to_rfc3339_opts(SecondsFormat::Secs, true))?;
            add_failed_calls(&mut resp, &failed, &names.nodes, views);
        }
    }
    if views.model && !resp.by_model.is_empty() {
        let cutoff = match window.since {
            Some(since) => Some(since.to_rfc3339_opts(SecondsFormat::Millis, true)),
            None if window.days > 0 => Some(
                (Utc::now() - Duration::days(window.days))
                    .to_rfc3339_opts(SecondsFormat::Millis, true),
            ),
            None => None,
        };
        if let Ok(tps) = repo.get_model_tps_since(cutoff.as_deref())
            && !tps.is_empty()
        {
            for (key, item) in &mut resp.by_model {
                let speed = tps
                    .get(key)
                    .or_else(|| tps.get(&item.raw_model))
                    .copied()
                    .filter(|speed| *speed > 0.0);
                if let Some(speed) = speed {
                    item.avg_tps = Some(speed);
                    item.avg_speed = Some(speed);
                }
            }
        }
    }
    apply_usage_stats_totals(&mut resp);
    resp.recent_requests = recent_requests(repo)?;
    Ok(resp)
}

pub(super) async fn usage_stats(
    State(state): State<ApiState>,
    principal: Principal,
    Query(query): Query<PeriodQuery>,
) -> Response {
    super::blocking(move || usage_stats_response(&state, &principal, &query)).await
}

fn usage_stats_response(state: &ApiState, principal: &Principal, query: &PeriodQuery) -> Response {
    let window = resolve_usage_period(query.period.as_deref().unwrap_or(""), Local::now());
    let views = parse_usage_stats_views(query.views.as_deref().unwrap_or(""));
    if let Principal::Client(session) = principal {
        return match super::client::stats(state, session, &window, views) {
            Ok(payload) => Json(payload).into_response(),
            Err(error) => api_error(StatusCode::INTERNAL_SERVER_ERROR, error),
        };
    }
    let mut resp = match build_usage_stats(&state.repo, &window, views) {
        Ok(resp) => resp,
        Err(error) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, error),
    };
    let active = state.chat.tracker.active_state(Some(&state.repo));
    resp.active_requests = active
        .active_requests
        .iter()
        .filter_map(|item| serde_json::to_value(item).ok())
        .collect();
    resp.pending = serde_json::to_value(&active.pending).unwrap_or(Value::Null);
    resp.error_provider = active.error_provider;
    Json(resp).into_response()
}

#[cfg(test)]
mod go_tests {
    use super::*;

    fn state() -> (tempfile::TempDir, Repo) {
        let dir = tempfile::tempdir().expect("temp directory");
        let db = busbar_db::Db::open(dir.path().join("usage-views.sqlite")).expect("database");
        busbar_db::schema::ensure_core_schema(&db).expect("schema");
        (dir, Repo::new(db))
    }

    fn seed_daily(repo: &Repo) {
        repo.db().with(|conn| {
            conn.execute(
                "INSERT INTO usageDaily(dateKey,data) VALUES(date('now'),?1)",
                [r#"{"byProvider":{"openai":{"requests":5,"promptTokens":100,"completionTokens":50,"cost":0.002}},"byModel":{"gpt-4o|openai":{"rawModel":"gpt-4o","provider":"openai","requests":5,"promptTokens":100,"completionTokens":50,"cost":0.002}},"byAccount":{"conn-1|gpt-4o|openai":{"rawModel":"gpt-4o","provider":"openai","requests":5,"promptTokens":100,"completionTokens":50,"cost":0.002}},"byApiKey":{"sk-test|gpt-4o|openai":{"rawModel":"gpt-4o","provider":"openai","apiKey":"sk-test","requests":5,"promptTokens":100,"completionTokens":50,"cost":0.002}},"byEndpoint":{"/v1/chat/completions|gpt-4o|openai":{"endpoint":"/v1/chat/completions","rawModel":"gpt-4o","provider":"openai","requests":5,"promptTokens":100,"completionTokens":50,"cost":0.002}}}"#],
            )
            .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            Ok(())
        }).expect("seed daily usage");
    }

    fn read(repo: &Repo, views: UsageStatsViews) -> UsageStatsResponse {
        let window = resolve_usage_period("7d", Local::now());
        build_usage_stats(repo, &window, views).expect("usage stats")
    }

    // go: internal/handlers/usage_stats_views_test.go::TestHandleUsageStats_ViewsSelectsBreakdowns
    #[test]
    fn go_usage_stats_views_selects_breakdowns() {
        let (_dir, repo) = state();
        seed_daily(&repo);
        let full = read(&repo, ALL_USAGE_STATS_VIEWS);
        assert!(!full.by_model.is_empty() && !full.by_account.is_empty() && !full.by_api_key.is_empty() && !full.by_endpoint.is_empty());
        let none = parse_usage_stats_views("none");
        let totals = read(&repo, none);
        assert_eq!(totals.total_requests, full.total_requests);
        assert_eq!(totals.total_prompt_tokens, full.total_prompt_tokens);
        assert_eq!(totals.total_completion_tokens, full.total_completion_tokens);
        assert_eq!(totals.by_provider.len(), full.by_provider.len());
        assert!(totals.by_model.is_empty() && totals.by_account.is_empty() && totals.by_api_key.is_empty() && totals.by_endpoint.is_empty());
        let model = read(&repo, parse_usage_stats_views("model"));
        assert!(!model.by_model.is_empty());
        assert!(model.by_account.is_empty() && model.by_api_key.is_empty() && model.by_endpoint.is_empty());
        let unknown = read(&repo, parse_usage_stats_views("nonsense"));
        assert!(unknown.total_requests > 0);
    }

    #[test]
    fn failures_in_the_daily_rows_lower_the_success_rate() {
        let (_dir, repo) = state();
        repo.db().with(|conn| {
            conn.execute(
                "INSERT INTO usageDaily(dateKey,data) VALUES(date('now'),?1)",
                [r#"{"byProvider":{"openai":{"requests":8,"errors":2},"groq":{"requests":2}}}"#],
            )
            .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            Ok(())
        }).expect("seed daily usage");
        let stats = read(&repo, ALL_USAGE_STATS_VIEWS);
        assert_eq!((stats.total_requests, stats.total_errors, stats.success_rate), (10, 2, Some(80.0)));
    }

    #[test]
    fn every_period_counts_a_failed_call_the_same_way() {
        let (_dir, repo) = state();
        let served = busbar_db::usage::UsageHistoryWrite {
            provider: "openai".into(), model: "gpt-4o".into(), prompt_tokens: 10, status: "success".into(), ..Default::default()
        };
        repo.insert_usage_history(&served).unwrap();
        busbar_db::usage::upsert_daily_usage(&repo, &busbar_db::usage::DailyIncrement {
            provider: "openai", model: "gpt-4o", prompt_tokens: 10, ..Default::default()
        });
        for _ in 0..2 {
            busbar_db::usage::upsert_daily_usage_error(&repo, "openai", "gpt-4o", "error", false);
        }
        // A failed image call has a usage row of its own.
        repo.insert_usage_history(&busbar_db::usage::UsageHistoryWrite {
            provider: "openai".into(), model: "gpt-image-1".into(), status: "error".into(), ..Default::default()
        }).unwrap();
        busbar_db::usage::upsert_daily_usage_error(&repo, "openai", "gpt-image-1", "error", true);

        for period in ["1h", "24h", "7d", "30d", "all"] {
            let window = resolve_usage_period(period, Local::now());
            let stats = build_usage_stats(&repo, &window, ALL_USAGE_STATS_VIEWS).unwrap();
            assert_eq!((stats.total_requests, stats.total_errors, stats.success_rate), (4, 3, Some(25.0)), "{period}");
            assert_eq!(stats.by_model["gpt-4o (openai)"].requests, 3, "{period}");
        }
    }

    fn apply_all(agg: &RawAggregate) -> UsageStatsResponse {
        let mut resp = UsageStatsResponse::default();
        apply_raw_aggregate(
            &mut resp,
            agg,
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            ALL_USAGE_STATS_VIEWS,
        );
        resp
    }

    // go: internal/handlers/usage_stats_endpoint_test.go::TestApplyRawAggregate_ByEndpoint
    #[test]
    fn go_apply_raw_aggregate_by_endpoint() {
        let mut agg = RawAggregate::new();
        agg.fold_row(&busbar_db::usage::UsageHistoryRow {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            endpoint: "/v1/chat/completions".into(),
            prompt_tokens: 10,
            completion_tokens: 5,
            cost: 0.001,
            ..busbar_db::usage::UsageHistoryRow::default()
        });
        let resp = apply_all(&agg);
        assert_eq!(resp.by_endpoint.len(), 1, "expected 1 endpoint in by_endpoint");
        let key = "/v1/chat/completions|gpt-4o|openai";
        let item = resp.by_endpoint.get(key).unwrap_or_else(|| panic!("missing key {key} in by_endpoint"));
        assert_eq!(item.endpoint, "/v1/chat/completions");
        assert_eq!(item.requests, 1);
    }

    // The breakdown table can be switched to "Usage by Provider" and every column is sortable, Last
    // Used included, so a provider bucket carries the newest timestamp in it.
    // go: internal/handlers/usage_stats_provider_test.go::TestApplyRawAggregate_ByProviderCarriesLastUsed
    #[test]
    fn go_apply_raw_aggregate_by_provider_carries_last_used() {
        let older = "2026-10-20T02:00:00Z";
        let newer = "2026-10-20T03:30:00Z";
        let row = |timestamp: &str, prompt: i64, completion: i64, cost: f64| busbar_db::usage::UsageHistoryRow {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            timestamp: timestamp.into(),
            prompt_tokens: prompt,
            completion_tokens: completion,
            cost,
            ..busbar_db::usage::UsageHistoryRow::default()
        };
        let mut agg = RawAggregate::new();
        agg.fold_row(&row(newer, 20, 8, 0.002));
        // Folded second on purpose: the bucket keeps the newest stamp whatever the arrival order.
        agg.fold_row(&row(older, 10, 5, 0.001));

        let resp = apply_all(&agg);
        let item = resp.by_provider.get("openai").unwrap_or_else(|| panic!("missing openai in by_provider: {:?}", resp.by_provider));
        assert_eq!(item.requests, 2, "requests");
        assert_eq!(item.prompt_tokens, 30, "promptTokens");
        assert_eq!(item.last_used, newer, "lastUsed");

        // The dashboard reads the field off the wire, so the JSON name matters too: a rename here
        // silently blanks the column again.
        let encoded = serde_json::to_string(item).expect("marshal provider item");
        assert!(encoded.contains(r#""lastUsed""#), "byProvider item has no lastUsed field: {encoded}");
    }
}
