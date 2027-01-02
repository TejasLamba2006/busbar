use axum::response::IntoResponse;
use busbar_resilience::observ::{
    Metrics, TOKEN_KIND_COMPLETION, TOKEN_KIND_PROMPT, UsageMetrics, default_metrics, handler,
    key_ref, label,
};
use std::collections::BTreeMap;
use std::time::Duration;

/// The shape of a real gateway credential; it must never reach a label.
const PLAINTEXT_KEY: &str = "sk-ant-api03-REALLOOKINGSECRET0000000000000000";

/// One series of a family: its label set and its counter value / histogram sample count.
fn series(metrics: &Metrics, name: &str) -> Vec<(BTreeMap<String, String>, f64)> {
    metrics
        .registry()
        .gather()
        .into_iter()
        .filter(|family| family.name() == name)
        .flat_map(|family| family.get_metric().to_vec())
        .map(|metric| {
            let labels = metric
                .get_label()
                .iter()
                .map(|l| (l.name().to_owned(), l.value().to_owned()))
                .collect();
            let histogram = metric.get_histogram();
            let value = if histogram.get_sample_count() > 0 {
                histogram.get_sample_count() as f64
            } else {
                metric.get_counter().get_value()
            };
            (labels, value)
        })
        .collect()
}

fn family_value(metrics: &Metrics, name: &str) -> f64 {
    series(metrics, name).iter().map(|(_, value)| value).sum()
}

fn family_labels(metrics: &Metrics, name: &str) -> BTreeMap<String, String> {
    series(metrics, name)
        .into_iter()
        .flat_map(|(labels, _)| labels)
        .collect()
}

async fn exposition(response: impl IntoResponse) -> (u16, String) {
    let response = response.into_response();
    let status = response.status().as_u16();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    (
        status,
        String::from_utf8(body.to_vec()).expect("utf8 exposition"),
    )
}

fn unit_usage(prompt: i64, completion: i64, cost_micros: f64, ttft_millis: i64) -> UsageMetrics {
    UsageMetrics {
        latency: Duration::from_secs(2),
        prompt_tokens: prompt,
        completion_tokens: completion,
        cost_micros,
        ttft_millis,
    }
}

// go: internal/observ/metrics_test.go::TestRecordRequestLabels
#[test]
fn record_request_labels() {
    type Case<'a> = (
        &'a str,
        (&'a str, &'a str, &'a str, i32),
        [(&'a str, &'a str); 4],
    );
    let cases: [Case; 3] = [
        (
            "full set",
            ("claude", "claude-opus-4", "/v1/messages", 200),
            [
                ("provider", "claude"),
                ("model", "claude-opus-4"),
                ("endpoint", "/v1/messages"),
                ("status", "200"),
            ],
        ),
        (
            "empty values become unknown",
            ("", "", "", 0),
            [
                ("provider", "unknown"),
                ("model", "unknown"),
                ("endpoint", "unknown"),
                ("status", "unknown"),
            ],
        ),
        (
            "error status",
            ("openai", "gpt-5", "/v1/chat/completions", 502),
            [
                ("provider", "openai"),
                ("model", "gpt-5"),
                ("endpoint", "/v1/chat/completions"),
                ("status", "502"),
            ],
        ),
    ];
    for (name, (provider, model, endpoint, status), want) in cases {
        let metrics = Metrics::new();
        metrics.record_request(provider, model, endpoint, status);
        assert_eq!(
            family_value(&metrics, "router_requests_total"),
            1.0,
            "{name}"
        );
        let labels = family_labels(&metrics, "router_requests_total");
        for (key, value) in want {
            assert_eq!(
                labels.get(key).map(String::as_str),
                Some(value),
                "{name}: label {key}"
            );
        }
    }
}

// go: internal/observ/metrics_test.go::TestRecordUsage
#[test]
fn record_usage_series() {
    // (name, provider, model, usage, tokens, cost, ttft samples)
    let cases = [
        (
            "non streaming turn records no ttft",
            "claude",
            "opus",
            unit_usage(120, 40, 1500.0, 0),
            160.0,
            1500.0,
            0.0,
        ),
        (
            "streaming turn records ttft",
            "claude",
            "opus",
            unit_usage(120, 40, 1500.0, 850),
            160.0,
            1500.0,
            1.0,
        ),
        (
            "zero tokens are dropped",
            "openai",
            "gpt-5",
            unit_usage(0, 0, 0.0, 0),
            0.0,
            0.0,
            0.0,
        ),
    ];
    for (name, provider, model, usage, tokens, cost, ttft) in cases {
        let metrics = Metrics::new();
        metrics.record_usage(provider, model, "/v1/messages", 200, usage);
        assert_eq!(
            family_value(&metrics, "router_tokens_total"),
            tokens,
            "{name}: tokens"
        );
        assert_eq!(
            family_value(&metrics, "router_cost_micros_total"),
            cost,
            "{name}: cost"
        );
        assert_eq!(
            family_value(&metrics, "router_time_to_first_token_seconds"),
            ttft,
            "{name}: ttft samples"
        );
        assert_eq!(
            family_value(&metrics, "router_request_duration_seconds"),
            1.0,
            "{name}: duration samples"
        );
    }
}

// go: internal/observ/metrics_test.go::TestTokenKindsAreSeparateSeries
#[test]
fn token_kinds_are_separate_series() {
    let metrics = Metrics::new();
    metrics.add_tokens("claude", "opus", TOKEN_KIND_PROMPT, 10);
    metrics.add_tokens("claude", "opus", TOKEN_KIND_COMPLETION, 5);
    let by_kind: BTreeMap<String, f64> = series(&metrics, "router_tokens_total")
        .into_iter()
        .map(|(labels, value)| (labels["kind"].clone(), value))
        .collect();
    assert_eq!(
        by_kind,
        BTreeMap::from([
            (TOKEN_KIND_PROMPT.to_owned(), 10.0),
            (TOKEN_KIND_COMPLETION.to_owned(), 5.0)
        ])
    );
}

// go: internal/observ/metrics_test.go::TestRegistryIsolation
#[test]
fn registry_isolation() {
    let (a, b) = (Metrics::new(), Metrics::new());
    a.record_request("claude", "opus", "/v1/messages", 200);
    assert_eq!(
        family_value(&b, "router_requests_total"),
        0.0,
        "second instance saw requests: registries are shared"
    );
    assert_eq!(family_value(&a, "router_requests_total"), 1.0);
}

// go: internal/observ/metrics_test.go::TestNoPlaintextKeyInAnyLabel
#[tokio::test]
async fn no_plaintext_key_in_any_label() {
    let metrics = Metrics::new();
    // Every entry point that could plausibly be handed a credential.
    metrics.record_request("claude", "opus", "/v1/messages", 200);
    metrics.record_request(PLAINTEXT_KEY, PLAINTEXT_KEY, PLAINTEXT_KEY, 200);
    metrics.add_tokens(PLAINTEXT_KEY, "opus", TOKEN_KIND_PROMPT, 1);
    metrics.add_cost_micros(PLAINTEXT_KEY, "opus", 1.0);
    metrics.record_ttft(PLAINTEXT_KEY, "opus", 10);
    metrics.inc_fallback(PLAINTEXT_KEY, "opus", PLAINTEXT_KEY);
    // A client inventing model names cannot grow the series without limit.
    let flooded = Metrics::new();
    for index in 0..1000 {
        flooded.inc_fallback("openai", &format!("made-up-{index}"), "unhealthy");
    }
    let series: usize = flooded.registry().gather().iter().map(|family| family.get_metric().len()).sum();
    assert_eq!(series, 501);
    metrics.inc_upstream_error(PLAINTEXT_KEY, "opus", 500);
    metrics.inc_rate_limit_reject("api_key", PLAINTEXT_KEY);

    let (status, body) = exposition(metrics.handler()).await;
    assert_eq!(status, 200);
    assert!(
        !body.contains(PLAINTEXT_KEY),
        "plaintext API key appeared in the exposition output"
    );

    // The rate-limit counter keeps per-key visibility through a derived id.
    let labels = family_labels(&metrics, "router_rate_limit_rejects_total");
    assert_ne!(
        labels["key"], PLAINTEXT_KEY,
        "rate limit reject stored the raw key as a label"
    );
    assert_eq!(labels["key"], key_ref(PLAINTEXT_KEY));
}

// go: internal/observ/metrics_test.go::TestKeyRefIsStableAndBounded
#[test]
fn key_ref_is_stable_and_bounded() {
    let (a, b) = (key_ref("key-1"), key_ref("key-1"));
    assert_eq!(a, b, "KeyRef is not stable");
    assert!(a.len() <= 16, "KeyRef length = {}, want <= 16", a.len());
    assert_ne!(
        a,
        key_ref("key-2"),
        "distinct keys produced the same KeyRef"
    );
    assert_eq!(key_ref(""), "unknown");
}

// go: internal/observ/metrics_test.go::TestLabelBounds
#[test]
fn label_bounds() {
    assert_eq!(label(&"m".repeat(500)).len(), 64);
    assert_eq!(label("   "), "unknown");
}

// go: internal/observ/metrics_test.go::TestDefaultIsStableAndShared
#[tokio::test]
async fn default_is_stable_and_shared() {
    assert!(
        std::sync::Arc::ptr_eq(&default_metrics(), &default_metrics()),
        "default_metrics() returned two different instances"
    );
    // The package-level handler must serve the same instance the helpers record into.
    default_metrics().record_request("claude", "unique-model-marker", "/v1/messages", 200);
    let (_, body) = exposition(handler()).await;
    assert!(
        body.contains("unique-model-marker"),
        "handler() did not serve the default instance's registry"
    );
}

// go: internal/observ/metrics_queue_test.go::TestRateLimitQueueWaitIsObserved
#[test]
fn rate_limit_queue_wait_is_observed() {
    let metrics = Metrics::new();
    for seconds in [0.02, 0.5, 3.0] {
        metrics.observe_rate_limit_queue_wait(seconds);
    }
    assert_eq!(
        family_value(&metrics, "router_rate_limit_queue_seconds"),
        3.0
    );
    assert_eq!(
        family_labels(&metrics, "router_rate_limit_queue_seconds")["scope"],
        "api_key"
    );
}

// go: internal/observ/metrics_queue_test.go::TestRateLimitQueueWaitIsolatedPerRegistry
#[test]
fn rate_limit_queue_wait_is_isolated_per_registry() {
    let (a, b) = (Metrics::new(), Metrics::new());
    a.observe_rate_limit_queue_wait(1.0);
    assert_eq!(
        family_value(&b, "router_rate_limit_queue_seconds"),
        0.0,
        "second registry saw queue samples"
    );
    assert_eq!(family_value(&a, "router_rate_limit_queue_seconds"), 1.0);
}

// go: internal/observ/metrics_queue_test.go::TestQueueHistogramHasNoKeyLabel
#[tokio::test]
async fn queue_histogram_has_no_key_label() {
    let metrics = Metrics::new();
    metrics.observe_rate_limit_queue_wait(0.25);
    let (status, body) = exposition(metrics.handler()).await;
    assert_eq!(status, 200);
    assert!(
        body.contains("router_rate_limit_queue_seconds"),
        "the queue histogram is not present in the exposition output"
    );
    assert!(
        !body.contains("router_rate_limit_queue_seconds_bucket{key="),
        "queue histogram carries a key label"
    );
}
