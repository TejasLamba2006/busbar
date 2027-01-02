//! Prometheus metrics with isolated registries, bounded labels and secret filtering.

use prometheus::{CounterVec, Encoder, HistogramOpts, HistogramVec, Opts, Registry};
use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};

/// Token metric kind labels.
pub const TOKEN_KIND_PROMPT: &str = "prompt";
/// Completion token metric kind label.
pub const TOKEN_KIND_COMPLETION: &str = "completion";
/// Fallback reason for upstream errors.
pub const FALLBACK_UPSTREAM_ERROR: &str = "upstream_error";
/// Fallback reason for absent connection.
pub const FALLBACK_NO_CONNECTION: &str = "no_connection";
/// Fallback reason for unhealthy target.
pub const FALLBACK_UNHEALTHY: &str = "unhealthy";
const MAX_LABEL_LEN: usize = 64;
/// Provider and model names come from clients, and every new one would add series that live until
/// restart.
/// shortcut: first come keeps its name, so junk can crowd out later real names; admit only
/// served or catalogued names if that is ever seen.
const MAX_CLIENT_LABELS: usize = 500;
const OTHER: &str = "other";
const UNKNOWN: &str = "unknown";
const LATENCY: &[f64] = &[0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0];
const TTFT: &[f64] = &[0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 15.0, 30.0];
const QUEUE: &[f64] = &[
    0.001, 0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0,
];
/// Returns normalized limiter scope label.
pub fn rate_limit_scope(scope: &str) -> &'static str {
    match scope {
        "tpm" => "tpm",
        "concurrency" => "concurrency",
        "token_quota" => "token_quota",
        _ => "rpm",
    }
}
/// Returns bounded metric label, replacing empty and credential-shaped inputs.
pub fn label(value: &str) -> String {
    let value = value.trim();
    if value.is_empty() || looks_like_credential(value) {
        return UNKNOWN.into();
    }
    value.chars().take(MAX_LABEL_LEN).collect()
}
fn looks_like_credential(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("sk-")
        || lower.starts_with("sk_")
        || lower.starts_with("bearer ")
        || lower.starts_with("bearer\t")
    {
        return true;
    }
    if value.len() < 24 || value.contains(['-', '_', '/', '.', ':', ' ']) {
        return false;
    }
    let (mut digits, mut lower_count, mut upper_count) = (0, 0, 0);
    for b in value.bytes() {
        match b {
            b'0'..=b'9' => digits += 1,
            b'a'..=b'z' => lower_count += 1,
            b'A'..=b'Z' => upper_count += 1,
            _ => return false,
        }
    }
    upper_count > 0 && digits > 0 && digits + lower_count + upper_count == value.len()
}
/// Short stable non-reversible credential reference.
pub fn key_ref(value: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        return UNKNOWN.into();
    }
    use sha2::Digest;
    let hash = sha2::Sha256::digest(value.as_bytes());
    hex::encode(&hash[..4])
}

/// Single event recorded by usage instrumentation.
#[derive(Debug, Clone, Copy)]
pub struct UsageMetrics {
    pub latency: Duration,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cost_micros: f64,
    pub ttft_millis: i64,
}
/// One metrics registry and all collectors registered into it.
pub struct Metrics {
    registry: Registry,
    requests: CounterVec,
    duration: HistogramVec,
    ttft: HistogramVec,
    tokens: CounterVec,
    cost: CounterVec,
    fallbacks: CounterVec,
    upstream_errors: CounterVec,
    rejects: CounterVec,
    queue: HistogramVec,
    guardrail_decisions: CounterVec,
    guardrail_eval: HistogramVec,
    providers: SeenLabels,
    models: SeenLabels,
}
#[derive(Default)]
struct SeenLabels(std::sync::Mutex<std::collections::HashSet<String>>);
impl SeenLabels {
    fn admit(&self, value: &str) -> String {
        let value = label(value);
        let mut seen = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if seen.contains(&value) {
            return value;
        }
        if seen.len() >= MAX_CLIENT_LABELS {
            return OTHER.into();
        }
        seen.insert(value.clone());
        value
    }
}
impl Metrics {
    /// Creates collectors on a new isolated registry.
    pub fn new() -> Self {
        let registry = Registry::new();
        let requests = counter(
            "router_requests_total",
            "Completed gateway requests by provider, model, endpoint and outcome.",
            &["provider", "model", "endpoint", "status"],
        );
        let duration = histogram(
            "router_request_duration_seconds",
            "End-to-end gateway request duration.",
            &["provider", "model"],
            LATENCY,
        );
        let ttft = histogram(
            "router_time_to_first_token_seconds",
            "Time to first streamed chunk.",
            &["provider", "model"],
            TTFT,
        );
        let tokens = counter(
            "router_tokens_total",
            "Billed tokens by kind.",
            &["provider", "model", "kind"],
        );
        let cost = counter(
            "router_cost_micros_total",
            "Estimated spend in micro-units.",
            &["provider", "model"],
        );
        let fallbacks = counter(
            "router_fallbacks_total",
            "Requests moved to another upstream.",
            &["provider", "model", "reason"],
        );
        let upstream_errors = counter(
            "router_upstream_errors_total",
            "Upstream errors by status.",
            &["provider", "model", "status"],
        );
        let rejects = counter(
            "router_rate_limit_rejects_total",
            "Rate-limiter rejects.",
            &["scope", "key"],
        );
        let queue = histogram(
            "router_rate_limit_queue_seconds",
            "Wait for free concurrency slot.",
            &["scope"],
            QUEUE,
        );
        let guardrail_decisions = counter(
            "router_guardrail_decisions_total",
            "Guardrail decisions.",
            &["detector", "action", "direction"],
        );
        let guardrail_eval = histogram(
            "router_guardrail_eval_seconds",
            "Guardrail scan time.",
            &["direction"],
            &[
                0.0001, 0.00025, 0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.1, 1.0,
            ],
        );
        let collectors: Vec<Box<dyn prometheus::core::Collector>> = vec![
            Box::new(requests.clone()),
            Box::new(duration.clone()),
            Box::new(ttft.clone()),
            Box::new(tokens.clone()),
            Box::new(cost.clone()),
            Box::new(fallbacks.clone()),
            Box::new(upstream_errors.clone()),
            Box::new(rejects.clone()),
            Box::new(queue.clone()),
            Box::new(guardrail_decisions.clone()),
            Box::new(guardrail_eval.clone()),
        ];
        for collector in collectors {
            let _ = registry.register(collector);
        }
        Self {
            registry,
            requests,
            duration,
            ttft,
            tokens,
            cost,
            fallbacks,
            upstream_errors,
            rejects,
            queue,
            guardrail_decisions,
            guardrail_eval,
            providers: Default::default(),
            models: Default::default(),
        }
    }
    /// Private registry for gathering or operator collectors.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }
    /// Counts one completed request.
    pub fn record_request(&self, p: &str, m: &str, e: &str, status: i32) {
        self.requests
            .with_label_values(&[&self.providers.admit(p), &self.models.admit(m), &label(e), &status_label(status)])
            .inc()
    }
    /// Observes request latency.
    pub fn record_duration(&self, p: &str, m: &str, d: Duration) {
        self.duration
            .with_label_values(&[&self.providers.admit(p), &self.models.admit(m)])
            .observe(d.as_secs_f64())
    }
    /// Observes TTFT only when positive.
    pub fn record_ttft(&self, p: &str, m: &str, ms: i64) {
        if ms > 0 {
            self.ttft
                .with_label_values(&[&self.providers.admit(p), &self.models.admit(m)])
                .observe(ms as f64 / 1000.0)
        }
    }
    /// Adds positive token count.
    pub fn add_tokens(&self, p: &str, m: &str, kind: &str, n: i64) {
        if n > 0 {
            self.tokens
                .with_label_values(&[&self.providers.admit(p), &self.models.admit(m), &label(kind)])
                .inc_by(n as f64)
        }
    }
    /// Adds positive finite estimated cost.
    pub fn add_cost_micros(&self, p: &str, m: &str, n: f64) {
        if n.is_finite() && n > 0.0 {
            self.cost
                .with_label_values(&[&self.providers.admit(p), &self.models.admit(m)])
                .inc_by(n)
        }
    }
    /// Counts fallback move.
    pub fn inc_fallback(&self, p: &str, m: &str, r: &str) {
        self.fallbacks
            .with_label_values(&[&self.providers.admit(p), &self.models.admit(m), &label(r)])
            .inc()
    }
    /// Counts upstream error.
    pub fn inc_upstream_error(&self, p: &str, m: &str, status: i32) {
        self.upstream_errors
            .with_label_values(&[&self.providers.admit(p), &self.models.admit(m), &status_label(status)])
            .inc()
    }
    /// Counts rate-limit rejection without exposing key.
    pub fn inc_rate_limit_reject(&self, scope: &str, key: &str) {
        self.rejects
            .with_label_values(&[&label(scope), &key_ref(key)])
            .inc()
    }
    /// Observes default API-key queue wait.
    pub fn observe_rate_limit_queue_wait(&self, seconds: f64) {
        self.observe_rate_limit_queue_wait_for("api_key", seconds)
    }
    /// Observes queue wait for limiter scope.
    pub fn observe_rate_limit_queue_wait_for(&self, scope: &str, seconds: f64) {
        if seconds.is_finite() && seconds >= 0.0 {
            self.queue
                .with_label_values(&[&label(scope)])
                .observe(seconds)
        }
    }
    /// Records guardrail decision and evaluation duration.
    pub fn record_guardrail_decision(
        &self,
        detector: &str,
        action: &str,
        direction: &str,
        duration: Duration,
    ) {
        self.guardrail_decisions
            .with_label_values(&[&label(detector), &label(action), &label(direction)])
            .inc();
        self.guardrail_eval
            .with_label_values(&[&label(direction)])
            .observe(duration.as_secs_f64())
    }
    /// Records request, duration, TTFT, tokens, and cost together.
    pub fn record_usage(&self, p: &str, m: &str, e: &str, status: i32, usage: UsageMetrics) {
        self.record_request(p, m, e, status);
        self.record_duration(p, m, usage.latency);
        self.record_ttft(p, m, usage.ttft_millis);
        self.add_tokens(p, m, TOKEN_KIND_PROMPT, usage.prompt_tokens);
        self.add_tokens(p, m, TOKEN_KIND_COMPLETION, usage.completion_tokens);
        self.add_cost_micros(p, m, usage.cost_micros)
    }
    /// Creates HTTP handler for this registry exposition.
    pub fn handler(&self) -> impl axum::response::IntoResponse {
        let encoder = prometheus::TextEncoder::new();
        let families = self.registry.gather();
        let mut body = Vec::new();
        let _ = encoder.encode(&families, &mut body);
        (
            axum::http::StatusCode::OK,
            [(
                axum::http::header::CONTENT_TYPE,
                encoder.format_type().to_owned(),
            )],
            body,
        )
    }
}
impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}
fn counter(name: &str, help: &str, labels: &[&str]) -> CounterVec {
    CounterVec::new(Opts::new(name, help), labels).expect("static metric definition")
}
fn histogram(name: &str, help: &str, labels: &[&str], buckets: &[f64]) -> HistogramVec {
    HistogramVec::new(
        HistogramOpts::new(name, help).buckets(buckets.to_vec()),
        labels,
    )
    .expect("static metric definition")
}
fn status_label(s: i32) -> String {
    if s <= 0 {
        UNKNOWN.into()
    } else {
        label(&s.to_string())
    }
}
static DEFAULT: LazyLock<Arc<Metrics>> = LazyLock::new(|| Arc::new(Metrics::new()));
/// Shared process-wide registry.
pub fn default_metrics() -> Arc<Metrics> {
    DEFAULT.clone()
}
/// Handler for default registry.
pub fn handler() -> impl axum::response::IntoResponse {
    DEFAULT.handler()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;
    #[test]
    fn isolated_metric_registry_records_usage() {
        let a = Metrics::new();
        let b = Metrics::new();
        a.record_usage(
            "claude",
            "opus",
            "/v1/messages",
            200,
            UsageMetrics {
                latency: Duration::from_secs(2),
                prompt_tokens: 10,
                completion_tokens: 5,
                cost_micros: 1.5,
                ttft_millis: 800,
            },
        );
        assert_eq!(a.registry.gather().len(), 5);
        assert!(b.registry.gather().is_empty());
        a.observe_rate_limit_queue_wait(0.1);
        a.inc_rate_limit_reject("api_key", "sk-secret");
        let response = a.handler().into_response();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
    }
    #[test]
    fn labels_and_key_refs_are_bounded_and_private() {
        assert_eq!(label(""), "unknown");
        assert_eq!(label("sk-secret"), "unknown");
        assert_eq!(
            label("sk-ant-api03-REALLOOKINGSECRET0000000000000000"),
            "unknown"
        );
        assert_eq!(label(&"x".repeat(500)).len(), MAX_LABEL_LEN);
        assert_eq!(key_ref("key-1"), key_ref("key-1"));
        assert_ne!(key_ref("key-1"), key_ref("key-2"));
        assert_eq!(key_ref("").len(), UNKNOWN.len());
    }
}
