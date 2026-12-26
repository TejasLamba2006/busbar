//! Lightweight in-process request tracing with latency percentiles per provider+model, exported
//! over an HTTP debug endpoint (Go `internal/tracing`). Dependency-free: swap for OpenTelemetry
//! when an OTLP collector is needed.

use serde::Serialize;
use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex, MutexGuard},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

/// Spans kept in memory (a ring: the oldest are dropped).
const LIMIT: usize = 2000;

/// One completed upstream request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Span {
    pub provider: String,
    pub model: String,
    pub status: String,
    pub duration_ms: i64,
    #[serde(rename = "ttftMs", skip_serializing_if = "is_zero")]
    pub ttft_ms: i64,
    /// Unix milliseconds; zero is stamped at record time.
    pub at: i64,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

/// The p50/p95/p99 latency summary for one provider+model key.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LatencyStats {
    pub key: String,
    pub count: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub errors: usize,
    pub last_at: i64,
    pub uptime_secs: i64,
}

static SPANS: LazyLock<Mutex<Vec<Span>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);

fn spans() -> MutexGuard<'static, Vec<Span>> {
    SPANS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Appends a completed span, trimming the ring to its limit.
pub fn record(mut span: Span) {
    if span.at == 0 {
        span.at = now_ms();
    }
    let mut spans = spans();
    spans.push(span);
    if spans.len() > LIMIT {
        let excess = spans.len() - LIMIT;
        spans.drain(..excess);
    }
}

/// The last `n` spans (`n == 0` returns all kept).
pub fn recent(n: usize) -> Vec<Span> {
    let spans = spans();
    let start = if n == 0 {
        0
    } else {
        spans.len().saturating_sub(n)
    };
    spans[start..].to_vec()
}

/// Aggregates spans into per provider+model latency stats, sorted by key.
pub fn latency_by_key() -> Vec<LatencyStats> {
    let spans = spans();
    let mut buckets = BTreeMap::<String, (Vec<i64>, usize, i64)>::new();
    for span in spans.iter() {
        let entry = buckets
            .entry(format!("{}/{}", span.provider, span.model))
            .or_default();
        entry.0.push(span.duration_ms);
        if span.status != "200" {
            entry.1 += 1;
        }
        entry.2 = entry.2.max(span.at);
    }
    let uptime_secs = STARTED.elapsed().as_secs() as i64;
    buckets
        .into_iter()
        .map(|(key, (durations, errors, last_at))| LatencyStats {
            key,
            count: durations.len(),
            p50_ms: percentile(&durations, 50.0),
            p95_ms: percentile(&durations, 95.0),
            p99_ms: percentile(&durations, 99.0),
            errors,
            last_at,
            uptime_secs,
        })
        .collect()
}

/// The `p`-th percentile (0..100) of `durations`, nearest-rank.
pub fn percentile(durations: &[i64], p: f64) -> f64 {
    if durations.is_empty() {
        return 0.0;
    }
    let mut sorted = durations.to_vec();
    sorted.sort_unstable();
    let rank = (p / 100.0 * sorted.len() as f64).ceil() as i64 - 1;
    sorted[rank.clamp(0, sorted.len() as i64 - 1) as usize] as f64
}

/// Recent-traces payload for the debug endpoint.
pub fn json(n: usize) -> serde_json::Result<Vec<u8>> {
    #[derive(Serialize)]
    struct Payload {
        spans: Vec<Span>,
        latency: Vec<LatencyStats>,
    }
    serde_json::to_vec(&Payload {
        spans: recent(n),
        latency: latency_by_key(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // go: internal/tracing/tracing_test.go::TestPercentile
    #[test]
    fn nearest_rank_percentile() {
        assert_eq!(percentile(&[], 95.0), 0.0, "empty");
        let durations = [100, 200, 300, 400, 500];
        assert_eq!(percentile(&durations, 50.0), 300.0, "p50");
        assert_eq!(percentile(&durations, 95.0), 500.0, "p95");
    }

    // go: internal/tracing/tracing_test.go::TestRecordAndLatencyByKey
    #[test]
    fn record_and_latency_by_key() {
        let span = |provider: &str, model: &str, status: &str, duration_ms| Span {
            provider: provider.into(),
            model: model.into(),
            status: status.into(),
            duration_ms,
            ..Span::default()
        };
        record(span("openai", "gpt-4o", "200", 100));
        record(span("openai", "gpt-4o", "200", 200));
        record(span("openai", "gpt-4o", "429", 50));
        record(span("deepseek", "v3", "200", 900));

        let stats = latency_by_key();
        assert_eq!(stats.len(), 2, "expected 2 keys: {stats:?}");
        let by_key = |key: &str| {
            stats
                .iter()
                .find(|s| s.key == key)
                .unwrap_or_else(|| panic!("missing {key}: {stats:?}"))
        };
        let (openai, deepseek) = (by_key("openai/gpt-4o"), by_key("deepseek/v3"));
        assert_eq!((openai.count, openai.errors), (3, 1));
        assert_eq!(openai.p50_ms, 100.0);
        assert_eq!((deepseek.count, deepseek.p50_ms), (1, 900.0));
        assert!(
            openai.last_at > 0,
            "spans without a timestamp are stamped at record time"
        );
        let payload: serde_json::Value = serde_json::from_slice(&json(0).unwrap()).unwrap();
        assert_eq!(payload["latency"][0]["key"], "deepseek/v3", "sorted by key");
        assert!(
            payload["spans"][0].get("ttftMs").is_none(),
            "a zero ttft is omitted"
        );
    }
}
