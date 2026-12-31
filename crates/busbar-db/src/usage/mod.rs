//! Usage history, request details, quota accounting, retention, and analytics.

mod activity;
mod by_run;
mod cache;
mod daily;
mod details;
mod compression;
mod evals;
mod group;
mod provider_quota;
mod read;
mod retention;
mod write;
mod writer;

use crate::SqlExt;
use chrono::{SecondsFormat, Utc};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::time::Duration;

pub(crate) const RETENTION_CHUNK_SIZE: usize = 5_000;
pub(crate) fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}
pub(crate) fn now_millis() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}
pub(crate) fn ledger_cutoff(retention: Duration) -> String {
    (Utc::now() - chrono::Duration::from_std(retention).unwrap_or_default())
        .to_rfc3339_opts(SecondsFormat::Secs, true)
}
pub(crate) fn table_exists(c: &Connection, table: &str) -> busbar_core::Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
        [table],
        |r| r.get(0),
    )
    .db()
}
pub(crate) fn mask_api_key(raw: &str) -> String {
    let s = raw.trim();
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 8 {
        "***".into()
    } else {
        format!(
            "{}***{}",
            chars[..8].iter().collect::<String>(),
            chars[chars.len() - 4..].iter().collect::<String>()
        )
    }
}
pub(crate) fn extract_cached_tokens(raw: &str) -> i64 {
    let Ok(v) = serde_json::from_str::<Value>(raw) else {
        return 0;
    };
    for p in [
        "cached_tokens",
        "cache_read_input_tokens",
        "prompt_tokens_details.cached_tokens",
        "input_tokens_details.cached_tokens",
        "prompt_eval_cached_count",
    ] {
        if let Some(n) = p
            .split('.')
            .try_fold(&v, |v, k| v.get(k))
            .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
            .filter(|n| *n >= 0)
        {
            return n;
        }
    }
    0
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn merge_daily(
    data: &mut Value,
    provider: &str,
    model: &str,
    endpoint: &str,
    connection: &str,
    api_key: &str,
    prompt: i64,
    completion: i64,
    cached: i64,
    cost: f64,
) {
    fn add(o: &mut Value, k: &str, n: i64) {
        o[k] = json!(o[k].as_i64().unwrap_or(0) + n);
    }
    fn addf(o: &mut Value, k: &str, n: f64) {
        o[k] = json!(o[k].as_f64().unwrap_or(0.0) + n);
    }
    add(data, "requests", 1);
    add(data, "promptTokens", prompt);
    add(data, "completionTokens", completion);
    add(data, "cachedTokens", cached);
    addf(data, "cost", cost);
    add(data, "totalPromptTokens", prompt);
    add(data, "totalCompletionTokens", completion);
    add(data, "totalRequests", 1);
    let p = &mut data["byProvider"][provider];
    add(p, "requests", 1);
    add(p, "promptTokens", prompt);
    add(p, "completionTokens", completion);
    add(p, "cachedTokens", cached);
    addf(p, "cost", cost);
    let mk = format!("{model}|{provider}");
    let m = &mut data["byModel"][mk];
    add(m, "requests", 1);
    add(m, "promptTokens", prompt);
    add(m, "completionTokens", completion);
    add(m, "cachedTokens", cached);
    addf(m, "cost", cost);
    if m["rawModel"].is_null() {
        m["rawModel"] = json!(model);
    }
    if m["provider"].is_null() {
        m["provider"] = json!(provider);
    }
    let ak = mask_api_key(api_key);
    let ak = if ak == "***" && api_key.is_empty() {
        "local-no-key".to_owned()
    } else {
        ak
    };
    let a = &mut data["byApiKey"][format!("{ak}|{model}|{provider}")];
    add(a, "requests", 1);
    add(a, "promptTokens", prompt);
    add(a, "completionTokens", completion);
    add(a, "cachedTokens", cached);
    addf(a, "cost", cost);
    a["rawModel"] = json!(model);
    a["provider"] = json!(provider);
    a["apiKey"] = json!(ak);
    let e = &mut data["byEndpoint"][format!("{endpoint}|{model}|{provider}")];
    add(e, "requests", 1);
    add(e, "promptTokens", prompt);
    add(e, "completionTokens", completion);
    add(e, "cachedTokens", cached);
    addf(e, "cost", cost);
    if e["endpoint"].is_null() {
        e["endpoint"] = json!(endpoint);
    }
    if e["rawModel"].is_null() {
        e["rawModel"] = json!(model);
    }
    if e["provider"].is_null() {
        e["provider"] = json!(provider);
    }
    if !connection.is_empty() {
        let a = &mut data["byAccount"][connection];
        add(a, "requests", 1);
        add(a, "promptTokens", prompt);
        add(a, "completionTokens", completion);
        add(a, "cachedTokens", cached);
        addf(a, "cost", cost);
        if a["rawModel"].is_null() {
            a["rawModel"] = json!(model);
        }
        if a["provider"].is_null() {
            a["provider"] = json!(provider);
        }
    }
    let p = &mut data["providers"][provider];
    add(p, "promptTokens", prompt);
    add(p, "completionTokens", completion);
    add(p, "requests", 1);
    let m = &mut p["models"][model];
    add(m, "promptTokens", prompt);
    add(m, "completionTokens", completion);
    add(m, "requests", 1);
}

pub use activity::{
    ActivityEvent, NewActivity, RecentUsageRow, RequestError, RequestLogFilter, RequestLogRow,
    LogCandidate, LogSearch,
    TimelineRow, first_in_window, push_request_error, request_errors_since,
};
pub use daily::{
    DailyApiKeyBucket, DailyBucket, DailyIncrement, DailyModel, DailyModelBucket,
    DailyProviderBlock, DailyUsageRow, daily_usage_db_reads, drop_daily_usage_memo,
    read_daily_usage_for_update, set_daily_usage_memo_ttl, upsert_daily_usage,
    upsert_daily_usage_error, FailedCalls,
};
pub use details::DetailRow;
pub use read::DetailOwner;
pub use by_run::UsageByRunRow;
pub use cache::{CacheTrendPoint, PromptCacheMetrics, PromptCacheStats};
pub use compression::{
    CompressionAnalyticsRecord, CompressionAnalyticsSummary, CompressionHourBucket,
    CompressionModeStats, CompressionModelStats, CompressionProviderStats,
    CompressionRTKCategoryStats, CompressionRealUsage, CompressionTopSaver, PriceFn,
    backfill_compression_analytics, classify_historical_mode,
};
pub use evals::{
    EVAL_CASE_STRATEGIES, EvalCase, EvalCaseExpected, EvalCaseInput, EvalCaseResult, EvalMessage,
    EvalRun, EvalSuite, valid_eval_case_strategy,
};
pub(crate) use group::key_hour_triggers_sql;
pub use group::{UsageClientKeyModelRow, UsageClientKeyRow, UsageGroupRow};
pub use read::{ModelLatencyAgg, RequestDetailPerfRow, UsageOwner, UsageRank};
pub use retention::{DatabaseStats, LedgerPruneResult, PruneResult};
pub use write::{
    DEFAULT_REQUEST_DETAIL_RETENTION, DailyUsageWrite, RequestDetailListRow, RequestDetailWrite,
    UsageBundleWrite, UsageChartRow, UsageDailyRow, UsageHistoryRow, UsageHistoryWrite,
    UsageWindow,
};
pub use writer::UsageWriter;

#[cfg(test)]
mod tests;
