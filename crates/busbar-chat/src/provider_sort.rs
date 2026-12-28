//! `provider.sort`: ranks the candidates a request's provider preferences left standing by one
//! measured metric (Go `provider_sort.go`). Ranking never removes a candidate.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use busbar_db::repo::Repo;
use busbar_db::usage::ModelLatencyAgg;
use parking_lot::Mutex;

use crate::provider_prefs::{entry_matches_any, entry_provider_id, provider_id_set, split_provider_model};

pub const SORT_METRIC_PRICE: &str = "price";
pub const SORT_METRIC_LATENCY: &str = "latency";
pub const SORT_METRIC_THROUGHPUT: &str = "throughput";

/// Go `providerSortMetricsTTL`: one fold of the request ring per window.
pub const SORT_METRICS_TTL: Duration = Duration::from_secs(60);

/// Go `providerSortMetricsWindow`: how far back the throughput aggregate looks.
const SORT_METRICS_WINDOW: chrono::Duration = chrono::Duration::hours(24);

/// Lowercases, trims and validates a client-spelled metric; an unknown value reads as absent.
pub fn normalize_sort(sort: &str) -> &'static str {
    match sort.trim().to_lowercase().as_str() {
        SORT_METRIC_PRICE => SORT_METRIC_PRICE,
        SORT_METRIC_LATENCY => SORT_METRIC_LATENCY,
        SORT_METRIC_THROUGHPUT => SORT_METRIC_THROUGHPUT,
        _ => "",
    }
}

/// The database half of a snapshot (Go `sortMetricSource`).
pub trait SortMetricSource {
    fn model_latency(&self) -> busbar_db::Result<Vec<ModelLatencyAgg>>;
    fn model_tps_since(&self, since: &str) -> busbar_db::Result<HashMap<String, f64>>;
}

impl SortMetricSource for Repo {
    fn model_latency(&self) -> busbar_db::Result<Vec<ModelLatencyAgg>> {
        self.get_model_latency()
    }
    fn model_tps_since(&self, since: &str) -> busbar_db::Result<HashMap<String, f64>> {
        self.get_model_tps_since(Some(since))
    }
}

/// One ranked snapshot of the two database-backed metrics. Price reads the in-memory pricing
/// table at rank time, so a price-ranked request never touches the database. The zero value ranks
/// every candidate unknown, which keeps the strategy's order.
#[derive(Clone, Debug, Default)]
pub struct SortMetrics {
    /// `provider|model` -> mean `latency.total` in ms.
    pub latency: HashMap<String, f64>,
    /// `provider|model` -> tokens per second.
    pub tps: HashMap<String, f64>,
}

impl SortMetrics {
    /// Fills the snapshot from `source`, best-effort: a failed read leaves that metric empty.
    pub fn load(&mut self, source: &dyn SortMetricSource) {
        if let Ok(rows) = source.model_latency() {
            self.latency = rows
                .into_iter()
                .filter(|row| row.total_ms > 0 && !row.model.is_empty())
                .map(|row| (format!("{}|{}", row.provider, row.model), row.total_ms as f64))
                .collect();
        }
        let since = (chrono::Utc::now() - SORT_METRICS_WINDOW)
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        if let Ok(rows) = source.model_tps_since(&since) {
            self.tps = rows
                .into_iter()
                .filter_map(|(key, value)| {
                    let (provider, model) = split_model_parenthesized_provider(&key)?;
                    (value > 0.0).then(|| (format!("{provider}|{model}"), value))
                })
                .collect();
        }
    }

    /// One candidate's sort value for `metric`; lower is better for every metric (throughput is
    /// negated). `None` means unmeasured: it sorts after every measured one.
    pub fn value(&self, metric: &str, provider: &str, model: &str) -> Option<f64> {
        match metric {
            SORT_METRIC_PRICE => {
                let rates = busbar_policy::pricing::get_pricing_for_model(provider, model)?;
                Some((rates.input_per_1m + rates.output_per_1m) / 2.0)
            }
            SORT_METRIC_LATENCY => lookup(&self.latency, provider, model),
            SORT_METRIC_THROUGHPUT => lookup(&self.tps, provider, model).map(|value| -value),
            _ => None,
        }
    }
}

/// A bare entry names only a provider: with no model there is nothing to measure.
fn lookup(table: &HashMap<String, f64>, provider: &str, model: &str) -> Option<f64> {
    if table.is_empty() || model.is_empty() {
        return None;
    }
    table.get(&format!("{provider}|{model}")).copied()
}

/// Unpacks the aggregate's `<model> (<provider>)` spelling. The bare `<model>` key aggregates
/// providers and is dropped: a rank must never answer a provider question with a cross-provider
/// average.
fn split_model_parenthesized_provider(key: &str) -> Option<(&str, &str)> {
    let open = key.find('(')?;
    let rest = key.strip_suffix(')')?;
    let model = key[..open].trim();
    let provider = rest[open + 1..].trim();
    (!model.is_empty() && !provider.is_empty()).then_some((provider, model))
}

/// Serves the cached fold: loaded once per TTL window under the lock, so a burst of steered
/// requests costs one fold (Go `sortSnapshot`).
#[derive(Default)]
pub struct SortSnapshotCache {
    inner: Mutex<Option<(Instant, SortMetrics)>>,
}

impl SortSnapshotCache {
    pub fn snapshot(&self, source: Option<&dyn SortMetricSource>, now: Instant) -> SortMetrics {
        let Some(source) = source else {
            return SortMetrics::default();
        };
        let mut guard = self.inner.lock();
        if let Some((at, snapshot)) = guard.as_ref()
            && now.saturating_duration_since(*at) < SORT_METRICS_TTL
        {
            return snapshot.clone();
        }
        let mut snapshot = SortMetrics::default();
        snapshot.load(source);
        *guard = Some((now, snapshot.clone()));
        snapshot
    }

    /// Go `providerSortMetrics`: the snapshot a steered request sorts with, empty when the metric
    /// needs no database.
    pub fn metrics_for(&self, metric: &str, repo: Option<&Repo>) -> SortMetrics {
        if metric != SORT_METRIC_LATENCY && metric != SORT_METRIC_THROUGHPUT {
            return SortMetrics::default();
        }
        self.snapshot(repo.map(|repo| repo as &dyn SortMetricSource), Instant::now())
    }
}

/// Ranks the candidates `order` left unpinned. Order's own sequence is never touched: the pinned
/// head is preserved and only the tail is ranked.
pub fn sort_tail_by_metric(
    entries: &[String],
    order: &[String],
    prefix_to_node: &HashMap<String, String>,
    metric: &str,
    metrics: &SortMetrics,
) -> Vec<String> {
    if metric.is_empty() || entries.len() < 2 {
        return entries.to_vec();
    }
    let pinned = provider_id_set(order);
    if pinned.is_empty() {
        return sort_entries_by_metric(entries, prefix_to_node, metric, metrics);
    }
    let (mut head, tail): (Vec<String>, Vec<String>) = entries
        .iter()
        .cloned()
        .partition(|entry| entry_matches_any(&pinned, entry, prefix_to_node));
    head.extend(sort_entries_by_metric(&tail, prefix_to_node, metric, metrics));
    head
}

/// Stably ranks a list by one metric. Unmeasured candidates sort after every measured one and keep
/// their relative order; nothing is dropped.
pub fn sort_entries_by_metric(
    entries: &[String],
    prefix_to_node: &HashMap<String, String>,
    metric: &str,
    metrics: &SortMetrics,
) -> Vec<String> {
    if entries.len() < 2 || metric.is_empty() {
        return entries.to_vec();
    }
    let value = |entry: &String| {
        let (spelled, model) = split_provider_model(entry);
        let mut provider = entry_provider_id(entry, prefix_to_node);
        if provider.is_empty() {
            provider = spelled.to_owned();
        }
        metrics.value(metric, &provider, model)
    };
    let mut keyed: Vec<(Option<f64>, &String)> = entries.iter().map(|e| (value(e), e)).collect();
    keyed.sort_by(|(left, _), (right, _)| match (left, right) {
        (Some(left), Some(right)) => left.total_cmp(right),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    keyed.into_iter().map(|(_, entry)| entry.clone()).collect()
}
