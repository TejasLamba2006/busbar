use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{DateTime, Duration, NaiveDate, SecondsFormat, Utc};
use busbar_db::usage::UsageDailyRow;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};

use crate::ApiState;

pub(super) fn dashboard_routes() -> Router<ApiState> {
    Router::new()
        .route("/api/cache", get(cache_stats).delete(semantic_clear))
        .route(
            "/api/cache/entries",
            get(semantic_entries).delete(semantic_delete_query),
        )
        .route("/api/cache/semantic", get(semantic_cache))
        .route(
            "/api/cache/semantic/invalidate",
            axum::routing::post(semantic_invalidate),
        )
}

fn error(status: StatusCode, message: impl ToString) -> Response {
    let message = message.to_string();
    let (kind, code) = if status == StatusCode::INTERNAL_SERVER_ERROR {
        ("server_error", "internal_server_error".to_owned())
    } else if status == StatusCode::NOT_FOUND {
        ("invalid_request_error", "model_not_found".to_owned())
    } else {
        ("invalid_request_error", "bad_request".to_owned())
    };
    (
        status,
        Json(json!({"error":{"message":message,"type":kind,"code":code}})),
    )
        .into_response()
}

/// Go `semanticcache.Stats` of the cache the chat path serves from.
pub(super) fn semantic_cache_summary(state: &ApiState) -> Value {
    json!(state.chat.semantic_cache.stats())
}

async fn semantic_cache(State(state): State<ApiState>) -> Response {
    Json(semantic_cache_summary(&state)).into_response()
}

async fn semantic_entries(
    State(state): State<ApiState>,
    Query(query): Query<CacheEntriesQuery>,
) -> Response {
    // A malformed or non-positive number falls back to the default, like Go's Atoi.
    let positive = |raw: Option<String>, default: usize| {
        raw.and_then(|raw| raw.parse::<usize>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(default)
    };
    let page = positive(query.page, 1);
    let limit = positive(query.limit, 20);
    let or = |value: Option<String>, default: &str| {
        value
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| default.to_owned())
    };
    let (entries, total) = state.chat.semantic_cache.list_entries(
        page,
        limit,
        &query.search.unwrap_or_default(),
        &query.model.unwrap_or_default(),
        &or(query.sort_by, "created_at"),
        &or(query.sort_order, "desc"),
    );
    let total_pages = total.div_ceil(limit).max(1);
    Json(json!({"entries":entries,"pagination":{"page":page,"limit":limit,"total":total,"totalPages":total_pages}})).into_response()
}

#[derive(serde::Deserialize, Default)]
struct CacheEntriesQuery {
    page: Option<String>,
    limit: Option<String>,
    search: Option<String>,
    model: Option<String>,
    #[serde(rename = "sortBy")]
    sort_by: Option<String>,
    #[serde(rename = "sortOrder")]
    sort_order: Option<String>,
}

async fn semantic_clear(
    State(state): State<ApiState>,
    Query(query): Query<CacheActionQuery>,
) -> Response {
    let cache = &state.chat.semantic_cache;
    if let Some(model) = query.model.filter(|value| !value.is_empty()) {
        let count = cache.invalidate_by_model(&model);
        return Json(json!({"success":true,"count":count})).into_response();
    }
    if let Some(signature) = query.signature.filter(|value| !value.is_empty()) {
        return Json(json!({"success":cache.delete_entry(&signature)})).into_response();
    }
    if let Some(stale) = query.stale_ms.filter(|value| !value.is_empty()) {
        let Ok(stale) = stale.parse::<i64>() else {
            return error(
                StatusCode::BAD_REQUEST,
                "staleMs must be a positive integer (milliseconds)",
            );
        };
        if stale <= 0 {
            return error(
                StatusCode::BAD_REQUEST,
                "staleMs must be a positive integer (milliseconds)",
            );
        }
        let count = cache.invalidate_older_than(std::time::Duration::from_millis(stale as u64));
        return Json(json!({"success":true,"count":count})).into_response();
    }
    cache.clear();
    Json(json!({"success":true})).into_response()
}

#[derive(serde::Deserialize, Default)]
struct CacheActionQuery {
    model: Option<String>,
    signature: Option<String>,
    #[serde(rename = "staleMs")]
    stale_ms: Option<String>,
    id: Option<String>,
}

async fn semantic_delete_query(
    State(state): State<ApiState>,
    Query(query): Query<CacheActionQuery>,
) -> Response {
    let Some(id) = query
        .id
        .filter(|value| !value.is_empty())
        .or(query.signature.filter(|value| !value.is_empty()))
    else {
        return error(StatusCode::BAD_REQUEST, "missing entry id");
    };
    Json(json!({"success":state.chat.semantic_cache.delete_entry(&id)})).into_response()
}

async fn semantic_invalidate(State(state): State<ApiState>, body: axum::body::Bytes) -> Response {
    // An unreadable body is an empty filter, which the check below refuses.
    let body = serde_json::from_slice::<InvalidateCache>(&body).unwrap_or_default();
    let model = body.model.unwrap_or_default().trim().to_owned();
    let prefix = body.prefix.unwrap_or_default().trim().to_owned();
    if model.is_empty() && prefix.is_empty() {
        return error(StatusCode::BAD_REQUEST, "model or prefix is required");
    }
    let count = state
        .chat
        .semantic_cache
        .invalidate_by_model_and_prefix(&model, &prefix);
    Json(json!({"invalidated":count,"success":true})).into_response()
}

#[derive(serde::Deserialize, Default)]
struct InvalidateCache {
    model: Option<String>,
    prefix: Option<String>,
}

#[derive(serde::Deserialize, Default)]
struct CacheWindowQuery {
    period: Option<String>,
    since: Option<String>,
    #[serde(rename = "trendHours")]
    trend_hours: Option<String>,
}

async fn cache_stats(
    State(state): State<ApiState>,
    Query(query): Query<CacheWindowQuery>,
) -> Response {
    let raw = [query.period, query.since]
        .into_iter()
        .flatten()
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| {
            let hours = query
                .trend_hours
                .and_then(|value| value.parse::<i64>().ok())
                .filter(|value| *value > 0)
                .map_or(24, |value| value.min(720));
            format!("{hours}h")
        });
    let (period, cutoff) = super::analytics::window(&raw, Utc::now());
    let window = busbar_db::usage::UsageWindow::new(period, cutoff);
    let prompt = match state.repo.get_prompt_cache_metrics(&window) {
        Ok(value) => value,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err),
    };
    let trend = match state.repo.get_prompt_cache_trend(&window) {
        Ok(value) => value,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err),
    };
    let semantic = semantic_cache_summary(&state);
    let enabled = busbar_db::settings::get_settings(&state.db)
        .ok()
        .is_some_and(|settings| settings.semantic_cache_enabled);
    Json(json!({"semanticCache":semantic,"promptCache":prompt,"trend":trend,"idempotency":{"activeKeys":0,"windowMs":5000},"config":{"semanticCacheEnabled":enabled}})).into_response()
}

#[derive(Default)]
struct Perf {
    latency_sum: i64,
    latency_count: i64,
    ttft_sum: i64,
    ttft_count: i64,
    token_sum: i64,
    duration_sum: i64,
}

impl Perf {
    fn add(&mut self, row: &busbar_db::usage::RequestDetailPerfRow) {
        if row.total_ms <= 0 {
            return;
        }
        self.latency_sum += row.total_ms;
        self.latency_count += 1;
        if row.ttft_ms > 0 {
            self.ttft_sum += row.ttft_ms;
            self.ttft_count += 1;
        }
        let tokens = if row.completion_tokens > 0 {
            row.completion_tokens
        } else {
            row.output_tokens
        };
        if tokens <= 0 {
            return;
        }
        let duration =
            if row.ttft_ms > 0 && row.total_ms > row.ttft_ms && row.total_ms - row.ttft_ms >= 50 {
                row.total_ms - row.ttft_ms
            } else if row.total_ms >= 50 {
                row.total_ms
            } else {
                0
            };
        let duration = if duration > 0
            && tokens as f64 / duration as f64 * 1000.0 > 300.0
            && row.total_ms >= 50
        {
            row.total_ms
        } else {
            duration
        };
        if duration > 0 {
            self.token_sum += tokens;
            self.duration_sum += duration;
        }
    }

    fn metrics(&self) -> (Option<i64>, Option<i64>, Option<f64>) {
        let latency = (self.latency_count > 0).then(|| self.latency_sum / self.latency_count);
        let ttft = (self.ttft_count > 0).then(|| self.ttft_sum / self.ttft_count);
        let speed = (self.duration_sum > 0 && self.token_sum > 0).then(|| {
            (self.token_sum as f64 / (self.duration_sum as f64 / 1000.0) * 10.0).round() / 10.0
        });
        (latency, ttft, speed)
    }
}

fn latency_score(ms: i64) -> i64 {
    match ms {
        0..=1999 => 100,
        2000..=4999 => 80,
        5000..=9999 => 60,
        10000..=19999 => 40,
        _ => 20,
    }
}
fn speed_score(tps: f64) -> i64 {
    if tps >= 80.0 {
        100
    } else if tps >= 50.0 {
        80
    } else if tps >= 25.0 {
        60
    } else if tps >= 10.0 {
        40
    } else {
        20
    }
}

/// Go `computeScore`: success 60%, latency 20%, speed 20%; an axis without data takes the neutral 50.
fn compute_score(success_rate: f64, latency_score: Option<i64>, speed_score: Option<i64>) -> i64 {
    let latency = latency_score.unwrap_or(50);
    let speed = speed_score.unwrap_or(50);
    (success_rate * 0.6 + latency as f64 * 0.2 + speed as f64 * 0.2).round() as i64
}

fn health_row(
    row: &busbar_db::usage::UsageGroupRow,
    perf: Option<&Perf>,
    model: bool,
    provider_name: Option<&str>,
) -> Value {
    let success = if row.requests > 0 {
        ((row.requests - row.errors) as f64 / row.requests as f64 * 1000.0).round() / 10.0
    } else {
        0.0
    };
    let (latency, ttft, speed) = perf.map(Perf::metrics).unwrap_or_default();
    let score = latency.map(|latency| {
        compute_score(success, Some(latency_score(latency)), speed.map(speed_score))
    });
    let mut value = json!({"provider":row.provider,"requests":row.requests,"errors":row.errors,"successRate":success,"avgLatencyMs":latency,"avgTtftMs":ttft,"avgSpeed":speed,"hasPerfData":latency.is_some(),"score":score,"promptTokens":row.prompt_tokens,"completionTokens":row.completion_tokens,"cost":row.cost,"lastUsed":row.last_used});
    if model {
        value["model"] = json!(row.model);
    } else {
        value["name"] = json!(provider_name.unwrap_or(&row.provider));
    }
    value
}

/// The lifetime totals of the daily rollup (Go `dashboardLifetime`, before the window-derived
/// fields are filled in).
#[derive(Debug, Default, PartialEq)]
struct Lifetime {
    total_requests: i64,
    total_errors: i64,
    total_tokens: i64,
    peak_tokens: i64,
    peak_date: String,
    current_streak: i64,
    longest_streak: i64,
}

/// Go `dashboardDaily`: the year's active days, oldest first, and the lifetime totals of `days`
/// (newest first). A day without requests is left out and breaks a streak.
fn dashboard_daily(days: Vec<UsageDailyRow>, now: DateTime<Utc>) -> (Vec<Value>, Lifetime) {
    let mut by_date = BTreeMap::<NaiveDate, Value>::new();
    let mut active = HashSet::<NaiveDate>::new();
    let mut total_requests = 0_i64;
    let mut total_errors = 0_i64;
    let mut total_tokens = 0_i64;
    let mut peak_tokens = 0_i64;
    let mut peak_date = String::new();
    for row in days {
        let Ok(date) = NaiveDate::parse_from_str(&row.date_key, "%Y-%m-%d") else {
            continue;
        };
        let Ok(data) = serde_json::from_str::<Value>(&row.data) else {
            continue;
        };
        let requests = data["requests"].as_i64().unwrap_or_default();
        let errors = data["errors"].as_i64().unwrap_or_default();
        let tokens = data["promptTokens"].as_i64().unwrap_or_default()
            + data["completionTokens"].as_i64().unwrap_or_default();
        total_requests += requests;
        total_errors += errors;
        total_tokens += tokens;
        if tokens > peak_tokens {
            peak_tokens = tokens;
            peak_date = row.date_key;
        }
        if requests > 0 {
            active.insert(date);
        }
        by_date.insert(date, data);
    }
    let mut dates = active.iter().copied().collect::<Vec<_>>();
    dates.sort_unstable_by(|left, right| right.cmp(left));
    let mut longest = 0_i64;
    let mut streak = 0_i64;
    let mut previous = None;
    for date in dates {
        streak = if previous
            .is_some_and(|last: NaiveDate| last.signed_duration_since(date).num_days() == 1)
        {
            streak + 1
        } else {
            1
        };
        longest = longest.max(streak);
        previous = Some(date);
    }
    let mut cursor = now.date_naive();
    if !active.contains(&cursor) {
        cursor -= Duration::days(1);
    }
    let mut current = 0_i64;
    while active.contains(&cursor) {
        current += 1;
        cursor -= Duration::days(1);
    }
    let daily = (0..=364).rev().filter_map(|offset| {
        let date = now.date_naive() - Duration::days(offset);
        let data = by_date.get(&date)?;
        let requests = data["requests"].as_i64().unwrap_or_default();
        (requests > 0).then(|| json!({"date":date.format("%Y-%m-%d").to_string(),"requests":requests,"tokens":data["promptTokens"].as_i64().unwrap_or_default()+data["completionTokens"].as_i64().unwrap_or_default(),"cost":data["cost"].as_f64().unwrap_or_default()}))
    }).collect::<Vec<_>>();
    let lifetime = Lifetime {
        total_requests,
        total_errors,
        total_tokens,
        peak_tokens,
        peak_date,
        current_streak: current,
        longest_streak: longest,
    };
    (daily, lifetime)
}

pub(super) async fn usage_dashboard(State(state): State<ApiState>) -> Response {
    super::blocking(move || usage_dashboard_response(&state)).await
}

fn usage_dashboard_response(state: &ApiState) -> Response {
    let now = Utc::now();
    let days = match state.repo.get_usage_daily_range(3650) {
        Ok(rows) => rows,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err),
    };
    let (daily, lifetime) = dashboard_daily(days, now);
    let Lifetime {
        total_requests,
        total_errors,
        total_tokens,
        peak_tokens,
        peak_date,
        current_streak: current,
        longest_streak: longest,
    } = lifetime;
    // Go: the trailing window is today and the six days before it.
    let since = (now - Duration::days(6)).to_rfc3339_opts(SecondsFormat::Secs, true);
    let models = match state.repo.get_usage_group_by_model_since(&since) {
        Ok(rows) => rows,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err),
    };
    let top = busbar_db::repo::Repo::top_usage_group_by_tokens(&models).map(|(provider, model, tokens)| json!({"model":model,"provider":provider,"tokens":tokens}));
    let cache_rate = state
        .repo
        .get_usage_cache_hit_totals_since(&since)
        .ok()
        .and_then(|(hit, total)| {
            (total > 0).then(|| ((hit as f64 / total as f64 * 1000.0).round()) / 10.0)
        });
    let success = (total_requests > 0).then(|| {
        ((total_requests - total_errors) as f64 / total_requests as f64 * 1000.0).round() / 10.0
    });
    let lifetime = json!({"totalRequests":total_requests,"totalTokens":total_tokens,"peakTokens":peak_tokens,"peakDate":peak_date,"currentStreak":current,"longestStreak":longest,"topModel":top,"cacheHitRate":cache_rate,"successRate":success});
    let perf_rows = match state.repo.get_request_detail_perf() {
        Ok(rows) => rows,
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err),
    };
    let mut node_perf = BTreeMap::<String, Perf>::new();
    let mut model_perf = BTreeMap::<String, Perf>::new();
    for row in &perf_rows {
        node_perf.entry(row.provider.clone()).or_default().add(row);
        model_perf
            .entry(format!("{}|{}", row.provider, row.model))
            .or_default()
            .add(row);
    }
    let provider_names = state
        .repo
        .get_provider_nodes()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|node| node.name.map(|name| (node.id, name)))
        .collect::<BTreeMap<_, _>>();
    let mut nodes = busbar_db::repo::Repo::fold_usage_group_by_provider(&models)
        .into_iter()
        .filter(|row| row.requests >= 50)
        .map(|row| {
            health_row(
                &row,
                node_perf.get(&row.provider),
                false,
                provider_names.get(&row.provider).map(String::as_str),
            )
        })
        .collect::<Vec<_>>();
    nodes.sort_by(|a, b| {
        b["score"]
            .as_i64()
            .unwrap_or(-1)
            .cmp(&a["score"].as_i64().unwrap_or(-1))
    });
    let mut model_rows = models
        .into_iter()
        .filter(|row| row.requests >= 10)
        .map(|row| {
            health_row(
                &row,
                model_perf.get(&format!("{}|{}", row.provider, row.model)),
                true,
                None,
            )
        })
        .collect::<Vec<_>>();
    model_rows.sort_by(|a, b| {
        b["score"]
            .as_i64()
            .unwrap_or(-1)
            .cmp(&a["score"].as_i64().unwrap_or(-1))
    });
    Json(json!({"daily":daily,"nodes":nodes,"models":model_rows,"lifetime":lifetime}))
        .into_response()
}

#[cfg(test)]
mod pool_tests {
    use chrono::TimeZone;

    use super::*;

    // go: internal/handlers/usage_dashboard_test.go::TestLatencySpeedScoreBands
    #[test]
    fn latency_speed_score_bands() {
        for (name, avg_ms, expected) in [
            ("fast", 1999, 100),
            ("moderate", 4999, 80),
            ("slow", 9999, 60),
            ("very slow", 19999, 40),
            ("crawl", 20000, 20),
        ] {
            assert_eq!(latency_score(avg_ms), expected, "{name}: latency_score({avg_ms})");
        }
    }

    // go: internal/handlers/usage_dashboard_test.go::TestComputeScore
    #[test]
    fn compute_score_takes_neutral_50_for_a_missing_axis() {
        for (name, success, latency, speed, expected) in [
            ("all axes present", 100.0, Some(100), Some(100), 100),
            ("missing speed takes neutral 50", 100.0, Some(100), None, 90),
            ("missing latency takes neutral 50", 100.0, None, Some(20), 74),
        ] {
            assert_eq!(compute_score(success, latency, speed), expected, "{name}");
        }
    }

    // go: internal/handlers/usage_dashboard_test.go::TestDashboardDailyLifetimeAndStreaks
    #[test]
    fn dashboard_daily_lifetime_and_streaks() {
        let now = Utc.with_ymd_and_hms(2026, 10, 17, 12, 0, 0).unwrap();
        let day = |date_key: &str, requests: i64, prompt: i64, completion: i64| UsageDailyRow {
            date_key: date_key.into(),
            data: json!({"requests": requests, "promptTokens": prompt, "completionTokens": completion, "cost": 1.0})
                .to_string(),
        };
        let rows = vec![
            day("2026-10-17", 5, 100, 50),
            day("2026-10-16", 9, 500, 300),
            day("2026-10-15", 0, 0, 0),
            day("2026-10-14", 2, 40, 10),
        ];
        let (daily, lifetime) = dashboard_daily(rows, now);
        assert_eq!(lifetime.total_requests, 16, "TotalRequests");
        assert_eq!(lifetime.total_tokens, 1000, "TotalTokens");
        assert_eq!(
            (lifetime.peak_tokens, lifetime.peak_date.as_str()),
            (800, "2026-10-16"),
            "peak"
        );
        // Today + yesterday are active, 10-15 breaks the run, so the current streak stops at 2
        // and the longest is also 2.
        assert_eq!((lifetime.current_streak, lifetime.longest_streak), (2, 2), "streaks");
        assert_eq!(daily.len(), 3, "len(daily), want 3 (empty days excluded)");
        assert!(
            daily[0]["date"] == "2026-10-14" && daily[2]["date"] == "2026-10-17",
            "daily must be oldest-first: {}..{}",
            daily[0]["date"],
            daily[2]["date"]
        );
    }

    // go: internal/handlers/usage_dashboard_test.go::TestFoldPerfBufferedBurst
    #[test]
    fn fold_perf_buffered_burst_uses_the_end_to_end_total() {
        let mut agg = Perf::default();
        // 1000 tokens in 100ms total = 10k tok/s: a buffered flush, so the honest duration is the
        // end-to-end total, not the 90ms streaming window.
        agg.add(&busbar_db::usage::RequestDetailPerfRow {
            ttft_ms: 10,
            total_ms: 100,
            completion_tokens: 1000,
            ..busbar_db::usage::RequestDetailPerfRow::default()
        });
        assert_eq!(agg.duration_sum, 100, "durMsSum, want the 100ms end-to-end total");
    }
}
