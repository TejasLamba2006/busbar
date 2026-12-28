//! Go `provider_sort_test.go`.

use std::cell::Cell;
use std::collections::HashMap;
use std::time::Instant;

use busbar_chat::provider_sort::{
    SORT_METRIC_LATENCY, SORT_METRIC_PRICE, SORT_METRIC_THROUGHPUT, SORT_METRICS_TTL, SortMetricSource,
    SortMetrics, SortSnapshotCache, normalize_sort, sort_entries_by_metric, sort_tail_by_metric,
};
use busbar_db::usage::ModelLatencyAgg;

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// Counts its reads so the cache's expiry is observed rather than assumed.
struct FakeSource {
    latency_calls: Cell<usize>,
    tps_calls: Cell<usize>,
    latency: Vec<ModelLatencyAgg>,
    tps: HashMap<String, f64>,
}

impl SortMetricSource for FakeSource {
    fn model_latency(&self) -> busbar_db::Result<Vec<ModelLatencyAgg>> {
        self.latency_calls.set(self.latency_calls.get() + 1);
        Ok(self.latency.clone())
    }
    fn model_tps_since(&self, _since: &str) -> busbar_db::Result<HashMap<String, f64>> {
        self.tps_calls.set(self.tps_calls.get() + 1);
        Ok(self.tps.clone())
    }
}

// go: internal/handlers/chat/provider_sort_test.go::TestNormalizeSort
#[test]
fn normalize_sort_cases() {
    for (input, want) in [
        ("price", SORT_METRIC_PRICE),
        ("LATENCY", SORT_METRIC_LATENCY),
        ("  Throughput  ", SORT_METRIC_THROUGHPUT),
        ("throughpu", ""),
        ("", ""),
        ("none", ""),
    ] {
        assert_eq!(normalize_sort(input), want, "{input:?}");
    }
}

// go: internal/handlers/chat/provider_sort_test.go::TestSortCandidatesPrice
#[test]
fn price_ranks_cheapest_first_and_unpriced_last() {
    let candidates = strings(&["openai/gpt-5", "custom/nowhere-model", "deepseek/deepseek-chat"]);
    let got = sort_entries_by_metric(&candidates, &HashMap::new(), SORT_METRIC_PRICE, &SortMetrics::default());
    assert_eq!(got, strings(&["deepseek/deepseek-chat", "openai/gpt-5", "custom/nowhere-model"]));
}

// go: internal/handlers/chat/provider_sort_test.go::TestSortTailKeepsOrderHead
#[test]
fn sort_keeps_the_pinned_head() {
    let entries = strings(&["deepseek/deepseek-chat", "openai/gpt-5"]);
    let got = sort_tail_by_metric(&entries, &strings(&["openai"]), &HashMap::new(), SORT_METRIC_PRICE, &SortMetrics::default());
    assert_eq!(got, strings(&["openai/gpt-5", "deepseek/deepseek-chat"]));
}

// go: internal/handlers/chat/provider_sort_test.go::TestSortTailByMetricUnknownRankLastStably
#[test]
fn unmeasured_candidates_rank_last_and_keep_their_order() {
    let entries = strings(&["openai/gpt-5", "groq/llama", "deepseek/deepseek-chat"]);
    let none = HashMap::new();
    let got = sort_tail_by_metric(&entries, &[], &none, SORT_METRIC_LATENCY, &SortMetrics::default());
    assert_eq!(got, entries, "a cold snapshot must not reorder the list");

    let measured = SortMetrics {
        latency: HashMap::from([("openai|gpt-5".to_owned(), 900.0), ("groq|llama".to_owned(), 300.0)]),
        tps: HashMap::new(),
    };
    let got = sort_tail_by_metric(&entries, &[], &none, SORT_METRIC_LATENCY, &measured);
    assert_eq!(got, strings(&["groq/llama", "openai/gpt-5", "deepseek/deepseek-chat"]));
}

// go: internal/handlers/chat/provider_sort_test.go::TestSortMetricsThroughputRanksHighestFirst
#[test]
fn throughput_is_negated_so_the_fastest_ranks_first() {
    let metrics = SortMetrics {
        latency: HashMap::new(),
        tps: HashMap::from([("slow|model".to_owned(), 40.0), ("fast|model".to_owned(), 120.0)]),
    };
    let fast = metrics.value(SORT_METRIC_THROUGHPUT, "fast", "model").expect("fast pair measured");
    let slow = metrics.value(SORT_METRIC_THROUGHPUT, "slow", "model").expect("slow pair measured");
    assert!(fast < slow, "fast = {fast}, slow = {slow}");
    assert!(metrics.value(SORT_METRIC_THROUGHPUT, "missing", "model").is_none());
}

// go: internal/handlers/chat/provider_sort_test.go::TestSortSnapshotCacheServesOneFoldPerWindow
#[test]
fn the_snapshot_cache_folds_once_per_window() {
    let source = FakeSource {
        latency_calls: Cell::new(0),
        tps_calls: Cell::new(0),
        latency: vec![ModelLatencyAgg {
            provider: "openai".into(),
            model: "gpt-5".into(),
            ttft_ms: 0,
            total_ms: 500,
            samples: 1,
        }],
        tps: HashMap::from([("gpt-5 (openai)".to_owned(), 90.0)]),
    };
    let cache = SortSnapshotCache::default();
    let start = Instant::now();

    let first = cache.snapshot(Some(&source), start);
    assert_eq!((source.latency_calls.get(), source.tps_calls.get()), (1, 1));
    assert_eq!(first.latency.get("openai|gpt-5"), Some(&500.0));
    assert_eq!(
        first.tps.get("openai|gpt-5"),
        Some(&90.0),
        "the model (provider) spelling is remapped onto provider|model"
    );

    let second = cache.snapshot(Some(&source), start);
    assert_eq!(second.latency.get("openai|gpt-5"), Some(&500.0));
    assert_eq!((source.latency_calls.get(), source.tps_calls.get()), (1, 1), "the TTL cache must serve it");

    let _ = cache.snapshot(Some(&source), start + SORT_METRICS_TTL * 2);
    assert_eq!(source.latency_calls.get(), 2, "an expired snapshot must re-fold");
}

// go: internal/handlers/chat/provider_sort_test.go::TestProviderSortMetricsSkipsTheDatabaseForPrice
#[test]
fn price_needs_no_database_snapshot() {
    let snapshot = SortSnapshotCache::default().metrics_for(SORT_METRIC_PRICE, None);
    assert!(snapshot.latency.is_empty() && snapshot.tps.is_empty());
    let value = snapshot.value(SORT_METRIC_PRICE, "deepseek", "deepseek-chat");
    assert!(value.is_some_and(|value| value > 0.0), "{value:?}");
}

// go: internal/handlers/chat/provider_sort_test.go::TestSortSnapshotIsInertWithoutSource
#[test]
fn the_snapshot_is_inert_without_a_source() {
    let snapshot = SortSnapshotCache::default().snapshot(None, Instant::now());
    assert!(snapshot.latency.is_empty() && snapshot.tps.is_empty());
}
