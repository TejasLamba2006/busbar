//! Memoised raw-history aggregate for a sub-day usage window (Go
//! `handlers/usage_window_cache.go`).
//!
//! The dashboard polls `/api/usage/stats` every five seconds, and a `24h` window
//! holds tens of thousands of rows after a day of traffic. The aggregate for a
//! window is built once and then advanced from a delta: the newest timestamp is a
//! covering-index seek, only rows newer than it are folded in, and rows that aged
//! out of a sliding window are subtracted again.
//!
//! Correctness rests on four properties:
//! - timestamps are fixed-format UTC RFC 3339, so text order is time order and a
//!   `(since, until]` range neither drops nor repeats a row;
//! - an entry is keyed by the window's shape and tracks its own lower bound, so a
//!   cached aggregate never outlives the window it describes;
//! - folding runs oldest-first and unfolding newest-first, the exact reverse,
//!   because float addition is not associative and a drifting cost total reads as
//!   a billing error;
//! - a watermark that moves backwards means the history was truncated, restored
//!   or replaced, so that entry is rebuilt rather than advanced.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

use chrono::SecondsFormat;
use busbar_core::Result;
use busbar_db::{repo::Repo, usage::UsageHistoryRow};
use serde_json::Value;

use super::period::UsagePeriod;

/// How long an untouched entry is served.
const USAGE_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
/// Entries are dropped wholesale at the cap: the working set is tiny and a miss
/// merely costs what the handler cost before the cache existed.
const USAGE_CACHE_MAX_ENTRIES: usize = 32;

/// The numeric part of one bucket.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawTotals {
    pub requests: i64,
    pub errors: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cost: f64,
    pub last_used: String,
}

fn is_failure(status: &str) -> bool {
    !matches!(status, "ok" | "success" | "")
}

impl RawTotals {
    fn add(&mut self, row: &UsageHistoryRow, prompt: i64, completion: i64, cached: i64) {
        if row.status == "canceled" {
            return;
        }
        self.requests += 1;
        if is_failure(&row.status) {
            self.errors += 1;
        }
        self.prompt_tokens += prompt;
        self.completion_tokens += completion;
        self.cached_tokens += cached;
        self.cost += row.cost;
        if row.timestamp > self.last_used {
            self.last_used.clone_from(&row.timestamp);
        }
    }

    fn subtract(&mut self, row: &UsageHistoryRow, prompt: i64, completion: i64, cached: i64) {
        if row.status == "canceled" {
            return;
        }
        self.requests -= 1;
        if is_failure(&row.status) {
            self.errors -= 1;
        }
        self.prompt_tokens -= prompt;
        self.completion_tokens -= completion;
        self.cached_tokens -= cached;
        self.cost -= row.cost;
    }
}

/// The identifying data a bucket needs to be rendered; without it a cache hit
/// could only carry totals and the response would lose its labels.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawMeta {
    pub raw_model: String,
    pub provider: String,
    pub connection_id: String,
    pub api_key: String,
    pub endpoint: String,
}

/// One bucket map plus the metadata of each bucket.
#[derive(Clone, Debug, Default)]
pub struct Buckets {
    pub totals: HashMap<String, RawTotals>,
    pub meta: HashMap<String, RawMeta>,
}

impl Buckets {
    fn add(&mut self, key: &str, meta: RawMeta, row: &UsageHistoryRow, counts: (i64, i64, i64)) {
        self.totals
            .entry(key.to_owned())
            .or_default()
            .add(row, counts.0, counts.1, counts.2);
        self.meta.insert(key.to_owned(), meta);
    }

    /// Subtracts one row; a bucket left with no requests disappears. `keep_last`
    /// says whether the bucket tracks its newest timestamp, which a removal then
    /// clears: the bucket keeps no per-row record, so "not recorded" is the
    /// honest answer and the next fold restores it.
    fn remove(&mut self, key: &str, row: &UsageHistoryRow, counts: (i64, i64, i64), keep_last: bool) {
        let totals = self.totals.entry(key.to_owned()).or_default();
        totals.subtract(row, counts.0, counts.1, counts.2);
        if totals.requests <= 0 {
            self.totals.remove(key);
            self.meta.remove(key);
        } else if keep_last && totals.last_used == row.timestamp {
            totals.last_used.clear();
        }
    }
}

/// The fold of one window's `usageHistory` rows.
///
/// Bucket keys are the composite keys the response builds, with one exception:
/// `by_account` keys by `model\0provider\0connection` because the response key
/// embeds the friendly account name, which lives outside the ledger.
#[derive(Clone, Debug, Default)]
pub struct RawAggregate {
    pub by_provider: Buckets,
    pub by_model: Buckets,
    pub by_account: Buckets,
    pub by_api_key: Buckets,
    pub by_endpoint: Buckets,
}

/// `(prompt, completion)`: `tokens.prompt_tokens || tokens.input_tokens ||
/// column`, likewise for completion/output.
pub fn resolve_tokens_counts(raw: &str, row_prompt: i64, row_completion: i64) -> (i64, i64) {
    let Ok(usage) = serde_json::from_str::<Value>(raw) else {
        return (row_prompt, row_completion);
    };
    let positive = |key: &str| {
        usage
            .get(key)
            .and_then(Value::as_f64)
            .filter(|count| *count > 0.0)
            .map(|count| count as i64)
    };
    (
        positive("prompt_tokens")
            .or_else(|| positive("input_tokens"))
            .unwrap_or(row_prompt),
        positive("completion_tokens")
            .or_else(|| positive("output_tokens"))
            .unwrap_or(row_completion),
    )
}

fn row_counts(row: &UsageHistoryRow) -> (i64, i64, i64) {
    let (prompt, completion) =
        resolve_tokens_counts(&row.tokens, row.prompt_tokens, row.completion_tokens);
    let cached = busbar_translator::shared::response_usage::cached_tokens_from_json(row.tokens.as_bytes());
    (prompt, completion, cached as i64)
}

/// The stored value and the bucket key part of an API key: the empty and `***`
/// values are one bucket, every request served without a key.
pub fn api_key_bucket_key(api_key: &str) -> &str {
    if api_key.is_empty() || api_key == "***" {
        "local-no-key"
    } else {
        api_key
    }
}

fn model_key(row: &UsageHistoryRow) -> String {
    if row.provider.is_empty() {
        row.model.clone()
    } else {
        format!("{} ({})", row.model, row.provider)
    }
}

fn account_key(row: &UsageHistoryRow) -> String {
    format!("{}\0{}\0{}", row.model, row.provider, row.connection_id)
}

impl RawAggregate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Folds one row. Rows must arrive in ascending timestamp order.
    pub fn fold_row(&mut self, row: &UsageHistoryRow) {
        let counts = row_counts(row);
        if !row.provider.is_empty() {
            self.by_provider.add(
                &row.provider,
                RawMeta {
                    provider: row.provider.clone(),
                    ..RawMeta::default()
                },
                row,
                counts,
            );
        }
        self.by_model.add(
            &model_key(row),
            RawMeta {
                raw_model: row.model.clone(),
                provider: row.provider.clone(),
                ..RawMeta::default()
            },
            row,
            counts,
        );
        if !row.connection_id.is_empty() {
            self.by_account.add(
                &account_key(row),
                RawMeta {
                    raw_model: row.model.clone(),
                    provider: row.provider.clone(),
                    connection_id: row.connection_id.clone(),
                    ..RawMeta::default()
                },
                row,
                counts,
            );
        }
        let api_key = api_key_bucket_key(&row.api_key);
        self.by_api_key.add(
            &format!("{api_key}|{}|{}", row.model, row.provider),
            RawMeta {
                raw_model: row.model.clone(),
                provider: row.provider.clone(),
                api_key: api_key.to_owned(),
                ..RawMeta::default()
            },
            row,
            counts,
        );
        if !row.endpoint.is_empty() {
            self.by_endpoint.add(
                &format!("{}|{}|{}", row.endpoint, row.model, row.provider),
                RawMeta {
                    endpoint: row.endpoint.clone(),
                    raw_model: row.model.clone(),
                    provider: row.provider.clone(),
                    ..RawMeta::default()
                },
                row,
                counts,
            );
        }
    }

    /// Removes one row's contribution, for a row that aged out of a sliding
    /// window. Rows arrive newest-first so values go down in the reverse of the
    /// order they went up.
    pub fn unfold_row(&mut self, row: &UsageHistoryRow) {
        let counts = row_counts(row);
        if !row.provider.is_empty() {
            self.by_provider.remove(&row.provider, row, counts, true);
        }
        self.by_model.remove(&model_key(row), row, counts, true);
        if !row.connection_id.is_empty() {
            self.by_account.remove(&account_key(row), row, counts, true);
        }
        let api_key = api_key_bucket_key(&row.api_key);
        self.by_api_key.remove(
            &format!("{api_key}|{}|{}", row.model, row.provider),
            row,
            counts,
            false,
        );
        if !row.endpoint.is_empty() {
            self.by_endpoint.remove(
                &format!("{}|{}|{}", row.endpoint, row.model, row.provider),
                row,
                counts,
                true,
            );
        }
    }

    /// A copy a caller can read while the next request mutates the cached one.
    pub fn snapshot(&self) -> RawAggregate {
        self.clone()
    }
}

struct Entry {
    agg: RawAggregate,
    /// The newest timestamp folded in; read before the fold, so a row written
    /// during the fold is newer than it and is re-read next time.
    watermark: String,
    /// The window's lower bound at the last fold.
    cutoff: String,
    fetched_at: Instant,
}

/// One aggregate per window shape and database.
#[derive(Default)]
pub struct RawWindowCache {
    entries: Mutex<HashMap<String, Entry>>,
}

/// Process-wide cache. Keys carry the database path, so two repositories in one
/// process never share an aggregate.
pub fn raw_windows() -> &'static RawWindowCache {
    static CACHE: LazyLock<RawWindowCache> = LazyLock::new(RawWindowCache::default);
    &CACHE
}

fn cache_key(repo: &Repo, shape_key: &str) -> String {
    format!("{}\u{0}{shape_key}", repo.db().path().display())
}

impl RawWindowCache {
    /// An immutable snapshot of the folded aggregate for `window`: built on a
    /// miss, advanced from a delta otherwise.
    pub fn get_raw_window(&self, repo: &Repo, window: &UsagePeriod) -> Result<RawAggregate> {
        let shape_key = window.shape.key();
        let Some(since) = window.since.filter(|_| !shape_key.is_empty()) else {
            return Err(busbar_core::Error::Internal(format!(
                "raw window cache: window {shape_key:?} is not a raw-history window"
            )));
        };
        let key = cache_key(repo, &shape_key);
        let cutoff = since.to_rfc3339_opts(SecondsFormat::Secs, true);
        let now = Instant::now();

        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if entries.len() >= USAGE_CACHE_MAX_ENTRIES {
            entries.clear();
        }
        let stale = entries
            .get(&key)
            .is_none_or(|entry| now.duration_since(entry.fetched_at) > USAGE_CACHE_TTL);
        if stale {
            return Self::rebuild(&mut entries, repo, key, cutoff, now);
        }
        let watermark = repo.get_usage_history_watermark()?;
        let Some(entry) = entries.get_mut(&key) else {
            return Self::rebuild(&mut entries, repo, key, cutoff, now);
        };
        if watermark == entry.watermark && cutoff == entry.cutoff {
            // Nothing was written and nothing aged out.
            entry.fetched_at = now;
            return Ok(entry.agg.snapshot());
        }
        // The newest row moved backwards (database swapped, restored or truncated),
        // or the window widened: the cached aggregate cannot be advanced.
        if watermark < entry.watermark || cutoff < entry.cutoff {
            return Self::rebuild(&mut entries, repo, key, cutoff, now);
        }
        if cutoff != entry.cutoff {
            subtract_out_of_window(&mut entry.agg, repo, &entry.cutoff, &cutoff)?;
            entry.cutoff.clone_from(&cutoff);
        }
        let from = if entry.watermark < cutoff {
            cutoff.as_str()
        } else {
            entry.watermark.as_str()
        };
        // Oldest-first, which is the fold order.
        for row in repo.get_usage_history_between(from, &watermark)? {
            entry.agg.fold_row(&row);
        }
        entry.watermark = watermark;
        entry.fetched_at = now;
        Ok(entry.agg.snapshot())
    }

    /// Folds the whole window from scratch and installs it. The watermark is read
    /// before the rows: a row written between the two reads is newer than the
    /// watermark, so the next delta re-reads it and nothing is silently dropped.
    fn rebuild(
        entries: &mut HashMap<String, Entry>,
        repo: &Repo,
        key: String,
        cutoff: String,
        now: Instant,
    ) -> Result<RawAggregate> {
        let mut watermark = repo.get_usage_history_watermark()?;
        let mut agg = RawAggregate::new();
        repo.for_each_usage_history_since(&cutoff, |row| agg.fold_row(&row))?;
        if !watermark.is_empty() && watermark <= cutoff {
            // Nothing in this window has been written yet.
            watermark.clone_from(&cutoff);
        }
        let snapshot = agg.snapshot();
        entries.insert(
            key,
            Entry {
                agg,
                watermark,
                cutoff,
                fetched_at: now,
            },
        );
        Ok(snapshot)
    }
}

/// Removes the contribution of rows that aged out of a sliding window. They are
/// still in the table (usageHistory is not pruned here), so reading them back and
/// subtracting is exact.
fn subtract_out_of_window(
    agg: &mut RawAggregate,
    repo: &Repo,
    old_cutoff: &str,
    new_cutoff: &str,
) -> Result<()> {
    if new_cutoff <= old_cutoff {
        return Ok(());
    }
    // Oldest-first from the reader; the subtraction is defined newest-first.
    for row in repo.get_usage_history_between(old_cutoff, new_cutoff)?.iter().rev() {
        agg.unfold_row(row);
    }
    Ok(())
}

#[cfg(test)]
mod go_tests {
    use super::*;


    fn db() -> (tempfile::TempDir, Repo) {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = busbar_db::Db::open(dir.path().join("cache.sqlite")).expect("db");
        busbar_db::schema::ensure_core_schema(&db).expect("schema");
        (dir, Repo::new(db))
    }

    fn seed(repo: &Repo, timestamp: &str, prompt: i64) {
        repo.db().with(|conn| {
            conn.execute(
                "INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) VALUES(?,'openai','gpt-5.5','conn-1','sk-test-key','/v1/chat/completions',?,10,0.01,'success','{}','{}')",
                rusqlite::params![timestamp, prompt],
            )
            .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            Ok(())
        }).expect("seed usage row");
    }

    fn window(hours: i64, now: chrono::DateTime<chrono::Utc>) -> UsagePeriod {
        UsagePeriod {
            daily: false,
            days: 0,
            since: Some(now - chrono::Duration::hours(hours)),
            shape: super::super::period::WindowShape::Sliding(chrono::Duration::hours(hours)),
        }
    }

    // go: internal/handlers/usage_window_cache_test.go::TestUsageWindowCache_SecondPollFoldsNewRows
    #[test]
    fn go_second_poll_folds_new_rows() {
        let (_dir, repo) = db();
        let cache = RawWindowCache::default();
        let now = chrono::Utc::now();
        seed(&repo, &(now - chrono::Duration::hours(2)).to_rfc3339_opts(SecondsFormat::Secs, true), 100);
        let before = cache.get_raw_window(&repo, &window(24, now)).expect("initial cache");
        assert_eq!(before.by_provider.totals["openai"].requests, 1);
        seed(&repo, &(now - chrono::Duration::minutes(90)).to_rfc3339_opts(SecondsFormat::Secs, true), 200);
        seed(&repo, &(now - chrono::Duration::minutes(80)).to_rfc3339_opts(SecondsFormat::Secs, true), 300);
        let after = cache.get_raw_window(&repo, &window(24, now)).expect("updated cache");
        assert_eq!(after.by_provider.totals["openai"].requests, 3);
        assert_eq!(after.by_provider.totals["openai"].prompt_tokens, 600);
    }

    #[test]
    fn a_window_is_built_without_holding_its_rows() {
        let (_dir, repo) = db();
        let now = chrono::Utc::now();
        repo.db().with(|conn| {
            conn.execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<5000) \
                 INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) \
                 SELECT ?,'openai','gpt-5.5','conn-1','sk-test-key','/v1/chat/completions',100,10,0.01,'success','{}',hex(zeroblob(200)) FROM n",
                [(now - chrono::Duration::hours(1)).to_rfc3339_opts(SecondsFormat::Secs, true)],
            )
            .map_err(|error| busbar_core::Error::Db(error.to_string()))
        }).expect("seed usage rows");
        let cache = RawWindowCache::default();
        let mut requests = 0;
        let peak = crate::alloc_count::peak_bytes_in(|| {
            let built = cache.get_raw_window(&repo, &window(24, now)).expect("window");
            requests = built.by_provider.totals["openai"].requests;
        });
        assert_eq!(requests, 5000);
        // The rows are over 2 MB.
        assert!(peak < 100_000, "building the window held {peak} bytes at once");
    }

    // go: internal/handlers/usage_window_cache_test.go::TestUsageWindowCache_DoesNotDoubleCountWatermarkRow
    #[test]
    fn go_cache_does_not_double_count_watermark_row() {
        let (_dir, repo) = db();
        let cache = RawWindowCache::default();
        let now = chrono::Utc::now();
        for i in 1..=5 {
            seed(&repo, &(now - chrono::Duration::minutes(i)).to_rfc3339_opts(SecondsFormat::Secs, true), 100);
        }
        let period = window(24, now);
        let first = cache.get_raw_window(&repo, &period).expect("initial cache");
        let next = cache.get_raw_window(&repo, &period).expect("cached poll");
        assert_eq!(first.by_provider.totals["openai"].requests, 5);
        assert_eq!(next.by_provider.totals["openai"].requests, 5);
    }

    // go: internal/handlers/usage_window_cache_test.go::TestUsageWindowCache_RowOutsideWindowIsExcluded
    #[test]
    fn go_cache_excludes_rows_outside_window() {
        let (_dir, repo) = db();
        let cache = RawWindowCache::default();
        let now = chrono::Utc::now();
        seed(&repo, &(now - chrono::Duration::hours(3)).to_rfc3339_opts(SecondsFormat::Secs, true), 100);
        let got = cache.get_raw_window(&repo, &window(1, now)).expect("cache window");
        assert!(got.by_provider.totals.is_empty());
    }

    // go: internal/handlers/usage_window_cache_test.go::TestUsageWindowCache_DistinctWindowsDoNotShareTotals
    #[test]
    fn go_cache_distinct_windows_do_not_share_totals() {
        let (_dir, repo) = db();
        let cache = RawWindowCache::default();
        let now = chrono::Utc::now();
        seed(&repo, &(now - chrono::Duration::hours(12)).to_rfc3339_opts(SecondsFormat::Secs, true), 100);
        let short = cache.get_raw_window(&repo, &window(1, now)).expect("short window");
        let long = cache.get_raw_window(&repo, &window(24, now)).expect("long window");
        assert!(short.by_provider.totals.is_empty());
        assert_eq!(long.by_provider.totals["openai"].requests, 1);
    }

    // go: internal/handlers/usage_window_cache_test.go::TestUsageWindowCache_EmptyWindowThenFirstRow
    #[test]
    fn go_cache_empty_window_then_first_row() {
        let (_dir, repo) = db();
        let cache = RawWindowCache::default();
        let now = chrono::Utc::now();
        let period = window(24, now);
        assert!(cache.get_raw_window(&repo, &period).expect("empty window").by_provider.totals.is_empty());
        seed(&repo, &(now - chrono::Duration::minutes(10)).to_rfc3339_opts(SecondsFormat::Secs, true), 17);
        let got = cache.get_raw_window(&repo, &period).expect("window after insert");
        assert_eq!(got.by_provider.totals["openai"].prompt_tokens, 17);
    }

    // go: internal/handlers/usage_window_cache_test.go::TestUsageWindowCache_SlidingWindowDropsAgedOutRows
    #[test]
    fn go_cache_sliding_window_drops_aged_out_rows() {
        let (_dir, repo) = db();
        let cache = RawWindowCache::default();
        let now = chrono::Utc::now();
        seed(&repo, &(now - chrono::Duration::hours(23)).to_rfc3339_opts(SecondsFormat::Secs, true), 100);
        let first = cache.get_raw_window(&repo, &window(24, now)).expect("initial window");
        let shifted = cache.get_raw_window(&repo, &window(24, now + chrono::Duration::hours(2))).expect("shifted window");
        assert_eq!(first.by_provider.totals["openai"].requests, 1);
        assert!(shifted.by_provider.totals.is_empty());
    }

    // go: internal/handlers/usage_window_cache_test.go::TestUsageWindowCache_SlidingWindowKeyIsStable
    #[test]
    fn go_cache_sliding_window_key_is_stable() {
        let now = chrono::Utc::now();
        assert_eq!(window(24, now).shape.key(), window(24, now + chrono::Duration::minutes(5)).shape.key());
    }

    fn seed_cost(repo: &Repo, timestamp: &str, cost: f64) {
        repo.db().with(|conn| {
            conn.execute(
                "INSERT INTO usageHistory(timestamp,provider,model,connectionId,apiKey,endpoint,promptTokens,completionTokens,cost,status,tokens,meta) VALUES(?,'openai','gpt-5.5','conn-1','sk-a','/v1/chat/completions',1,1,?,'success','{}','{}')",
                rusqlite::params![timestamp, cost],
            )
            .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            Ok(())
        }).expect("seed usage row");
    }

    // A cost total that drifts in its last digits reads as a billing error. Float addition is not
    // associative, so the cached aggregate must sum to exactly what summing the rows in timestamp
    // order does.
    // go: internal/handlers/usage_window_cache_test.go::TestUsageWindowCache_CostSumsInTimestampOrder
    #[test]
    fn go_cache_cost_sums_in_timestamp_order() {
        let (_dir, repo) = db();
        let cache = RawWindowCache::default();
        let now = chrono::Utc::now();
        let costs = [0.1, 0.2, 0.3, 1.0 / 3.0, 0.000001, 7.77, 0.11, 0.13];
        for (i, cost) in costs.iter().enumerate() {
            let at = now - chrono::Duration::minutes((costs.len() - i) as i64);
            seed_cost(&repo, &at.to_rfc3339_opts(SecondsFormat::Secs, true), *cost);
        }
        let rows = repo
            .get_usage_history_since(&(now - chrono::Duration::hours(24)).to_rfc3339_opts(SecondsFormat::Secs, true))
            .expect("read history");
        // get_usage_history_since returns newest-first; the fold is defined oldest-first.
        let want = rows.iter().rev().fold(0.0_f64, |sum, row| sum + row.cost);
        let got = cache.get_raw_window(&repo, &window(24, now)).expect("cache window");
        let total = got.by_provider.totals["openai"].cost;
        assert_eq!(total.to_bits(), want.to_bits(), "total cost = {total}, want {want} (bit-identical)");
    }

    // The watermark is read before the fold, so a row written between the two must still be
    // counted by the next poll rather than skipped.
    // go: internal/handlers/usage_window_cache_test.go::TestUsageWindowCache_RowWrittenDuringFoldIsNotSkipped
    #[test]
    fn go_cache_row_written_during_fold_is_not_skipped() {
        let (_dir, repo) = db();
        let cache = RawWindowCache::default();
        let now = chrono::Utc::now();
        seed(&repo, &(now - chrono::Duration::hours(2)).to_rfc3339_opts(SecondsFormat::Secs, true), 100);
        let period = window(24, now);
        assert_eq!(
            cache.get_raw_window(&repo, &period).expect("first poll").by_provider.totals["openai"].requests,
            1,
            "first poll: requests"
        );
        // A row newer than the watermark is exactly the race the read order covers.
        seed(&repo, &(now - chrono::Duration::minutes(1)).to_rfc3339_opts(SecondsFormat::Secs, true), 100);
        let got = cache.get_raw_window(&repo, &period).expect("second poll");
        assert_eq!(
            got.by_provider.totals["openai"].requests, 2,
            "second poll: a row newer than the watermark was skipped"
        );
    }

    // go: internal/handlers/usage_stats_endpoint_test.go::TestUsageWindowCache_SnapshotAndUnfoldByEndpoint
    #[test]
    fn go_snapshot_and_unfold_by_endpoint() {
        let mut agg = RawAggregate::new();
        let row = UsageHistoryRow {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            endpoint: "/v1/chat/completions".into(),
            prompt_tokens: 10,
            completion_tokens: 5,
            cost: 0.001,
            ..UsageHistoryRow::default()
        };
        agg.fold_row(&row);

        // The snapshot preserves the endpoint buckets and their metadata.
        let snap = agg.snapshot();
        assert_eq!(snap.by_endpoint.totals.len(), 1, "snapshot lost by_endpoint");
        assert_eq!(snap.by_endpoint.meta.len(), 1, "snapshot lost endpoint meta");

        // Unfolding subtracts and removes the expired endpoint rows.
        agg.unfold_row(&row);
        assert!(agg.by_endpoint.totals.is_empty(), "unfold_row failed to remove the empty endpoint bucket: {:?}", agg.by_endpoint.totals);
        assert!(agg.by_endpoint.meta.is_empty(), "unfold_row failed to remove the empty endpoint meta: {:?}", agg.by_endpoint.meta);
    }

    // go: internal/handlers/usage_window_cache_test.go::TestUsageWindowCache_RewoundWatermarkRebuilds
    #[test]
    fn go_cache_rebuilds_after_rewound_watermark() {
        let (_dir, repo) = db();
        let cache = RawWindowCache::default();
        let now = chrono::Utc::now();
        seed(&repo, &(now - chrono::Duration::minutes(20)).to_rfc3339_opts(SecondsFormat::Secs, true), 100);
        let period = window(24, now);
        assert_eq!(cache.get_raw_window(&repo, &period).expect("initial").by_provider.totals["openai"].requests, 1);
        repo.db().with(|conn| {
            conn.execute("DELETE FROM usageHistory", [])
                .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            Ok(())
        }).expect("truncate history");
        seed(&repo, &(now - chrono::Duration::minutes(30)).to_rfc3339_opts(SecondsFormat::Secs, true), 42);
        let rebuilt = cache.get_raw_window(&repo, &period).expect("rebuilt cache");
        assert_eq!(rebuilt.by_provider.totals["openai"].requests, 1);
        assert_eq!(rebuilt.by_provider.totals["openai"].prompt_tokens, 42);
    }

    // go: internal/handlers/usage_window_cache_test.go::TestUsageWindowCache_ConcurrentReadsDoNotDoubleCount
    #[test]
    fn go_concurrent_cache_reads_do_not_double_count() {
        use std::sync::{Arc, Barrier};
        use std::thread;

        let (_dir, repo) = db();
        let repo = std::sync::Arc::new(repo);
        let cache = Arc::new(RawWindowCache::default());
        let db = repo.db().clone();
        let now = chrono::Utc::now();
        for i in 0..40 {
            seed(&repo, &(now - chrono::Duration::seconds(40 - i)).to_rfc3339_opts(SecondsFormat::Secs, true), 100);
        }
        let period = window(24, now);
        assert_eq!(cache.get_raw_window(&repo, &period).expect("warm cache").by_provider.totals["openai"].requests, 40);
        for i in 0..10 {
            seed(&repo, &(now + chrono::Duration::seconds(i + 1)).to_rfc3339_opts(SecondsFormat::Secs, true), 100);
        }
        let gate = Arc::new(Barrier::new(8));
        let readers: Vec<_> = (0..8).map(|_| {
            let cache = cache.clone();
            let repo = Repo::new(db.clone());
            let period = period.clone();
            let gate = gate.clone();
            thread::spawn(move || {
                gate.wait();
                cache.get_raw_window(&repo, &period).expect("concurrent cache read").by_provider.totals["openai"].requests
            })
        }).collect();
        for reader in readers {
            assert_eq!(reader.join().expect("reader thread"), 50);
        }
    }
}
