//! The day's totals (`usageDaily`): one JSON row per day that every served or failed request is
//! added to (Go `usage_daily.go`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use chrono::Utc;
use parking_lot::{Mutex, MutexGuard};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::write::{read_day, write_day};
use super::{UsageBundleWrite, mask_api_key};
use crate::{Result, SqlExt};
use crate::repo::Repo;

fn is_zero(value: &i64) -> bool {
    *value == 0
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DailyBucket {
    pub requests: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cost: f64,
    #[serde(skip_serializing_if = "is_zero")]
    pub errors: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub endpoint: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub raw_model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub provider: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DailyModelBucket {
    pub requests: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cost: f64,
    #[serde(skip_serializing_if = "is_zero")]
    pub errors: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub raw_model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub provider: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DailyApiKeyBucket {
    pub requests: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cost: f64,
    pub raw_model: String,
    pub provider: String,
    pub api_key: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DailyModel {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub requests: i64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DailyProviderBlock {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub requests: i64,
    pub models: BTreeMap<String, DailyModel>,
}

/// The stored daily aggregate; the members and their presence are what the dashboard reads.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DailyUsageRow {
    pub requests: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cost: f64,
    pub total_prompt_tokens: i64,
    pub total_completion_tokens: i64,
    pub total_requests: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub errors: i64,
    pub by_provider: BTreeMap<String, DailyBucket>,
    pub by_model: BTreeMap<String, DailyModelBucket>,
    pub by_api_key: BTreeMap<String, DailyApiKeyBucket>,
    pub by_endpoint: BTreeMap<String, DailyBucket>,
    pub by_account: BTreeMap<String, DailyBucket>,
    pub providers: BTreeMap<String, DailyProviderBlock>,
}

#[derive(Default)]
pub(super) struct MemoState {
    db_path: PathBuf,
    date_key: String,
    data: Option<DailyUsageRow>,
    at: Option<Instant>,
}

/// Cache of the parsed daily aggregate for the day this process is writing. It is a cache, not
/// the source of truth: every write goes through to the database, a failed write leaves it empty,
/// it expires after the TTL, and it is valid only for the database it was read from.
static MEMO: LazyLock<Mutex<MemoState>> = LazyLock::new(Default::default);
static MEMO_TTL_MS: AtomicU64 = AtomicU64::new(1000);
static DB_READS: AtomicUsize = AtomicUsize::new(0);

/// Bounds how long the memo may answer before the row is re-read (default 1s).
pub fn set_daily_usage_memo_ttl(ttl: Duration) {
    MEMO_TTL_MS.store(ttl.as_millis() as u64, Ordering::Relaxed);
}

/// Count of daily-row database reads (memo misses).
pub fn daily_usage_db_reads() -> usize {
    DB_READS.load(Ordering::Relaxed)
}

/// Forces the next read to hit the database.
pub fn drop_daily_usage_memo() {
    *MEMO.lock() = MemoState::default();
}

pub(super) fn lock_memo() -> MutexGuard<'static, MemoState> {
    MEMO.lock()
}

impl MemoState {
    /// Takes the day's row out of the memo, or reads it. The caller puts it back with [`Self::keep`]
    /// once its write has landed.
    fn take(&mut self, conn: &Connection, path: &Path, date_key: &str) -> Result<DailyUsageRow> {
        let ttl = Duration::from_millis(MEMO_TTL_MS.load(Ordering::Relaxed));
        let fresh = self.db_path == path
            && self.date_key == date_key
            && self.at.is_some_and(|at| at.elapsed() < ttl);
        if let Some(data) = self.data.take().filter(|_| fresh) {
            return Ok(data);
        }
        DB_READS.fetch_add(1, Ordering::Relaxed);
        let stored = read_day(conn, date_key)?;
        Ok(serde_json::from_str(stored.as_deref().unwrap_or("")).unwrap_or_default())
    }

    fn keep(&mut self, path: &Path, date_key: String, data: DailyUsageRow) {
        *self = Self {
            db_path: path.to_path_buf(),
            date_key,
            data: Some(data),
            at: Some(Instant::now()),
        };
    }

    /// Adds the served requests of a batch to the day, inside the batch's transaction. Hand the
    /// result to [`Self::landed`] after the commit.
    pub(super) fn add_served(
        &mut self,
        conn: &Connection,
        path: &Path,
        bundles: &[UsageBundleWrite],
    ) -> Result<Option<(String, DailyUsageRow)>> {
        let mut served = bundles.iter().filter_map(DailyIncrement::of).peekable();
        if served.peek().is_none() {
            return Ok(None);
        }
        let date_key = today();
        let mut data = self.take(conn, path, &date_key)?;
        for increment in served {
            data.add(&increment);
        }
        write_day(conn, &date_key, &serde_json::to_string(&data)?)?;
        Ok(Some((date_key, data)))
    }

    pub(super) fn landed(&mut self, path: &Path, day: Option<(String, DailyUsageRow)>) {
        if let Some((date_key, data)) = day {
            self.keep(path, date_key, data);
        }
    }
}

/// The daily row to merge increments into: from the memo when fresh, from the database otherwise.
pub fn read_daily_usage_for_update(repo: &Repo, date_key: &str) -> DailyUsageRow {
    let mut memo = MEMO.lock();
    let path = repo.db().path();
    let Ok(row) = repo.db().with(|conn| memo.take(conn, path, date_key)) else {
        return DailyUsageRow::default();
    };
    memo.keep(path, date_key.to_owned(), row.clone());
    row
}

fn update_today(
    repo: &Repo,
    also: impl FnOnce(&Connection) -> Result<()>,
    change: impl FnOnce(&mut DailyUsageRow),
) {
    let mut memo = MEMO.lock();
    let path = repo.db().path();
    let date_key = today();
    let written = repo.db().with(|conn| {
        let tx = conn.unchecked_transaction().db()?;
        let mut data = memo.take(&tx, path, &date_key)?;
        change(&mut data);
        write_day(&tx, &date_key, &serde_json::to_string(&data)?)?;
        also(&tx)?;
        tx.commit().db()?;
        Ok(data)
    });
    match written {
        Ok(data) => memo.keep(path, date_key, data),
        Err(error) => tracing::warn!(%error, "daily usage write failed"),
    }
}

fn today() -> String {
    Utc::now().format("%Y-%m-%d").to_string()
}

/// Counters of one successful request merged into the day's aggregate.
#[derive(Clone, Debug, Default)]
pub struct DailyIncrement<'a> {
    pub provider: &'a str,
    pub model: &'a str,
    pub endpoint: &'a str,
    pub connection_id: &'a str,
    pub api_key: &'a str,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cost: f64,
}

impl<'a> DailyIncrement<'a> {
    /// What a served request adds to its day; `None` for a row that is not counted there.
    pub(super) fn of(bundle: &'a UsageBundleWrite) -> Option<Self> {
        let (row, session) = (&bundle.history, bundle.session.as_ref()?);
        Some(Self {
            provider: &row.provider,
            model: &row.model,
            endpoint: &row.endpoint,
            connection_id: &row.connection_id,
            // Already masked; masking it again gives the same text.
            api_key: &row.api_key,
            prompt_tokens: row.prompt_tokens,
            completion_tokens: row.completion_tokens,
            cached_tokens: session.tokens.cache_read,
            cost: row.cost,
        })
    }
}

impl DailyUsageRow {
    fn add(&mut self, inc: &DailyIncrement<'_>) {
        let (p, c, k, cost) = (
            inc.prompt_tokens,
            inc.completion_tokens,
            inc.cached_tokens,
            inc.cost,
        );
        self.requests += 1;
        self.prompt_tokens += p;
        self.completion_tokens += c;
        self.cached_tokens += k;
        self.cost += cost;
        self.total_prompt_tokens += p;
        self.total_completion_tokens += c;
        self.total_requests += 1;
        let (provider, model) = (inc.provider, inc.model);

        let bucket = self.by_provider.entry(provider.to_owned()).or_default();
        bucket.requests += 1;
        bucket.prompt_tokens += p;
        bucket.completion_tokens += c;
        bucket.cached_tokens += k;
        bucket.cost += cost;

        let model_bucket = self
            .by_model
            .entry(format!("{model}|{provider}"))
            .or_default();
        model_bucket.requests += 1;
        model_bucket.prompt_tokens += p;
        model_bucket.completion_tokens += c;
        model_bucket.cached_tokens += k;
        model_bucket.cost += cost;
        if model_bucket.raw_model.is_empty() {
            model_bucket.raw_model = model.to_owned();
        }
        if model_bucket.provider.is_empty() {
            model_bucket.provider = provider.to_owned();
        }

        let masked = match mask_api_key(inc.api_key).as_str() {
            "" => "local-no-key".to_owned(),
            masked => masked.to_owned(),
        };
        let key_bucket = self
            .by_api_key
            .entry(format!("{masked}|{model}|{provider}"))
            .or_default();
        key_bucket.requests += 1;
        key_bucket.prompt_tokens += p;
        key_bucket.completion_tokens += c;
        key_bucket.cached_tokens += k;
        key_bucket.cost += cost;
        key_bucket.raw_model = model.to_owned();
        key_bucket.provider = provider.to_owned();
        key_bucket.api_key = masked;

        let endpoint = self
            .by_endpoint
            .entry(format!("{}|{model}|{provider}", inc.endpoint))
            .or_default();
        endpoint.requests += 1;
        endpoint.prompt_tokens += p;
        endpoint.completion_tokens += c;
        endpoint.cached_tokens += k;
        endpoint.cost += cost;
        if endpoint.endpoint.is_empty() {
            endpoint.endpoint = inc.endpoint.to_owned();
        }
        if endpoint.raw_model.is_empty() {
            endpoint.raw_model = model.to_owned();
        }
        if endpoint.provider.is_empty() {
            endpoint.provider = provider.to_owned();
        }

        if !inc.connection_id.is_empty() {
            let account = self
                .by_account
                .entry(inc.connection_id.to_owned())
                .or_default();
            account.requests += 1;
            account.prompt_tokens += p;
            account.completion_tokens += c;
            account.cached_tokens += k;
            account.cost += cost;
            if account.raw_model.is_empty() {
                account.raw_model = model.to_owned();
            }
            if account.provider.is_empty() {
                account.provider = provider.to_owned();
            }
        }

        let block = self.providers.entry(provider.to_owned()).or_default();
        block.prompt_tokens += p;
        block.completion_tokens += c;
        block.requests += 1;
        let model_entry = block.models.entry(model.to_owned()).or_default();
        model_entry.prompt_tokens += p;
        model_entry.completion_tokens += c;
        model_entry.requests += 1;
    }
}

/// Reads the existing daily aggregate, merges one successful request, and upserts.
pub fn upsert_daily_usage(repo: &Repo, inc: &DailyIncrement<'_>) {
    update_today(repo, |_| Ok(()), |data| data.add(inc));
}

/// Merges one failed request into the day's aggregate (`canceled` requests count nothing). One
/// without a `usageHistory` row is also kept per minute: "today" and "24h" start inside a day.
pub fn upsert_daily_usage_error(repo: &Repo, provider: &str, model: &str, status: &str, has_row: bool) {
    if status == "canceled" {
        return;
    }
    let keep_minute = |conn: &Connection| if has_row { Ok(()) } else { add_failure(conn, provider, model) };
    update_today(repo, keep_minute, |data| {
        data.requests += 1;
        data.total_requests += 1;
        data.errors += 1;
        let bucket = data.by_provider.entry(provider.to_owned()).or_default();
        bucket.requests += 1;
        bucket.errors += 1;
        let model_bucket = data
            .by_model
            .entry(format!("{model}|{provider}"))
            .or_default();
        model_bucket.requests += 1;
        model_bucket.errors += 1;
        if model_bucket.raw_model.is_empty() {
            model_bucket.raw_model = model.to_owned();
        }
        if model_bucket.provider.is_empty() {
            model_bucket.provider = provider.to_owned();
        }
    });
}

/// Longer than a month, the longest window that is not read from the daily totals.
const FAILURE_DAYS: i64 = 32;

fn add_failure(conn: &Connection, provider: &str, model: &str) -> Result<()> {
    let now = Utc::now();
    let minute = |at: chrono::DateTime<Utc>| at.format("%Y-%m-%dT%H:%M:00Z").to_string();
    conn.execute(
        "INSERT INTO usageFailures(minute,provider,model,requests) VALUES(?,?,?,1) \
         ON CONFLICT(minute,provider,model) DO UPDATE SET requests=requests+1",
        [minute(now).as_str(), provider, model],
    )
    .db()?;
    conn.execute("DELETE FROM usageFailures WHERE minute<?", [minute(now - chrono::Duration::days(FAILURE_DAYS))])
        .db()?;
    Ok(())
}

/// The failed calls of one model that have no `usageHistory` row.
#[derive(Clone, Debug, PartialEq)]
pub struct FailedCalls {
    pub provider: String,
    pub model: String,
    pub requests: i64,
    pub last: String,
}

impl Repo {
    /// Failed calls without a usage row since `since`, an RFC 3339 UTC time.
    pub fn failed_calls_since(&self, since: &str) -> Result<Vec<FailedCalls>> {
        self.db().with(|conn| {
            // `since` counts from the start of its minute.
            let sql = "SELECT provider,model,SUM(requests),MAX(minute) FROM usageFailures \
                       WHERE minute>=substr(?,1,16) GROUP BY provider,model";
            let mut stmt = conn.prepare(sql).db()?;
            let rows = stmt
                .query_map([since], |r| {
                    Ok(FailedCalls {
                        provider: r.get(0)?,
                        model: r.get(1)?,
                        requests: r.get(2)?,
                        last: r.get(3)?,
                    })
                })
                .db()?;
            rows.collect::<rusqlite::Result<_>>().db()
        })
    }
}
