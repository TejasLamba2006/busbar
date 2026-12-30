use std::{str::FromStr, time::Duration};

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ApiState;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/settings/database/stats", get(stats))
        .route("/api/settings/database/prune", post(prune))
        .route("/api/settings/database/prune-usage", post(prune_usage))
        .route("/api/settings/database/vacuum", post(vacuum))
}

async fn stats(State(state): State<ApiState>) -> axum::response::Response {
    let repo = state.repo.clone();
    match tokio::task::spawn_blocking(move || repo.get_database_stats()).await {
        Ok(Ok(stats)) => (
            StatusCode::OK,
            Json(json!({
                "databaseSizeBytes": stats.database_size_bytes,
                "reclaimableBytes": stats.reclaimable_bytes,
                "requestDetailsCount": stats.request_details_count,
                "usageHistoryCount": stats.usage_history_count,
                "usageHistoryOldestTimestamp": stats.usage_history_oldest_timestamp,
                "usageHistoryNewestTimestamp": stats.usage_history_newest_timestamp,
            })),
        )
            .into_response(),
        Ok(Err(error)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":format!("failed to get database stats: {error}")})),
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":format!("failed to get database stats: {error}")})),
        )
            .into_response(),
    }
}

async fn prune(State(state): State<ApiState>) -> axum::response::Response {
    let retention_days = state
        .repo
        .get_settings_raw()
        .ok()
        .and_then(|settings| settings.get("retentionDays").and_then(Value::as_i64))
        .filter(|days| *days > 0)
        .unwrap_or(7);
    let repo = state.repo.clone();
    match tokio::task::spawn_blocking(move || repo.prune_request_details(Duration::from_secs(retention_days as u64 * 86_400), repo.request_detail_row_cap(100_000))).await {
        Ok(Ok(result)) => (StatusCode::OK, Json(json!({"success":true,"pruned":result.total(),"byAge":result.by_age,"bySize":result.by_size}))).into_response(),
        Ok(Err(error)) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":format!("failed to prune database: {error}")}))).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":format!("failed to prune database: {error}")}))).into_response(),
    }
}

const LEDGER_DAYS_CEILING: i64 = 36500; // 100 years

#[derive(Deserialize, Default)]
struct PruneUsageRequest {
    days: Option<i64>,
    before: Option<String>,
}

fn query_value(query: &str, name: &str) -> Option<String> {
    url::form_urlencoded::parse(query.as_bytes())
        .find_map(|(key, value)| (key == name).then(|| value.into_owned()))
}

fn validate_ledger_days(days: i64) -> Result<i64, &'static str> {
    if days <= 0 {
        Err("days must be a positive integer")
    } else if days > LEDGER_DAYS_CEILING {
        Err("days exceeds the 100-year ceiling")
    } else {
        Ok(days)
    }
}

/// Turns an explicit cutoff into the "older than N days" window the repo takes; never rounds to zero.
fn days_from_before(before: &str) -> Result<i64, &'static str> {
    let when = chrono::DateTime::parse_from_rfc3339(before)
        .map(|time| time.with_timezone(&chrono::Utc))
        .or_else(|_| {
            chrono::NaiveDate::from_str(before)
                .map(|date| date.and_time(chrono::NaiveTime::MIN).and_utc())
        })
        .map_err(|_| "before must be an RFC3339 timestamp or YYYY-MM-DD date")?;
    let since = chrono::Utc::now() - when;
    if since <= chrono::Duration::zero() {
        return Err("before must be an instant in the past");
    }
    validate_ledger_days(since.num_days().max(1))
}

/// The window a request names (query first, then body); `0` means "use the configured setting".
fn requested_ledger_days(query: &str, body: &[u8]) -> Result<i64, &'static str> {
    if let Some(raw) = query_value(query, "days").filter(|raw| !raw.is_empty()) {
        return raw
            .parse::<i64>()
            .map_err(|_| "days must be a positive integer")
            .and_then(validate_ledger_days);
    }
    if let Some(raw) = query_value(query, "before").filter(|raw| !raw.is_empty()) {
        return days_from_before(&raw);
    }
    let Ok(parsed) = serde_json::from_slice::<PruneUsageRequest>(body) else {
        return Ok(0);
    };
    if let Some(days) = parsed.days {
        return validate_ledger_days(days);
    }
    match parsed.before.as_deref().filter(|raw| !raw.is_empty()) {
        Some(before) => days_from_before(before),
        None => Ok(0),
    }
}

/// `?dryRun=` only accepts the affirmative spellings.
fn is_dry_run(query: &str) -> bool {
    matches!(
        query_value(query, "dryRun").as_deref(),
        Some("1" | "true" | "yes")
    )
}

async fn prune_usage(
    State(state): State<ApiState>,
    request: axum::http::Request<axum::body::Body>,
) -> axum::response::Response {
    let params = request.uri().query().unwrap_or_default().to_owned();
    let query_dry = is_dry_run(&params);
    let bytes = match axum::body::to_bytes(request.into_body(), 4096).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"failed to read body"})),
            )
                .into_response();
        }
    };
    let mut days = match requested_ledger_days(&params, &bytes) {
        Ok(days) => days,
        Err(message) => {
            return (StatusCode::BAD_REQUEST, Json(json!({"error": message}))).into_response();
        }
    };
    if days == 0 {
        days = state
            .repo
            .get_settings_raw()
            .ok()
            .and_then(|settings| {
                settings
                    .get("usageHistoryRetentionDays")
                    .and_then(Value::as_i64)
            })
            .unwrap_or_default();
    }
    if days <= 0 {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"give ?days (or {\"days\":N}) greater than zero: to keep the ledger forever, set retention to Off instead of pruning"}))).into_response();
    }
    let retention = Duration::from_secs(days as u64 * 86_400);
    if query_dry {
        let repo = state.repo.clone();
        return match tokio::task::spawn_blocking(move || {
            repo.count_expired_usage_history(retention)
        })
        .await
        {
            Ok(Ok((count, cutoff))) => (
                StatusCode::OK,
                Json(json!({"success":true,"dryRun":true,"wouldDelete":count,"cutoff":cutoff})),
            )
                .into_response(),
            Ok(Err(error)) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":format!("failed to inspect usage history: {error}")})),
            )
                .into_response(),
            Err(error) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":format!("failed to inspect usage history: {error}")})),
            )
                .into_response(),
        };
    }
    let repo = state.repo.clone();
    match tokio::task::spawn_blocking(move || repo.prune_usage_history(retention)).await {
        Ok(Ok(result)) => (StatusCode::OK, Json(json!({"success":true,"dryRun":false,"pruned":result.rows,"carriedTokens":result.carried_tokens,"cutoff":result.cutoff}))).into_response(),
        Ok(Err(error)) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":format!("failed to prune usage history: {error}")}))).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":format!("failed to prune usage history: {error}")}))).into_response(),
    }
}

async fn vacuum(State(state): State<ApiState>) -> axum::response::Response {
    // On the usage writer's thread: rows that requests add meanwhile wait in its queue, instead of
    // giving up on a database that stays locked for longer than their patience.
    let (done, compacted) = tokio::sync::oneshot::channel();
    state.chat.usage_writer.defer(move |repo| {
        let _ = done.send(repo.vacuum_database());
    });
    match compacted.await {
        Ok(Ok(())) => {
            let repo = state.repo.clone();
            let stats = tokio::task::spawn_blocking(move || repo.get_database_stats())
                .await
                .ok()
                .and_then(Result::ok);
            (StatusCode::OK, Json(json!({"success":true,"databaseSizeBytes":stats.as_ref().map_or(0, |s| s.database_size_bytes),"reclaimableBytes":stats.as_ref().map_or(0, |s| s.reclaimable_bytes)}))).into_response()
        }
        Ok(Err(error)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":format!("failed to vacuum database: {error}")})),
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":format!("failed to vacuum database: {error}")})),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, SecondsFormat, Utc};

    use super::*;

    // go: internal/handlers/dashboard/usage_retention_test.go::TestRequestedLedgerDays
    #[test]
    fn requested_ledger_days_cases() {
        let cases: [(&str, &str, Result<i64, &str>); 12] = [
            ("days=90", "", Ok(90)),
            ("days=0", "", Err("positive")),
            ("days=-5", "", Err("positive")),
            ("days=abc", "", Err("positive")),
            ("days=999999", "", Err("ceiling")),
            ("days=36500", "", Ok(36500)),
            ("", r#"{"days":45}"#, Ok(45)),
            ("", r#"{"days":0}"#, Err("positive")),
            ("", "", Ok(0)),
            ("", "{}", Ok(0)),
            ("days=10", r#"{"days":99}"#, Ok(10)),
            ("", "not json", Ok(0)),
        ];
        for (query, body, want) in cases {
            let got = requested_ledger_days(query, body.as_bytes());
            match want {
                Ok(days) => assert_eq!(got, Ok(days), "{query} {body}"),
                Err(needle) => assert!(
                    got.is_err_and(|message| message.contains(needle)),
                    "{query} {body}: {got:?}"
                ),
            }
        }
    }

    // go: internal/handlers/dashboard/usage_retention_test.go::TestDaysFromBefore
    #[test]
    fn days_from_before_cases() {
        let now = Utc::now();
        assert_eq!(
            days_from_before(&(now - Duration::days(40)).format("%Y-%m-%d").to_string()),
            Ok(40)
        );
        assert_eq!(
            days_from_before(
                &(now - Duration::hours(72)).to_rfc3339_opts(SecondsFormat::Secs, true)
            ),
            Ok(3)
        );
        // a window must never round to the "not configured" zero
        assert_eq!(
            days_from_before(
                &(now - Duration::hours(1)).to_rfc3339_opts(SecondsFormat::Secs, true)
            ),
            Ok(1)
        );
        assert!(
            days_from_before(
                &(now + Duration::hours(48)).to_rfc3339_opts(SecondsFormat::Secs, true)
            )
            .is_err()
        );
        assert!(days_from_before("last tuesday").is_err());
        assert!(days_from_before("1800-01-01").is_err());
    }

    // go: internal/handlers/dashboard/usage_retention_test.go::TestIsDryRun
    #[test]
    fn is_dry_run_only_accepts_affirmative_spellings() {
        for (query, want) in [
            ("", false),
            ("dryRun=1", true),
            ("dryRun=true", true),
            ("dryRun=yes", true),
            ("dryRun=0", false),
            ("dryRun=false", false),
            ("dryRun=", false),
        ] {
            assert_eq!(is_dry_run(query), want, "{query}");
        }
    }
}
