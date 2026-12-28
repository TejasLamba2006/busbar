//! Usage persistence for served and failed requests: the request-detail row, the daily
//! aggregate with its TTL memo, and tail sampling (Go `usage.go`, `usage_detail.go`,
//! `usage_daily.go`, `tail_sampling.go`, `request_detail_row.go`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, SecondsFormat, Utc};
use busbar_db::repo::Repo;
use busbar_db::settings::SettingsData;
use busbar_db::usage::{
    DetailRow as StoredDetail, NewActivity, RequestDetailWrite, UsageBundleWrite,
    UsageHistoryWrite, first_in_window, push_request_error,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ChatState;
use crate::attempt_recorder::{
    DecisionTarget, FallbackAttempt, FallbackAttemptRecorder, MAX_PERSISTED_ERROR_LEN,
    RouteDecisionFactor, truncate_detail_text,
};

pub const MAX_RESPONSE_CONTENT_LEN: usize = 10_000;
pub const MAX_MESSAGE_CONTENT_LEN: usize = 500;
pub const MAX_LOGGED_MESSAGES: usize = 20;
pub const STATUS_CLIENT_CLOSED_REQUEST: u16 = 499;
pub const DEFAULT_TRACE_TAIL_SAMPLE_RATE: f64 = 0.1;
pub const DEFAULT_TRACE_TAIL_SLOW_MS: i64 = 5000;

/// Tail-sampling decision for one SUCCESS trace: a slow trace is kept in full, everything else
/// survives with probability `rate`. `roll` is the caller's draw in [0,1).
pub fn keep_tail_sampled_trace(latency_ms: i64, slow_ms: i64, rate: f64, roll: f64) -> bool {
    latency_ms >= slow_ms || roll < rate
}

/// Applies the trace tail-sampling policy to one SUCCESS trace (errors and cancels never reach
/// it). Disabled (the default) keeps every row.
pub fn keep_sampled_trace(settings: Option<&SettingsData>, latency_ms: i64, roll: f64) -> bool {
    let Some(settings) = settings.filter(|s| s.trace_tail_sampling_enabled) else {
        return true;
    };
    let slow_ms = if settings.trace_tail_slow_ms > 0 {
        settings.trace_tail_slow_ms
    } else {
        DEFAULT_TRACE_TAIL_SLOW_MS
    };
    let rate = settings
        .trace_tail_sample_rate
        .map_or(DEFAULT_TRACE_TAIL_SAMPLE_RATE, |rate| rate.clamp(0.0, 1.0));
    keep_tail_sampled_trace(latency_ms, slow_ms, rate, roll)
}

/// Whether a request detail row may be written under the observability mode.
pub fn should_log_request_detail(settings: Option<&SettingsData>, is_error: bool) -> bool {
    match settings.map(|s| s.observability_mode.as_str()) {
        Some("off") => false,
        Some("errors_only") => is_error,
        _ => true,
    }
}

/// A connection just parked for a model.
pub(crate) struct Cooldown<'a> {
    pub connection_id: &'a str,
    pub connection_name: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub seconds: i64,
    pub status: u16,
    pub reason: &'a str,
}

/// Request context needed to log a usage record. `conn_name` and `conn_email` identify the
/// account that actually served the turn.
#[derive(Clone, Debug, Default)]
pub struct UsageLogInfo {
    pub provider: String,
    pub model: String,
    pub connection_id: String,
    pub conn_name: String,
    pub conn_email: String,
    pub api_key: String,
    pub endpoint: String,
    pub protocol: String,
    pub requested_model: String,
    pub combo_name: String,
    pub cache_source: String,
    pub started_at: Option<DateTime<Utc>>,
    pub original_input_tokens: i64,
    pub saved_tokens: i64,
    pub saved_percent: i64,
    /// The proxy pool or relay the request left the host through; empty for a direct one (Go
    /// `UsageLogInfo.Egress`).
    pub egress: String,
    /// Streamed tokens per second and widest chunk gap in ms; `None` for a buffered answer.
    pub stream_rate: Option<(f64, i64)>,
}

impl UsageLogInfo {
    /// Human-readable account identifier (email, name, connection id).
    pub fn account_label(&self) -> &str {
        [&self.conn_email, &self.conn_name, &self.connection_id]
            .into_iter()
            .find(|value| !value.is_empty())
            .map_or("Default", String::as_str)
    }
}

/// Per-request logging context: the attempt recorder and the client's omission flags.
#[derive(Clone, Default)]
pub struct LogContext {
    pub recorder: Option<FallbackAttemptRecorder>,
    pub client_canceled: bool,
    pub omit_request: bool,
    pub omit_response: bool,
    /// The authenticated caller's raw key (empty when unauthenticated): masked into `clientKey`.
    pub caller_key: String,
    /// The authenticated caller's key id, stored as `usageHistory.apiKeyId`.
    pub key_id: String,
    /// The client's agent-session id (empty joins the key's idle-window session).
    pub session_id: String,
    /// The client's per-run cost tag (`x-omniroute-session-id`), stored as `usageHistory.sessionTag`.
    pub run_tag: String,
    /// The request's own compression record; `log_usage` completes it with the turn's real usage.
    pub compression: Option<busbar_db::usage::CompressionAnalyticsRecord>,
    /// The model string the client sent (the combo name for a combo request).
    pub requested_model: String,
    /// The comma-joined effective tag set the turn is booked under (`usageHistory.tags`).
    pub tags: String,
    /// The key has a per-session ceiling: a served turn's cost is charged to its session counter.
    pub charge_session: bool,
    /// The settings row the request already read; `None` reads the row at log time.
    pub settings: Option<std::sync::Arc<SettingsData>>,
    /// A media call: its body is no chat transcript, so this preview is logged as the request and
    /// the counters are only what the provider reported (nothing is estimated).
    pub media_preview: Option<String>,
}

impl LogContext {
    /// The request messages the detail row keeps.
    fn logged_messages(&self, request_body: &[u8]) -> Vec<LoggedMessage> {
        if self.omit_request {
            return vec![LoggedMessage {
                content: OMIT_MARKER.into(),
                ..LoggedMessage::default()
            }];
        }
        match &self.media_preview {
            Some(preview) => vec![LoggedMessage {
                role: "user".into(),
                content: truncate_detail_text(preview, MAX_MESSAGE_CONTENT_LEN, "...[truncated]"),
                ..LoggedMessage::default()
            }],
            None => extract_messages_for_logging(request_body),
        }
    }
}

impl std::fmt::Debug for LogContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogContext").finish_non_exhaustive()
    }
}

pub const OMIT_MARKER: &str = "[omitted by request]";

/// A key safe to persist and display: first 8 and last 4 chars; short keys collapse to "***".
pub fn mask_api_key(key: &str) -> String {
    let chars = key.trim().chars().collect::<Vec<_>>();
    if chars.len() <= 8 {
        return "***".into();
    }
    let head = chars[..8].iter().collect::<String>();
    let tail = chars[chars.len() - 4..].iter().collect::<String>();
    format!("{head}***{tail}")
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DetailTokens {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cache_creation_input_tokens: i64,
    pub reasoning_tokens: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_creation_5m_input_tokens: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_creation_1h_input_tokens: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub original_input_tokens: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub compressed_input_tokens: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub saved_tokens: i64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub saved_percent: i64,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LoggedMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tool_calls: String,
}

/// Input of [`request_detail_row`]; the stored row's keys are exactly the ones Go's typed row has.
#[derive(Clone, Debug, Default)]
pub struct DetailRowInput {
    pub id: String,
    pub provider: String,
    pub model: String,
    pub requested_model: String,
    pub connection_id: String,
    pub conn_name: String,
    pub conn_email: String,
    pub account: String,
    pub api_key: String,
    /// The caller's key id; empty for a request made without a key.
    pub api_key_id: String,
    pub combo: String,
    pub protocol: String,
    pub cache_source: String,
    pub status: String,
    pub timestamp: String,
    pub started_at: String,
    pub ended_at: String,
    pub ttft_ms: i64,
    pub total_ms: i64,
    pub tokens: DetailTokens,
    pub cost: f64,
    pub messages: Vec<LoggedMessage>,
    pub response_content: String,
    pub anomalies: Option<Value>,
    pub attempts: Option<Vec<FallbackAttempt>>,
    pub decision: Vec<RouteDecisionFactor>,
}

#[derive(Serialize)]
pub struct DetailLatency {
    pub ttft: i64,
    pub total: i64,
}

#[derive(Serialize)]
pub struct DetailMessages<'a> {
    pub messages: &'a [LoggedMessage],
}

#[derive(Serialize)]
pub struct DetailResponse<'a> {
    pub content: &'a str,
}

/// The stored request-detail row; field order and presence follow Go's typed row.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailRow<'a> {
    pub id: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub requested_model: &'a str,
    pub connection_id: &'a str,
    pub conn_name: &'a str,
    pub conn_email: &'a str,
    pub account: &'a str,
    pub api_key: &'a str,
    pub api_key_id: &'a str,
    pub combo: &'a str,
    pub protocol: &'a str,
    pub cache_source: &'a str,
    pub status: &'a str,
    pub timestamp: &'a str,
    pub started_at: &'a str,
    pub ended_at: &'a str,
    pub latency: DetailLatency,
    pub tokens: &'a DetailTokens,
    pub cost: f64,
    pub request: DetailMessages<'a>,
    pub response: DetailResponse<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anomalies: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempts: Option<&'a Vec<FallbackAttempt>>,
    #[serde(rename = "routeDecision", skip_serializing_if = "<[_]>::is_empty")]
    pub decision: &'a [RouteDecisionFactor],
}

/// The stored request-detail row (`anomalies`, `attempts` and `routeDecision` are omitted when
/// empty).
pub fn request_detail_row(input: &DetailRowInput) -> DetailRow<'_> {
    DetailRow {
        id: &input.id,
        provider: &input.provider,
        model: &input.model,
        requested_model: &input.requested_model,
        connection_id: &input.connection_id,
        conn_name: &input.conn_name,
        conn_email: &input.conn_email,
        account: &input.account,
        api_key: &input.api_key,
        api_key_id: &input.api_key_id,
        combo: &input.combo,
        protocol: &input.protocol,
        cache_source: &input.cache_source,
        status: &input.status,
        timestamp: &input.timestamp,
        started_at: &input.started_at,
        ended_at: &input.ended_at,
        latency: DetailLatency {
            ttft: input.ttft_ms,
            total: input.total_ms,
        },
        tokens: &input.tokens,
        cost: input.cost,
        request: DetailMessages {
            messages: &input.messages,
        },
        response: DetailResponse {
            content: &input.response_content,
        },
        anomalies: input.anomalies.as_ref(),
        attempts: input.attempts.as_ref(),
        decision: &input.decision,
    }
}

// ---- daily aggregate ------------------------------------------------------------------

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

struct MemoState {
    db_path: Option<PathBuf>,
    date_key: String,
    data: Option<DailyUsageRow>,
    at: Option<Instant>,
}

/// Cache of the parsed daily aggregate for the day this process is writing. It is a cache, not
/// the source of truth: every write goes through to the database, a write failure drops it, it
/// expires after the TTL, and it is valid only for the database it was read from.
static MEMO: LazyLock<Mutex<MemoState>> = LazyLock::new(|| {
    Mutex::new(MemoState {
        db_path: None,
        date_key: String::new(),
        data: None,
        at: None,
    })
});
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
    let mut memo = MEMO.lock();
    *memo = MemoState {
        db_path: None,
        date_key: String::new(),
        data: None,
        at: None,
    };
}

fn parse_daily_data(raw: &str) -> DailyUsageRow {
    serde_json::from_str(raw).unwrap_or_default()
}

fn read_for_update(memo: &mut MemoState, repo: &Repo, date_key: &str) -> DailyUsageRow {
    let path = repo.db().path().to_path_buf();
    let ttl = Duration::from_millis(MEMO_TTL_MS.load(Ordering::Relaxed));
    if memo.db_path.as_ref() == Some(&path)
        && memo.date_key == date_key
        && memo.at.is_some_and(|at| at.elapsed() < ttl)
        && let Some(data) = &memo.data
    {
        return data.clone();
    }
    DB_READS.fetch_add(1, Ordering::Relaxed);
    // An unreadable row starts the merge empty and is not memoized: a transient read failure
    // must not cache an empty day.
    let Ok(existing) = repo.get_usage_daily(date_key) else {
        return DailyUsageRow::default();
    };
    let row = parse_daily_data(existing.as_deref().unwrap_or(""));
    *memo = MemoState {
        db_path: Some(path),
        date_key: date_key.to_owned(),
        data: Some(row.clone()),
        at: Some(Instant::now()),
    };
    row
}

/// The daily row to merge increments into: from the memo when fresh, from the database otherwise.
pub fn read_daily_usage_for_update(repo: &Repo, date_key: &str) -> DailyUsageRow {
    read_for_update(&mut MEMO.lock(), repo, date_key)
}

fn write_for_update(memo: &mut MemoState, repo: &Repo, date_key: &str, data: DailyUsageRow) {
    let Ok(json) = serde_json::to_string(&data) else {
        return;
    };
    if repo.upsert_usage_daily(date_key, &json).is_err() {
        *memo = MemoState {
            db_path: None,
            date_key: String::new(),
            data: None,
            at: None,
        };
        return;
    }
    *memo = MemoState {
        db_path: Some(repo.db().path().to_path_buf()),
        date_key: date_key.to_owned(),
        data: Some(data),
        at: Some(Instant::now()),
    };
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

/// Reads the existing daily aggregate, merges one successful request, and upserts.
pub fn upsert_daily_usage(repo: &Repo, inc: &DailyIncrement<'_>) {
    let mut memo = MEMO.lock();
    let date_key = today();
    let mut data = read_for_update(&mut memo, repo, &date_key);
    let (p, c, k, cost) = (
        inc.prompt_tokens,
        inc.completion_tokens,
        inc.cached_tokens,
        inc.cost,
    );
    data.requests += 1;
    data.prompt_tokens += p;
    data.completion_tokens += c;
    data.cached_tokens += k;
    data.cost += cost;
    data.total_prompt_tokens += p;
    data.total_completion_tokens += c;
    data.total_requests += 1;
    let (provider, model) = (inc.provider, inc.model);

    let bucket = data.by_provider.entry(provider.to_owned()).or_default();
    bucket.requests += 1;
    bucket.prompt_tokens += p;
    bucket.completion_tokens += c;
    bucket.cached_tokens += k;
    bucket.cost += cost;

    let model_bucket = data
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
    let key_bucket = data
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

    let endpoint = data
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
        let account = data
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

    let block = data.providers.entry(provider.to_owned()).or_default();
    block.prompt_tokens += p;
    block.completion_tokens += c;
    block.requests += 1;
    let model_entry = block.models.entry(model.to_owned()).or_default();
    model_entry.prompt_tokens += p;
    model_entry.completion_tokens += c;
    model_entry.requests += 1;

    write_for_update(&mut memo, repo, &date_key, data);
}

/// Merges one failed request into the day's aggregate (`canceled` requests count nothing).
pub fn upsert_daily_usage_error(repo: &Repo, provider: &str, model: &str, status: &str) {
    if status == "canceled" {
        return;
    }
    let mut memo = MEMO.lock();
    let date_key = today();
    let mut data = read_for_update(&mut memo, repo, &date_key);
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
    write_for_update(&mut memo, repo, &date_key, data);
}

// ---- request logging --------------------------------------------------------------------

fn iso_millis(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Messages of an OpenAI-shaped request body, truncated for the detail row.
pub fn extract_messages_for_logging(body: &[u8]) -> Vec<LoggedMessage> {
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    let Some(messages) = root.get("messages").and_then(Value::as_array) else {
        return Vec::new();
    };
    crate::log_content::extract_messages(messages)
}

fn loop_anomalies(body: &[u8], last_error: &str) -> Option<Value> {
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(body) else {
        return None;
    };
    let messages = root.get("messages").and_then(Value::as_array)?;
    let tools = crate::detection::extract_tool_calls_from_messages(messages);
    let findings = crate::detection::detect_loops(&tools, last_error);
    (!findings.is_empty()).then(|| serde_json::to_value(findings).unwrap_or(Value::Null))
}

/// Cost of one request under the pricing catalogue (0 when the model is unpriced).
fn request_cost(provider: &str, model: &str, usage: &busbar_core::Usage) -> f64 {
    busbar_policy::pricing::estimate_cost(
        provider,
        model,
        &busbar_policy::pricing::TokenCounts {
            prompt_tokens: usage.prompt_tokens as i64,
            completion_tokens: usage.completion_tokens as i64,
            cached_tokens: usage.cached_tokens as i64,
            cache_creation_tokens: usage.cache_creation_tokens as i64,
            reasoning_tokens: usage.reasoning_tokens as i64,
            ..busbar_policy::pricing::TokenCounts::default()
        },
    )
}

/// The failure row's tokens: Go's map carries no reasoning count.
fn failure_tokens(info: &UsageLogInfo, usage: &busbar_core::Usage) -> Value {
    let mut tokens = json!({
        "prompt_tokens": usage.prompt_tokens,
        "completion_tokens": usage.completion_tokens,
        "cached_tokens": usage.cached_tokens,
        "cache_creation_input_tokens": usage.cache_creation_tokens,
    });
    if info.saved_tokens > 0 {
        tokens["original_input_tokens"] = json!(info.original_input_tokens);
        tokens["compressed_input_tokens"] = json!(info.original_input_tokens - info.saved_tokens);
        tokens["saved_tokens"] = json!(info.saved_tokens);
        tokens["saved_percent"] = json!(info.saved_percent);
    }
    tokens
}

/// Id of a request's log row. Rows with a known id are skipped on insert, so without the random part
/// (the Go build has none) the second of two requests that end in one millisecond is lost.
fn new_request_id(now: chrono::DateTime<Utc>, model: &str) -> String {
    format!("{}-{:08x}-{model}", now.timestamp_millis(), rand::random::<u32>())
}

fn detail_tokens(info: &UsageLogInfo, usage: &busbar_core::Usage) -> DetailTokens {
    let mut tokens = DetailTokens {
        prompt_tokens: usage.prompt_tokens as i64,
        completion_tokens: usage.completion_tokens as i64,
        cached_tokens: usage.cached_tokens as i64,
        cache_creation_input_tokens: usage.cache_creation_tokens as i64,
        reasoning_tokens: usage.reasoning_tokens as i64,
        ..DetailTokens::default()
    };
    if info.saved_tokens > 0 {
        tokens.original_input_tokens = info.original_input_tokens;
        tokens.compressed_input_tokens = info.original_input_tokens - info.saved_tokens;
        tokens.saved_tokens = info.saved_tokens;
        tokens.saved_percent = info.saved_percent;
    }
    tokens
}

impl ChatState {
    /// Persists a served request: history row, request-detail row (subject to observability and
    /// tail sampling) and the daily aggregate.
    #[allow(clippy::too_many_arguments)]
    pub fn log_usage(
        &self,
        ctx: &LogContext,
        info: &UsageLogInfo,
        usage: &busbar_core::Usage,
        latency_ms: i64,
        request_body: &[u8],
        response_content: &str,
        ttft_ms: i64,
    ) {
        let now = Utc::now();
        let request_id = new_request_id(now, &info.model);
        let settings = ctx.settings.clone().or_else(|| self.settings().ok().map(std::sync::Arc::new));
        let mut response =
            truncate_detail_text(response_content, MAX_RESPONSE_CONTENT_LEN, "...[truncated]");
        // Estimates fill what the provider left at zero; every stored number below reads the
        // filled usage, and the evidence says which counters were guessed.
        let mut filled = *usage;
        let repaired = crate::usage_evidence::repair_trailing_input(&mut filled, request_body);
        // As in Node, a provider that reported its input is believed when it reports no output.
        let reported = usage.prompt_tokens > 0;
        let estimated_from =
            if reported || ctx.media_preview.is_some() { "" } else { response.as_str() };
        let mut evidence =
            crate::usage_evidence::derive_usage_evidence(&mut filled, request_body, estimated_from);
        if repaired {
            evidence.input = crate::usage_evidence::Field {
                source: crate::usage_evidence::Source::Estimated,
                method: "body_estimate",
            };
        }
        let usage = &filled;
        let cost = request_cost(&info.provider, &info.model, usage);
        // Go `logUsage`: the rate pair only rides a streamed turn, the compression summary only
        // a compressed one, and the identity pairs only when set (`ConnIdentityKV`).
        fn present(text: &str) -> Option<&str> {
            (!text.is_empty()).then_some(text)
        }
        let compressed = (info.saved_tokens > 0).then(|| {
            format!(
                "{}->{} ({}% saved)",
                info.original_input_tokens,
                info.original_input_tokens - info.saved_tokens,
                info.saved_percent
            )
        });
        let anonymous = info.connection_id.is_empty()
            && info.conn_name.is_empty()
            && info.conn_email.is_empty()
            && info.egress.is_empty();
        tracing::info!(
            tag = "usage",
            provider = %info.provider,
            model = %info.model,
            prompt = usage.prompt_tokens,
            completion = usage.completion_tokens,
            cached = usage.cached_tokens,
            cache_creation = usage.cache_creation_tokens,
            ttft_ms,
            latency_ms,
            cost,
            tok_per_sec = info.stream_rate.map(|(rate, _)| rate),
            max_gap_ms = info.stream_rate.map(|(_, gap)| gap),
            compressed = compressed.as_deref(),
            conn = present(&info.connection_id),
            connName = present(&info.conn_name),
            email = present(&info.conn_email),
            egress = present(&info.egress),
            account = anonymous.then_some("Public / Direct"),
            "logged"
        );
        busbar_resilience::observ::default_metrics().record_usage(
            &info.provider,
            &info.model,
            &info.endpoint,
            200,
            busbar_resilience::observ::UsageMetrics {
                latency: std::time::Duration::from_millis(latency_ms.max(0) as u64),
                prompt_tokens: usage.prompt_tokens as i64,
                completion_tokens: usage.completion_tokens as i64,
                cost_micros: cost * 1_000_000.0,
                ttft_millis: ttft_ms,
            },
        );
        let total = usage.prompt_tokens + usage.completion_tokens;
        let client_key = if ctx.caller_key.is_empty() {
            String::new()
        } else {
            mask_api_key(&ctx.caller_key)
        };
        let mut bundle = UsageBundleWrite {
            history: UsageHistoryWrite {
                provider: info.provider.clone(),
                model: info.model.clone(),
                connection_id: info.connection_id.clone(),
                api_key: mask_api_key(&info.api_key),
                client_key: client_key.clone(),
                endpoint: info.endpoint.clone(),
                prompt_tokens: usage.prompt_tokens as i64,
                completion_tokens: usage.completion_tokens as i64,
                cost,
                status: "success".into(),
                tokens: format!(
                    "{{\"prompt_tokens\":{},\"completion_tokens\":{},\"total_tokens\":{total},\"cached_tokens\":{},\"cache_creation_input_tokens\":{},\"reasoning_tokens\":{},{}}}",
                    usage.prompt_tokens,
                    usage.completion_tokens,
                    usage.cached_tokens,
                    usage.cache_creation_tokens,
                    usage.reasoning_tokens,
                    evidence.json_members()
                ),
                // Raw, unescaped, in this member order: the stored shape Go's format string writes,
                // then Busbar's `ms` and `ttft` for its timeline.
                meta: {
                    let timing = if latency_ms <= 0 {
                        String::new()
                    } else if ttft_ms > 0 && ttft_ms < latency_ms {
                        format!(",\"ms\":{latency_ms},\"ttft\":{ttft_ms}")
                    } else {
                        format!(",\"ms\":{latency_ms}")
                    };
                    format!(
                        "{{\"provider\":\"{}\",\"model\":\"{}\",\"connectionId\":\"{}\"{timing}}}",
                        info.provider, info.model, info.connection_id
                    )
                },
                session_tag: ctx.run_tag.clone(),
                tags: ctx.tags.clone(),
                api_key_id: ctx.key_id.clone(),
            },
            compression: ctx.compression.clone().map(|mut record| {
                record.timestamp = now.to_rfc3339_opts(SecondsFormat::Secs, true);
                record.duration_ms = latency_ms;
                record.request_id = request_id.clone();
                record.actual_prompt_tokens = usage.prompt_tokens as i64;
                record.actual_completion_tokens = usage.completion_tokens as i64;
                record.actual_total_tokens = total as i64;
                record.actual_cache_read_tokens = usage.cached_tokens as i64;
                record.actual_cache_write_tokens = usage.cache_creation_tokens as i64;
                if record.tokens_saved == 0 {
                    record.skip_reason = "no_savings".into();
                }
                record
            }),
            ..UsageBundleWrite::default()
        };
        let messages = ctx.logged_messages(request_body);
        if ctx.omit_response {
            response = OMIT_MARKER.into();
        }
        let started = info
            .started_at
            .unwrap_or_else(|| now - chrono::Duration::milliseconds(latency_ms));
        let target = DecisionTarget {
            provider: &info.provider,
            model: &info.model,
            cache_source: &info.cache_source,
        };
        let row_input = DetailRowInput {
            id: request_id.clone(),
            provider: info.provider.clone(),
            model: info.model.clone(),
            requested_model: info.requested_model.clone(),
            connection_id: info.connection_id.clone(),
            conn_name: info.conn_name.clone(),
            conn_email: info.conn_email.clone(),
            account: info.account_label().to_owned(),
            api_key: mask_api_key(&info.api_key),
            api_key_id: ctx.key_id.clone(),
            combo: info.combo_name.clone(),
            protocol: info.protocol.clone(),
            cache_source: info.cache_source.clone(),
            status: "success".into(),
            timestamp: iso_millis(now),
            started_at: iso_millis(started),
            ended_at: iso_millis(now),
            ttft_ms,
            total_ms: latency_ms,
            tokens: detail_tokens(info, usage),
            cost,
            messages,
            response_content: response,
            anomalies: loop_anomalies(request_body, ""),
            attempts: ctx
                .recorder
                .as_ref()
                .and_then(FallbackAttemptRecorder::snapshot),
            decision: ctx
                .recorder
                .as_ref()
                .map(|r| r.route_decision(Some(&target), "success", 200, latency_ms))
                .unwrap_or_default(),
        };
        if should_log_request_detail(settings.as_deref(), false)
            && self.stores_request_details(settings.as_deref())
            && keep_sampled_trace(settings.as_deref(), latency_ms, rand::random::<f64>())
        {
            bundle.detail = Some(RequestDetailWrite {
                id: request_id,
                data: crate::lanes::guardrails::redact_detail_row(
                    serde_json::to_vec(&request_detail_row(&row_input)).unwrap_or_default(),
                ),
            });
        }
        self.usage_writer.enqueue(bundle);
        if ctx.charge_session {
            busbar_policy::budget::session::charge_session(
                &ctx.caller_key,
                &ctx.session_id,
                (cost * 1_000_000.0).round() as i64,
            );
        }
        // Request-completion webhook (Go issue #2665): aggregates only; the caller key travels
        // masked and the emitter masks it again unless the operator opted out.
        if settings
            .as_ref()
            .is_some_and(|s| s.webhook_enabled && s.webhook_events.usage)
        {
            let caller_id = (!ctx.caller_key.is_empty())
                .then(|| self.repo.get_api_key_by_key(&ctx.caller_key).ok().flatten())
                .flatten()
                .map(|key| key.id)
                .unwrap_or_default();
            busbar_auth::webhook::notify(
                "usage",
                json!({
                    "event": "usage",
                    "name": "request_completed",
                    "provider": info.provider,
                    "model": info.model,
                    "endpoint": info.endpoint,
                    "apiKeyId": caller_id,
                    "apiKey": client_key,
                    "promptTokens": usage.prompt_tokens,
                    "completionTokens": usage.completion_tokens,
                    "totalTokens": total,
                    "costMicros": cost * 1_000_000.0,
                    "latencyMs": latency_ms,
                    "status": "success",
                }),
            );
        }
        let session = busbar_db::repo::AgentSessionUpsert {
            client_key,
            client_session_id: ctx.session_id.clone(),
            provider: info.provider.clone(),
            model: info.model.clone(),
            connection_id: info.connection_id.clone(),
            cost,
            success: true,
            tokens: busbar_db::repo::AgentSessionTokens {
                input: usage.prompt_tokens as i64,
                output: usage.completion_tokens as i64,
                cache_read: usage.cached_tokens as i64,
                cache_creation: usage.cache_creation_tokens as i64,
                reasoning: usage.reasoning_tokens as i64,
            },
        };
        self.usage_writer.defer(move |repo| {
            if let Err(error) = repo.upsert_agent_session(&session) {
                tracing::warn!(%error, "agent session upsert failed");
            }
        });
        let daily = (
            info.provider.clone(),
            info.model.clone(),
            info.endpoint.clone(),
            info.connection_id.clone(),
            info.api_key.clone(),
            usage.prompt_tokens as i64,
            usage.completion_tokens as i64,
            usage.cached_tokens as i64,
        );
        self.usage_writer.defer(move |repo| {
            upsert_daily_usage(
                repo,
                &DailyIncrement {
                    provider: &daily.0,
                    model: &daily.1,
                    endpoint: &daily.2,
                    connection_id: &daily.3,
                    api_key: &daily.4,
                    prompt_tokens: daily.5,
                    completion_tokens: daily.6,
                    cached_tokens: daily.7,
                    cost,
                },
            );
        });
        let loop_warning = row_input
            .anomalies
            .as_ref()
            .and_then(|findings| findings.pointer("/0/message"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.tracker.push_recent_seeded(
            busbar_policy::usagetracker::RecentRequest {
                timestamp: now.to_rfc3339_opts(SecondsFormat::Secs, true),
                model: info.model.clone(),
                provider: info.provider.clone(),
                requested_model: info.requested_model.clone(),
                combo_name: info.combo_name.clone(),
                latency_ms,
                prompt_tokens: usage.prompt_tokens as i64,
                completion_tokens: usage.completion_tokens as i64,
                cached_tokens: usage.cached_tokens as i64,
                status: "ok".into(),
                loop_warning,
                request_id: row_input.id,
            },
            Some(&self.repo),
        );
    }


    /// Persists a bounded, credential-free diagnostic for a failed or aborted request. It does
    /// not touch usageHistory totals; errors are always kept in full (never tail-sampled).
    #[allow(clippy::too_many_arguments)]
    pub fn log_failure(
        &self,
        ctx: &LogContext,
        info: &UsageLogInfo,
        usage: &busbar_core::Usage,
        error: &busbar_core::Error,
        latency_ms: i64,
        request_body: &[u8],
        response_content: &str,
    ) {
        let now = Utc::now();
        let request_id = new_request_id(now, &info.model);
        let mut status_code = match error {
            busbar_core::Error::Upstream { status, .. } if *status > 0 => *status,
            _ => 502,
        };
        if ctx.client_canceled {
            status_code = STATUS_CLIENT_CLOSED_REQUEST;
        }
        let mut message = crate::retry::extract_error_text(error.to_string().as_bytes());
        if message.is_empty()
            && let busbar_core::Error::Upstream { body, .. } = error
        {
            message = crate::retry::extract_error_text(body.as_bytes());
        }
        if message.is_empty() && ctx.client_canceled {
            message = "client canceled request".into();
        }
        if message.is_empty() {
            message = "request failed".into();
        }
        message = truncate_detail_text(&message, MAX_PERSISTED_ERROR_LEN, "...[truncated]");
        if ctx.omit_response {
            message = OMIT_MARKER.into();
        }
        let status = if ctx.client_canceled || status_code == STATUS_CLIENT_CLOSED_REQUEST {
            "canceled"
        } else {
            "error"
        };
        let settings = ctx.settings.clone().or_else(|| self.settings().ok().map(std::sync::Arc::new));
        let started = info
            .started_at
            .unwrap_or_else(|| now - chrono::Duration::milliseconds(latency_ms));
        let messages = ctx.logged_messages(request_body);
        let content = if ctx.omit_response {
            String::new()
        } else {
            truncate_detail_text(response_content, MAX_RESPONSE_CONTENT_LEN, "...[truncated]")
        };
        let mut row = json!({
            "id": request_id,
            "provider": info.provider,
            "model": info.model,
            "requestedModel": info.requested_model,
            "connectionId": info.connection_id,
            "connName": info.conn_name,
            "connEmail": info.conn_email,
            "account": info.account_label(),
            "apiKey": mask_api_key(&info.api_key),
            "apiKeyId": ctx.key_id,
            "combo": info.combo_name,
            "protocol": info.protocol,
            "cacheSource": info.cache_source,
            "status": status,
            "timestamp": iso_millis(now),
            "startedAt": iso_millis(started),
            "endedAt": iso_millis(now),
            "latency": {"ttft": 0, "total": latency_ms},
            "tokens": failure_tokens(info, usage),
            "request": {"messages": messages},
            "response": {"error": message, "status": status_code, "content": content},
        });
        let map = row.as_object_mut().expect("row is an object");
        if let Some(anomalies) = loop_anomalies(request_body, &message) {
            map.insert("anomalies".into(), anomalies);
        }
        if let Some(recorder) = &ctx.recorder {
            if let Some(attempts) = recorder.snapshot() {
                map.insert("attempts".into(), json!(attempts));
            }
            let target = DecisionTarget {
                provider: &info.provider,
                model: &info.model,
                cache_source: &info.cache_source,
            };
            let decision =
                recorder.route_decision(Some(&target), status, i64::from(status_code), latency_ms);
            map.insert("routeDecision".into(), json!(decision));
        }
        let loop_warning = map
            .get("anomalies")
            .and_then(|findings| findings.pointer("/0/message"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.tracker.push_recent_seeded(
            busbar_policy::usagetracker::RecentRequest {
                timestamp: now.to_rfc3339_opts(SecondsFormat::Secs, true),
                model: info.model.clone(),
                provider: info.provider.clone(),
                requested_model: info.requested_model.clone(),
                combo_name: info.combo_name.clone(),
                latency_ms,
                prompt_tokens: usage.prompt_tokens as i64,
                completion_tokens: usage.completion_tokens as i64,
                cached_tokens: usage.cached_tokens as i64,
                status: status.into(),
                loop_warning,
                request_id: request_id.clone(),
            },
            Some(&self.repo),
        );
        // Provider-error webhook (Go issue #2665): the status the client saw and the bounded,
        // sanitized message. Aggregates only.
        if settings
            .as_ref()
            .is_some_and(|s| s.webhook_enabled && s.webhook_events.error)
        {
            busbar_auth::webhook::notify(
                "error",
                json!({
                    "event": "error",
                    "name": "request_failed",
                    "provider": info.provider,
                    "model": info.model,
                    "endpoint": info.endpoint,
                    "statusCode": status_code,
                    "status": status,
                    "message": message,
                }),
            );
        }
        if !ctx.client_canceled {
            busbar_resilience::observ::default_metrics().record_request(
                &info.provider,
                &info.model,
                &info.endpoint,
                i32::from(status_code),
            );
        }
        let log_detail = should_log_request_detail(settings.as_deref(), true)
            && self.stores_request_details(settings.as_deref());
        let proxy_blocked = matches!(error, busbar_core::Error::Upstream { body, .. } if body.contains("\"proxy_error\""));
        let (provider, model) = (info.provider.clone(), info.model.clone());
        // The row goes to disk like any other: pasted credentials are masked out of it first.
        if log_detail {
            self.usage_writer.detail(StoredDetail {
                id: request_id,
                timestamp: String::new(),
                provider: provider.clone(),
                model: model.clone(),
                connection_id: info.connection_id.clone(),
                status: "error".into(),
                data: crate::lanes::guardrails::redact_failure_payload(row)
                    .to_string()
                    .into_bytes(),
            });
        }
        if !ctx.client_canceled {
            self.record_request_error(&provider, &model, status_code, &message);
        }
        let status = status.to_owned();
        self.usage_writer.defer(move |repo| {
            if !proxy_blocked {
                upsert_daily_usage_error(repo, &provider, &model, &status);
            }
        });
    }

    /// Also hands the writer the policy of this request's settings.
    fn stores_request_details(&self, settings: Option<&SettingsData>) -> bool {
        let Some(settings) = settings else {
            return false;
        };
        let policy = settings.request_details();
        self.usage_writer.set_detail_policy(policy);
        policy.enabled
    }

    /// Busbar `emitRequestError`: the dashboard toast and one deduped `request.error` activity row.
    fn record_request_error(&self, provider: &str, model: &str, status: u16, message: &str) {
        push_request_error(provider, model, Some(status), message);
        if !first_in_window(&format!("re|{provider}|{model}")) {
            return;
        }
        let name = if provider.is_empty() { "upstream" } else { provider };
        let slash = if model.is_empty() { "" } else { "/" };
        let brief = message.split_whitespace().collect::<Vec<_>>().join(" ");
        self.record_system_activity(NewActivity {
            kind: "request.error",
            actor: "system".into(),
            target: Some([provider, model].iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join("/")),
            summary: format!(
                "{name}{slash}{model} failed [{status}]: {}",
                brief.chars().take(140).collect::<String>()
            ),
            meta: Some(json!({"status": status, "provider": provider, "model": model})),
        });
    }

    /// Busbar's `account.cooldown` activity row for a connection just parked.
    pub(crate) fn record_cooldown(&self, parked: Cooldown<'_>) {
        let Cooldown {
            connection_id,
            connection_name,
            provider,
            model,
            seconds,
            status,
            reason,
        } = parked;
        if !first_in_window(&format!("ac|{connection_id}|{model}|{status}")) {
            return;
        }
        let name = if connection_name.is_empty() {
            connection_id.chars().take(8).collect()
        } else {
            connection_name.to_owned()
        };
        let brief = reason.split_whitespace().collect::<Vec<_>>().join(" ");
        self.record_system_activity(NewActivity {
            kind: "account.cooldown",
            actor: "system".into(),
            target: Some(format!("{provider}/{name}")),
            summary: format!(
                "{provider} \"{name}\" paused for {model} for {seconds}s [{status}]: {}",
                brief.chars().take(120).collect::<String>()
            ),
            meta: Some(json!({"status": status, "provider": provider, "model": model, "cooldownSec": seconds})),
        });
    }

    /// Writes a gateway event off the request path; provider text in it is masked first.
    fn record_system_activity(&self, mut event: NewActivity) {
        let summary = crate::lanes::guardrails::redact_failure_payload(json!({"s": event.summary}));
        event.summary = summary["s"].as_str().unwrap_or_default().chars().take(300).collect();
        self.usage_writer.defer(move |repo| {
            if let Err(error) = repo.insert_activity(&event) {
                tracing::warn!(%error, "activity write failed");
            }
        });
    }
}

#[cfg(test)]
mod ported_detail_token_tests {
    use super::*;

    #[test]
    fn requests_that_end_together_get_their_own_log_id() {
        let now = Utc::now();
        let ids: std::collections::HashSet<_> = (0..20).map(|_| new_request_id(now, "gpt-4o")).collect();
        assert_eq!(ids.len(), 20);
    }

    #[test]
    fn request_detail_tokens_match_the_stored_json_shape() {
        let base = serde_json::to_value(DetailTokens { prompt_tokens: 12_000, completion_tokens: 3_500, ..DetailTokens::default() }).expect("base tokens");
        assert_eq!(base, json!({
            "prompt_tokens":12000,"completion_tokens":3500,"cached_tokens":0,
            "cache_creation_input_tokens":0,"reasoning_tokens":0
        }));
        let full = serde_json::to_value(DetailTokens {
            prompt_tokens: 10, completion_tokens: 2, cached_tokens: 1,
            cache_creation_input_tokens: 3, reasoning_tokens: 4,
            cache_creation_5m_input_tokens: 5, cache_creation_1h_input_tokens: 6,
            original_input_tokens: 7, compressed_input_tokens: 8, saved_tokens: 9, saved_percent: 10,
        }).expect("full tokens");
        assert_eq!(full, json!({
            "prompt_tokens":10,"completion_tokens":2,"cached_tokens":1,
            "cache_creation_input_tokens":3,"reasoning_tokens":4,
            "cache_creation_5m_input_tokens":5,"cache_creation_1h_input_tokens":6,
            "original_input_tokens":7,"compressed_input_tokens":8,
            "saved_tokens":9,"saved_percent":10
        }));
        assert_ne!(base, full);
        for key in ["cache_creation_5m_input_tokens", "cache_creation_1h_input_tokens", "original_input_tokens", "compressed_input_tokens", "saved_tokens", "saved_percent"] {
            assert!(base.get(key).is_none(), "optional zero key {key} stayed: {base}");
        }
    }
}


