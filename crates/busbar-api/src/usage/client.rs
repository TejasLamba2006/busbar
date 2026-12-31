//! The usage pages of a signed-in client: every figure is folded from the ledger rows its own key
//! made. The daily rollups and the live tracker describe everyone, so neither is read.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Days, Local, NaiveDate, SecondsFormat, Utc};
use busbar_auth::client_routes::{ClientSession, Principal};
use busbar_db::{
    repo::{ApiKey, Repo},
    usage::{DetailOwner, UsageHistoryRow},
};
use serde_json::{Value, json};

use super::{
    chart::{ChartBucket, fold_hourly_row},
    history::stats_api_key_mask,
    period::{ALL_USAGE_DAYS, UsagePeriod},
    stats::{UsageStatsResponse, UsageStatsViews, apply_raw_aggregate, apply_usage_stats_totals},
    window_cache::RawAggregate,
};
use crate::ApiState;

/// The ids of the client's connections, mapped to the names its pages show.
pub(super) fn owned_names(
    state: &ApiState,
    session: &ClientSession,
) -> busbar_core::Result<HashMap<String, String>> {
    let rows = crate::providers::visible_connections(state, &Principal::Client(session.clone()))?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let name = row.name.filter(|name| !name.is_empty()).or(row.email);
            (row.id.clone(), name.unwrap_or(row.id))
        })
        .collect())
}

pub(super) fn detail_owner(session: &ClientSession, owned: &HashMap<String, String>) -> DetailOwner {
    DetailOwner {
        key_id: session.key_id.clone(),
        connections: owned.keys().cloned().collect(),
    }
}

/// Takes out of a row what is the operator's: which connection served it, and the id of a custom
/// provider, which shows as the prefix the client writes in the model name.
pub(super) fn hide_operators(
    provider: &mut String,
    connection_id: &mut String,
    prefixes: &HashMap<String, String>,
    owned: &HashMap<String, String>,
) {
    if let Some(prefix) = prefixes.get(provider) {
        provider.clone_from(prefix);
    }
    if !owned.contains_key(connection_id) {
        connection_id.clear();
    }
}

fn key_row(repo: &Repo, session: &ClientSession) -> busbar_core::Result<ApiKey> {
    repo.get_api_key_by_id(&session.key_id)?
        .ok_or_else(|| busbar_core::Error::NotFound("api key".into()))
}

fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// The UTC midnight that opens a window of `days` calendar days ending today.
fn days_back(days: i64) -> String {
    let first = Utc::now()
        .date_naive()
        .checked_sub_days(Days::new(u64::try_from(days.min(ALL_USAGE_DAYS) - 1).unwrap_or(0)));
    first.map_or_else(String::new, |day| day.format("%Y-%m-%dT00:00:00Z").to_string())
}

fn rows_since(repo: &Repo, session: &ClientSession, since: &str) -> busbar_core::Result<(ApiKey, Vec<UsageHistoryRow>)> {
    let key = key_row(repo, session)?;
    let owner = repo.usage_owner(&key)?;
    let rows = repo.get_usage_history_of(&owner, since)?;
    Ok((key, rows))
}

pub(super) fn stats(
    state: &ApiState,
    session: &ClientSession,
    window: &UsagePeriod,
    views: UsageStatsViews,
) -> busbar_core::Result<Value> {
    let since = match window.since {
        Some(since) => stamp(since),
        None if window.days > 0 => days_back(window.days),
        None => String::new(),
    };
    let connections = owned_names(state, session)?;
    let prefixes = state.repo.get_provider_node_prefix_map()?;
    let (key, rows) = rows_since(&state.repo, session, &since)?;
    // The ledger's `apiKey` is the upstream credential; a client is shown its own key instead.
    let shown = stats_api_key_mask(&key.key);
    let shown = if key.key.starts_with('\0') { "your key".to_owned() } else { shown };
    let mut agg = RawAggregate::new();
    for mut row in rows {
        row.api_key.clone_from(&shown);
        hide_operators(&mut row.provider, &mut row.connection_id, &prefixes, &connections);
        agg.fold_row(&row);
    }
    let names = HashMap::from([(shown, session.email.clone())]);
    let mut resp = UsageStatsResponse::default();
    apply_raw_aggregate(&mut resp, &agg, &HashMap::new(), &connections, &names, views);
    resp.total_errors = state.repo.count_request_errors_of(&detail_owner(session, &connections), &since)?;
    apply_usage_stats_totals(&mut resp);
    let mut payload = serde_json::to_value(&resp)?;
    payload["isClientSession"] = json!(true);
    Ok(payload)
}

/// The chart of the client's rows; `kind` and `count` as [`super::period::parse_chart_period`].
pub(super) fn chart(
    repo: &Repo,
    session: &ClientSession,
    kind: &str,
    count: i64,
) -> busbar_core::Result<Vec<ChartBucket>> {
    let now = Local::now();
    let hours = usize::try_from(count).unwrap_or(0);
    let hour_start = match kind {
        "today" => Some(super::chart::today_start(now)),
        "24h" | "hourly" => Some(now - chrono::Duration::hours(count)),
        _ => None,
    };
    let count = if kind == "month" { i64::from(chrono::Datelike::day(&now)) } else { count };
    let since = match hour_start {
        Some(start) => stamp(start.with_timezone(&Utc)),
        None if count > 0 => days_back(count),
        None => String::new(),
    };
    let key = key_row(repo, session)?;
    let owner = repo.usage_owner(&key)?;
    match hour_start {
        Some(start) => {
            let mut buckets: Vec<ChartBucket> = (0..hours)
                .map(|i| ChartBucket {
                    label: (start + chrono::Duration::hours(i as i64))
                        .format("%H:%M")
                        .to_string(),
                    ..ChartBucket::default()
                })
                .collect();
            repo.for_each_usage_chart_of(&owner, &since, |row| {
                fold_hourly_row(&mut buckets, &row, &start);
            })?;
            Ok(buckets)
        }
        None => {
            let today = Utc::now().date_naive();
            let mut by_day = BTreeMap::<NaiveDate, ChartBucket>::new();
            repo.for_each_usage_chart_of(&owner, &since, |row| {
                let Some(day) = row
                    .timestamp
                    .get(..10)
                    .and_then(|date| NaiveDate::parse_from_str(date, "%Y-%m-%d").ok())
                else {
                    return;
                };
                let bucket = by_day.entry(day).or_insert_with(|| ChartBucket {
                    label: day.format("%b %-d").to_string(),
                    ..ChartBucket::default()
                });
                let tokens = row.prompt_tokens + row.completion_tokens;
                bucket.tokens += tokens;
                bucket.cost += row.cost;
                bucket.add_family(&row.model, tokens, row.cost);
            })?;
            let count = if count > 0 {
                count.min(ALL_USAGE_DAYS)
            } else {
                let first = by_day.keys().next().copied().unwrap_or(today);
                ((today - first).num_days() + 1).max(1)
            };
            let first = today - chrono::Duration::days(count - 1);
            let mut buckets = Vec::with_capacity(count as usize);
            for index in 0..count {
                let day = first + chrono::Duration::days(index);
                let mut bucket = by_day.remove(&day).unwrap_or_else(|| ChartBucket {
                    label: day.format("%b %-d").to_string(),
                    ..ChartBucket::default()
                });
                bucket.label = day.format("%b %-d").to_string();
                buckets.push(bucket);
            }
            Ok(buckets)
        }
    }
}

