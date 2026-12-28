//! `GET /api/usage/chart` (Go `handlers/usage_chart.go`): the time series the
//! Overview chart draws. It folds usage rows into hour or UTC-day buckets while
//! the database cursor is active, without retaining the history rows.

use std::collections::{BTreeMap, HashMap};

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, SecondsFormat, TimeZone, Utc};
use busbar_auth::client_routes::Principal;
use busbar_db::{repo::Repo, usage::UsageChartRow};
use serde::{Deserialize, Serialize};

use super::{
    history::{PeriodQuery, api_error},
    period::{ALL_USAGE_DAYS, parse_chart_period},
};
use crate::ApiState;

/// One point of the usage chart. `by_model` and `cost_by_model` are the
/// per-family splits the stacked area chart draws.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChartBucket {
    pub label: String,
    pub tokens: i64,
    pub cost: f64,
    pub by_model: BTreeMap<String, i64>,
    pub cost_by_model: BTreeMap<String, f64>,
}

impl ChartBucket {
    pub(super) fn add_family(&mut self, model: &str, tokens: i64, cost: f64) {
        let family = model_family_name(model);
        if cost != 0.0 {
            *self.cost_by_model.entry(family.clone()).or_default() += cost;
        }
        if tokens != 0 {
            *self.by_model.entry(family).or_default() += tokens;
        }
    }
}

/// Opaque or proprietary codenames and the product family they belong to.
const CODENAME_FAMILIES: [(&str, &str); 11] = [
    ("qmodel", "qwen"),
    ("qfmodel", "qwen"),
    ("qwq", "qwen"),
    ("dmodel", "deepseek"),
    ("dfmodel", "deepseek"),
    ("kmodel", "kimi"),
    ("gmodel", "glm"),
    ("gfm", "glm"),
    ("mmodel", "minimax"),
    ("ultimate", "claude"),
    ("performance", "claude"),
];

/// Reduces a model id to its chart family: strip a provider prefix, fold known
/// codenames, drop a trailing version run from the first hyphen segment
/// (`gpt-5.6-sol` becomes `gpt`), and classify custom-channel uuid prefixes as
/// `other`.
pub fn model_family_name(model: &str) -> String {
    let raw = model.trim();
    if raw.is_empty() {
        return "unknown".into();
    }
    let raw = raw.rsplit('/').next().unwrap_or(raw);
    let lower = raw.to_lowercase();
    if has_hex_prefix(&lower, 8) {
        return "other".into();
    }
    for (name, family) in CODENAME_FAMILIES {
        if lower.starts_with(name) {
            return family.into();
        }
    }
    let first = lower.split('-').next().unwrap_or("");
    if first.is_empty() {
        return "other".into();
    }
    let stripped = first.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    let stripped = if stripped.is_empty() { first } else { stripped };
    if stripped == "stepaudio" {
        return "step".into();
    }
    stripped.into()
}

/// At least `n` leading hex characters: the shape of a custom-channel uuid.
fn has_hex_prefix(s: &str, n: usize) -> bool {
    let mut count = 0;
    for c in s.chars() {
        if count == n {
            return true;
        }
        if !matches!(c, '0'..='9' | 'a'..='f') {
            return false;
        }
        count += 1;
    }
    count == n
}

/// Keeps the top families by period total and folds the rest into `other`, so
/// the legend stays bounded.
pub fn finalize_chart_buckets(buckets: &mut [ChartBucket], max_families: usize) {
    fold_small_families(buckets, max_families, |bucket| &mut bucket.by_model);
    fold_small_families(buckets, max_families, |bucket| &mut bucket.cost_by_model);
}

fn fold_small_families<T: Copy + Default + PartialOrd + std::ops::AddAssign>(
    buckets: &mut [ChartBucket],
    max_families: usize,
    split: fn(&mut ChartBucket) -> &mut BTreeMap<String, T>,
) {
    let mut totals: HashMap<String, T> = HashMap::new();
    for bucket in buckets.iter_mut() {
        for (family, amount) in split(bucket) {
            *totals.entry(family.clone()).or_default() += *amount;
        }
    }
    let mut ranked: Vec<(String, T)> = totals.into_iter().collect();
    ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    ranked.truncate(max_families);
    for bucket in buckets {
        let split = split(bucket);
        for (family, amount) in std::mem::take(split) {
            let kept = ranked.iter().any(|(name, _)| *name == family);
            let key = if kept { family } else { "other".into() };
            *split.entry(key).or_default() += amount;
        }
    }
}

/// The UTC calendar key of a timestamp. `usageDaily` rows are keyed by UTC day,
/// so the chart buckets by UTC too.
pub fn day_key_for<Tz: TimeZone>(at: &DateTime<Tz>) -> String {
    at.with_timezone(&Utc).format("%Y-%m-%d").to_string()
}

/// `count` one-hour buckets from raw history rows, labelled in `start`'s zone.
pub fn hourly_chart_buckets<Tz: TimeZone>(
    repo: &Repo,
    start: DateTime<Tz>,
    count: usize,
) -> Vec<ChartBucket>
where
    Tz::Offset: std::fmt::Display,
{
    let since = start.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::AutoSi, true);
    let mut buckets: Vec<ChartBucket> = (0..count)
        .map(|i| ChartBucket {
            label: (start.clone() + Duration::hours(i as i64)).format("%H:%M").to_string(),
            ..ChartBucket::default()
        })
        .collect();
    if repo
        .for_each_usage_history_chart_since(&since, |row| {
            fold_hourly_row(&mut buckets, &row, &start);
        })
        .is_err()
    {
        for bucket in &mut buckets {
            bucket.tokens = 0;
            bucket.cost = 0.0;
            bucket.by_model.clear();
            bucket.cost_by_model.clear();
        }
    }
    buckets
}

pub(super) fn fold_hourly_row<Tz: TimeZone>(
    buckets: &mut [ChartBucket],
    row: &UsageChartRow,
    start: &DateTime<Tz>,
) {
    let Ok(at) = DateTime::parse_from_rfc3339(&row.timestamp) else {
        return;
    };
    // Go integer division truncates toward zero.
    let index = (at.with_timezone(&Utc) - start.with_timezone(&Utc)).num_milliseconds() / 3_600_000;
    let Some(bucket) = usize::try_from(index).ok().and_then(|i| buckets.get_mut(i)) else {
        return;
    };
    let tokens = row.prompt_tokens + row.completion_tokens;
    bucket.tokens += tokens;
    bucket.cost += row.cost;
    bucket.add_family(&row.model, tokens, row.cost);
}


/// One bucket per UTC calendar day ending today. Totals come from the rollup; the
/// per-family split from a range scan of raw history over the same window.
/// `count == 0` means every recorded day. `None` is a failed rollup read.
pub fn daily_chart_buckets<Tz: TimeZone>(
    repo: &Repo,
    now: DateTime<Tz>,
    count: i64,
) -> Option<Vec<ChartBucket>> {
    let day_rows = repo.get_usage_daily_range(ALL_USAGE_DAYS).ok()?;
    let utc_now = now.with_timezone(&Utc);
    let mut count = count;
    if count == 0 {
        let earliest = NaiveDate::parse_from_str(&day_rows.last()?.date_key, "%Y-%m-%d").ok()?;
        count = ((utc_now.date_naive() - earliest).num_days() + 1).max(1);
    }
    // The ledger keys days in UTC, so the calendar is UTC: deriving days from the
    // local now would shift the newest label and start the family range at now's
    // time-of-day, dropping rows recorded earlier that day.
    let first_day = utc_now.date_naive() - Duration::days(count - 1);
    let mut index = HashMap::new();
    let mut buckets = Vec::with_capacity(count as usize);
    for i in 0..count {
        let day = first_day + Duration::days(i);
        index.insert(day.format("%Y-%m-%d").to_string(), i as usize);
        buckets.push(ChartBucket {
            label: day.format("%b %-d").to_string(),
            ..ChartBucket::default()
        });
    }
    for row in &day_rows {
        let Some(&i) = index.get(&row.date_key) else {
            continue;
        };
        let Ok(data) = serde_json::from_str::<serde_json::Value>(&row.data) else {
            continue;
        };
        let number = |key: &str| data.get(key).and_then(serde_json::Value::as_f64).unwrap_or(0.0);
        buckets[i].tokens = number("promptTokens") as i64 + number("completionTokens") as i64;
        buckets[i].cost = number("cost");
    }
    let range_start = first_day.and_hms_opt(0, 0, 0)?.and_utc();
    if repo
        .for_each_usage_history_chart_since(
            &range_start.to_rfc3339_opts(SecondsFormat::AutoSi, true),
            |row| {
                let Ok(at) = DateTime::parse_from_rfc3339(&row.timestamp) else {
                    return;
                };
                let Some(&i) = index.get(&day_key_for(&at)) else {
                    return;
                };
                buckets[i].add_family(
                    &row.model,
                    row.prompt_tokens + row.completion_tokens,
                    row.cost,
                );
            },
        )
        .is_err()
    {
        for bucket in &mut buckets {
            bucket.by_model.clear();
            bucket.cost_by_model.clear();
        }
    }
    Some(buckets)
}

/// Local midnight of `now`'s day.
pub(super) fn today_start(now: DateTime<Local>) -> DateTime<Local> {
    now.date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|wall| now.timezone().from_local_datetime(&wall).earliest())
        .unwrap_or(now)
}

pub(super) async fn usage_chart(
    State(state): State<ApiState>,
    principal: Principal,
    Query(query): Query<PeriodQuery>,
) -> Response {
    super::blocking(move || usage_chart_response(&state, &principal, &query)).await
}

fn usage_chart_response(state: &ApiState, principal: &Principal, query: &PeriodQuery) -> Response {
    let (kind, count) = parse_chart_period(query.period.as_deref().unwrap_or(""));
    if let Principal::Client(session) = principal {
        return match super::client::chart(&state.repo, session, kind, count) {
            Ok(mut buckets) => {
                finalize_chart_buckets(&mut buckets, 7);
                Json(buckets).into_response()
            }
            Err(error) => api_error(StatusCode::INTERNAL_SERVER_ERROR, error),
        };
    }
    let now = Local::now();
    let hours = |count: i64| usize::try_from(count).unwrap_or(0);
    let buckets = match kind {
        "today" => Some(hourly_chart_buckets(&state.repo, today_start(now), hours(count))),
        "24h" | "hourly" => Some(hourly_chart_buckets(
            &state.repo,
            now - Duration::hours(count),
            hours(count),
        )),
        // One bucket per day elapsed in the calendar month, including today.
        "month" => daily_chart_buckets(&state.repo, now, i64::from(now.day())),
        _ => daily_chart_buckets(&state.repo, now, count),
    };
    let Some(mut buckets) = buckets else {
        // Go writes a nil slice as `null`.
        return Json(serde_json::Value::Null).into_response();
    };
    finalize_chart_buckets(&mut buckets, 7);
    Json(buckets).into_response()
}

#[cfg(test)]
mod go_tests {
    use super::*;

    // go: internal/handlers/usage_chart_test.go::TestModelFamilyName
    #[test]
    fn go_model_family_name() {
        for (model, expected) in [
            ("openai/gpt-5", "gpt"),
            ("gpt-5.6-sol", "gpt"),
            ("qwen3.8-flash", "qwen"),
            ("qfmodel", "qwen"),
            ("dfmodel", "deepseek"),
            ("stepaudio-tts", "step"),
            ("85d2a64e-abc:custom", "other"),
            ("", "unknown"),
        ] {
            assert_eq!(model_family_name(model), expected, "{model}");
        }
    }

    // go: internal/handlers/usage_chart_test.go::TestParseChartPeriod
    #[test]
    fn go_parse_chart_period() {
        for (input, kind, count) in [
            ("today", "today", 24),
            ("24h", "24h", 24),
            ("30d", "daily", 30),
            ("60d", "daily", 60),
            ("all", "all", 0),
            ("bogus", "daily", 7),
            ("12h", "hourly", 12),
            ("14d", "daily", 14),
        ] {
            assert_eq!(parse_chart_period(input), (kind, count), "{input}");
        }
    }

    // go: internal/handlers/usage_chart_test.go::TestFinalizeChartBuckets
    #[test]
    fn go_finalize_chart_buckets() {
        let mut buckets = [
            ChartBucket { label: "a".into(), by_model: BTreeMap::from([("gpt".into(), 100), ("extra-a".into(), 1)]), ..Default::default() },
            ChartBucket { label: "b".into(), by_model: BTreeMap::from([("gpt".into(), 50), ("extra-b".into(), 2)]), ..Default::default() },
        ];
        finalize_chart_buckets(&mut buckets, 1);
        assert_eq!(buckets[0].by_model["gpt"], 100);
        assert_eq!(buckets[0].by_model["other"], 1);
        assert_eq!(buckets[1].by_model["other"], 2);
    }

    #[test]
    fn cost_is_split_by_family_on_its_own_ranking() {
        let mut bucket = ChartBucket::default();
        bucket.add_family("gpt-5", 1000, 0.1);
        bucket.add_family("claude-opus-5", 10, 4.0);
        let mut buckets = [bucket];
        finalize_chart_buckets(&mut buckets, 1);
        assert_eq!(buckets[0].by_model, BTreeMap::from([("gpt".into(), 1000), ("other".into(), 10)]));
        assert_eq!(buckets[0].cost_by_model, BTreeMap::from([("claude".into(), 4.0), ("other".into(), 0.1)]));
    }

    /// Go `setupChartTestDB`: yesterday's rollup plus one raw history row.
    fn chart_repo() -> (tempfile::TempDir, Repo) {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = busbar_db::Db::open(dir.path().join("chart.sqlite")).expect("db");
        busbar_db::schema::ensure_core_schema(&db).expect("schema");
        let repo = Repo::new(db);
        let yesterday = (Utc::now() - Duration::days(1)).format("%Y-%m-%d").to_string();
        repo.upsert_usage_daily(&yesterday, r#"{"promptTokens":1000,"completionTokens":500,"cost":1.5}"#)
            .expect("seed usageDaily");
        repo.insert_usage_history(&busbar_db::usage::UsageHistoryWrite {
            provider: "openai".into(),
            model: "gpt-5".into(),
            connection_id: "conn-1".into(),
            api_key: "sk-1".into(),
            endpoint: "/v1/chat/completions".into(),
            prompt_tokens: 100,
            completion_tokens: 50,
            cost: 1.5,
            status: "ok".into(),
            tokens: "{}".into(),
            meta: "{}".into(),
            ..busbar_db::usage::UsageHistoryWrite::default()
        })
        .expect("seed usageHistory");
        (dir, repo)
    }

    fn seed_history_at(repo: &Repo, timestamp: &str) {
        repo.db()
            .with(|conn| {
                conn.execute(
                    "INSERT INTO usageHistory (timestamp, provider, model, connectionId, apiKey, clientKey, endpoint, promptTokens, completionTokens, cost, status, tokens, meta) VALUES (?, 'openai', 'gpt-5', 'conn-1', 'sk-1', '', '/v1/chat/completions', 100, 50, 1.5, 'ok', '{}', '{}')",
                    [timestamp],
                )
                .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
                Ok(())
            })
            .expect("seed history");
    }

    // go: internal/handlers/usage_chart_test.go::TestDailyChartBucketsAll
    #[test]
    fn go_daily_chart_buckets_all() {
        let (_dir, repo) = chart_repo();
        let buckets = daily_chart_buckets(&repo, Utc::now(), 0).expect("rollup read");
        assert!(buckets.len() >= 2, "all-period must cover both seeded days, got {} buckets", buckets.len());
    }

    // Every stored row lands in same UTC hour regardless of the start zone's label offset.
    #[test]
    fn streamed_hourly_buckets_match_expected_rows_across_timezones() {
        let (_dir, repo) = chart_repo();
        for timestamp in [
            "2026-06-01T00:00:00Z",
            "2026-06-01T05:00:00Z",
            "2026-06-01T23:59:59Z",
            "2026-06-02T00:00:00Z",
        ] {
            seed_history_at(&repo, timestamp);
        }
        let utc_start = Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap();
        let zone = chrono::FixedOffset::east_opt(9 * 3600).unwrap();
        let offset_start = zone.with_ymd_and_hms(2026, 6, 1, 9, 0, 0).unwrap();
        let west = chrono::FixedOffset::west_opt(5 * 3600).unwrap();
        let west_start = west.with_ymd_and_hms(2026, 5, 31, 19, 0, 0).unwrap();
        let utc_buckets = hourly_chart_buckets(&repo, utc_start, 24);
        let offset_buckets = hourly_chart_buckets(&repo, offset_start, 24);
        let west_buckets = hourly_chart_buckets(&repo, west_start, 24);
        assert_eq!(utc_buckets[0].tokens, 150);
        assert_eq!(utc_buckets[5].tokens, 150);
        assert_eq!(utc_buckets[23].tokens, 150);
        assert_eq!(offset_buckets[23].tokens, 150);
        assert_eq!(west_buckets[23].tokens, 150);
    }

    #[test]
    fn go_daily_chart_buckets_utc_labels() {
        let (_dir, repo) = chart_repo();
        // now = 2026-06-02 01:30 in UTC+9 == 2026-06-01 16:30 UTC. The ledger keys its daily
        // rollup by UTC date, so "today" for the data is 2026-06-01 while the local date is 06-02.
        let zone = chrono::FixedOffset::east_opt(9 * 3600).expect("zone");
        let now = zone.with_ymd_and_hms(2026, 6, 2, 1, 30, 0).unwrap();
        let want_key = day_key_for(&now);
        assert_eq!(want_key, "2026-06-01");
        repo.upsert_usage_daily(&want_key, r#"{"promptTokens":1000,"completionTokens":500,"cost":1.5}"#)
            .expect("seed daily");
        seed_history_at(&repo, "2026-06-01T05:00:00Z");

        let buckets = daily_chart_buckets(&repo, now, 7).expect("buckets");
        assert_eq!(buckets.len(), 7);
        let last = buckets.last().expect("newest bucket");
        let want_label = NaiveDate::parse_from_str(&want_key, "%Y-%m-%d").unwrap().format("%b %-d").to_string();
        assert_eq!(
            last.label, want_label,
            "the label is local ({}) while the data is keyed by UTC day",
            now.format("%b %-d")
        );
        assert_eq!(last.tokens, 1500, "newest bucket tokens, want the seeded 1500 (UTC day {want_key} rollup)");
        assert_eq!(last.by_model["gpt"], 150, "newest bucket gpt family");

        // First bucket: the oldest UTC day of the window is 2026-05-26 (six days before the newest
        // key at the same UTC time-of-day 16:30Z).
        let first_key = day_key_for(&(now - Duration::days(6)));
        assert_eq!(first_key, "2026-05-26");
        repo.upsert_usage_daily(&first_key, r#"{"promptTokens":1000,"completionTokens":500,"cost":1.5}"#)
            .expect("seed first daily");
        // A row at 05:00Z on that day: inside the window, before the range start (16:30Z) the code
        // would derive from now's time-of-day.
        seed_history_at(&repo, &format!("{first_key}T05:00:00Z"));

        let buckets = daily_chart_buckets(&repo, now, 7).expect("buckets");
        let first = &buckets[0];
        assert_eq!(first.tokens, 1500, "first bucket tokens, want the seeded 1500 (UTC day {first_key} rollup)");
        assert_eq!(
            first.by_model["gpt"], 150,
            "first bucket gpt family: the family range must start at UTC midnight of {first_key}, not at now's time-of-day"
        );
    }
}
