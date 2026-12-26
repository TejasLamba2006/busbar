//! Per-request fallback-attempt trail and recorded routing decision (Go `attempt_recorder.go`,
//! `route_decision.go`, `route_headers.go`).

use std::sync::Arc;

use http::{HeaderMap, HeaderName, HeaderValue};
use nr_core::Error;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::smart_router::SmartRouteState;

pub const MAX_FALLBACK_ATTEMPTS: usize = 10;
pub const MAX_PERSISTED_ERROR_LEN: usize = 512;
pub const ANTI_FLAKY_RETRY_HEADER: &str = "x-9router-antiflaky-retries";

/// One failed or served attempt of a request's fallback walk.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FallbackAttempt {
    pub connection_id: String,
    pub account: String,
    pub provider: String,
    pub model: String,
    pub status_code: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    pub latency_ms: i64,
}

/// One recorded routing fact: the value plus the scorer's own weight and contribution.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RouteDecisionFactor {
    pub name: String,
    pub value: String,
    /// positive | warning | negative | neutral
    pub status: String,
    pub weight: f64,
    pub contribution: f64,
}

/// What a recorded request detail row needs to name the target of a decision.
#[derive(Clone, Debug, Default)]
pub struct DecisionTarget<'a> {
    pub provider: &'a str,
    pub model: &'a str,
    pub cache_source: &'a str,
}

#[derive(Default)]
struct Inner {
    attempts: Vec<FallbackAttempt>,
    decision: Vec<RouteDecisionFactor>,
}

/// Request-scoped recorder of fallback attempts and dispatch-time routing factors.
#[derive(Clone, Default)]
pub struct FallbackAttemptRecorder(Arc<Mutex<Inner>>);

impl FallbackAttemptRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append an attempt; anything past `MAX_FALLBACK_ATTEMPTS` is dropped.
    pub fn record(&self, attempt: FallbackAttempt) {
        let mut inner = self.0.lock();
        if inner.attempts.len() >= MAX_FALLBACK_ATTEMPTS {
            return;
        }
        inner.attempts.push(attempt);
    }

    /// Copy of the recorded attempts; `None` when nothing was recorded.
    pub fn snapshot(&self) -> Option<Vec<FallbackAttempt>> {
        let inner = self.0.lock();
        (!inner.attempts.is_empty()).then(|| inner.attempts.clone())
    }

    pub fn record_decision_factor(&self, factor: RouteDecisionFactor) {
        self.0.lock().decision.push(factor);
    }

    pub fn route_decision_snapshot(&self) -> Vec<RouteDecisionFactor> {
        self.0.lock().decision.clone()
    }

    /// The request's recorded routing factors: dispatch-time decisions, then outcome factors
    /// built from the request's own recorded values.
    pub fn route_decision(
        &self,
        target: Option<&DecisionTarget<'_>>,
        status: &str,
        status_code: i64,
        latency_ms: i64,
    ) -> Vec<RouteDecisionFactor> {
        let mut factors = self.route_decision_snapshot();
        if let Some(target) = target {
            factors.push(provider_target_factor(target));
        }
        factors.push(outcome_factor(status, status_code));
        factors.push(latency_factor(latency_ms));
        if let Some(target) = target {
            factors.push(cache_factor(target.cache_source));
        }
        for (index, attempt) in self.snapshot().unwrap_or_default().iter().enumerate() {
            if attempt.status_code >= 400 || !attempt.error.is_empty() {
                factors.push(failover_factor(index, attempt));
            }
        }
        factors
    }
}

/// Bounds text stored in a request-detail row, cutting on a char boundary.
pub fn truncate_detail_text(text: &str, max: usize, suffix: &str) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{suffix}", &text[..end])
}

/// Record one attempt on `recorder` (a no-op without one). A zero status derives from the
/// error: its upstream status, else 500.
#[allow(clippy::too_many_arguments)]
pub fn record_attempt(
    recorder: Option<&FallbackAttemptRecorder>,
    conn_id: &str,
    account: &str,
    provider: &str,
    model: &str,
    status_code: i64,
    error: Option<&Error>,
    latency_ms: i64,
) {
    let Some(recorder) = recorder else { return };
    let mut status_code = status_code;
    if status_code == 0
        && let Some(error) = error
    {
        status_code = match error {
            Error::Upstream { status, .. } => i64::from(*status),
            _ => 500,
        };
    }
    let mut attempt = FallbackAttempt {
        connection_id: conn_id.into(),
        account: account.into(),
        provider: provider.into(),
        model: model.into(),
        status_code,
        error: String::new(),
        latency_ms,
    };
    if let Some(error) = error {
        let mut text = String::new();
        if let Error::Upstream { status, body } = error
            && !body.is_empty()
        {
            let parsed = crate::retry::extract_error_text(body.as_bytes());
            if !parsed.is_empty() {
                text = parsed;
            } else if !body.trim().is_empty() {
                text = format!("upstream returned {status}: {}", body.trim());
            }
        }
        if text.is_empty() {
            text = error.to_string();
        }
        attempt.error = truncate_detail_text(&text, MAX_PERSISTED_ERROR_LEN, "...[truncated]");
    }
    recorder.record(attempt);
}

/// The combo dispatch's routing decision: strategy and final candidate order, plus the smart
/// router's own factor and a client-steer factor when preferences were reapplied.
pub fn record_route_decision(
    recorder: Option<&FallbackAttemptRecorder>,
    combo_name: &str,
    strategy: &str,
    candidates: &[String],
    ordered: &[String],
    smart: Option<&SmartRouteState>,
    client_steer: bool,
) {
    let Some(recorder) = recorder else { return };
    let value = format!(
        "{combo_name} · strategy={strategy} · candidates={} · order={}",
        candidates.len(),
        ordered.join(",")
    );
    recorder.record_decision_factor(RouteDecisionFactor {
        name: "Combo routing".into(),
        value: truncate_detail_text(&value, 300, "…"),
        status: "positive".into(),
        weight: 0.25,
        contribution: 0.25,
    });
    if let Some(state) = smart {
        let mut value = format!("{} via {}", state.active_model, state.via);
        let mut contribution = 0.0;
        if state.confidence >= 0.0 {
            value.push_str(&format!(" (confidence {:.2})", state.confidence));
            contribution = state.confidence;
        }
        recorder.record_decision_factor(RouteDecisionFactor {
            name: "Smart router".into(),
            value,
            status: "positive".into(),
            weight: 0.25,
            contribution,
        });
    }
    if client_steer {
        recorder.record_decision_factor(RouteDecisionFactor {
            name: "Client steer".into(),
            value: "provider preferences reapplied over the strategy order".into(),
            status: "neutral".into(),
            weight: 0.1,
            contribution: 0.1,
        });
    }
}

/// Record a direct (non-combo) dispatch's target.
pub fn record_direct_route_decision(
    recorder: Option<&FallbackAttemptRecorder>,
    provider: &str,
    model: &str,
) {
    let Some(recorder) = recorder else { return };
    recorder.record_decision_factor(RouteDecisionFactor {
        name: "Direct routing".into(),
        value: format!("{provider}/{model}"),
        status: "neutral".into(),
        weight: 0.25,
        contribution: 0.15,
    });
}

fn provider_target_factor(target: &DecisionTarget<'_>) -> RouteDecisionFactor {
    let parts = [target.provider, target.model]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    let mut value = parts.join("/");
    let (status, contribution) = if !target.provider.is_empty() && !target.model.is_empty() {
        ("positive", 0.2)
    } else {
        ("warning", 0.08)
    };
    if value.is_empty() {
        value = "unknown".into();
    }
    RouteDecisionFactor {
        name: "Provider target".into(),
        value,
        status: status.into(),
        weight: 0.2,
        contribution,
    }
}

fn outcome_factor(status: &str, status_code: i64) -> RouteDecisionFactor {
    let mut factor = RouteDecisionFactor {
        name: "Request outcome".into(),
        value: status.into(),
        weight: 0.2,
        ..RouteDecisionFactor::default()
    };
    if status == "success" || (200..400).contains(&status_code) {
        factor.status = "positive".into();
        factor.contribution = 0.2;
    } else if status == "canceled" {
        factor.status = "neutral".into();
    } else {
        factor.status = "negative".into();
    }
    if status_code > 0 {
        factor.value = format!("{status} (HTTP {status_code})");
    }
    factor
}

fn latency_factor(latency_ms: i64) -> RouteDecisionFactor {
    let (status, contribution) = if latency_ms <= 5000 {
        ("positive", 0.1)
    } else if latency_ms <= 15_000 {
        ("warning", 0.05)
    } else {
        ("negative", 0.02)
    };
    RouteDecisionFactor {
        name: "Latency".into(),
        value: format!("{latency_ms}ms"),
        status: status.into(),
        weight: 0.1,
        contribution,
    }
}

fn cache_factor(cache_source: &str) -> RouteDecisionFactor {
    let source = if cache_source.is_empty() {
        "upstream"
    } else {
        cache_source
    };
    let (status, contribution) = if source == "semantic" {
        ("positive", 0.05)
    } else {
        ("neutral", 0.025)
    };
    RouteDecisionFactor {
        name: "Cache".into(),
        value: source.into(),
        status: status.into(),
        weight: 0.05,
        contribution,
    }
}

fn failover_factor(index: usize, attempt: &FallbackAttempt) -> RouteDecisionFactor {
    let mut value = format!(
        "attempt {}: {}/{}",
        index + 1,
        attempt.provider,
        attempt.model
    );
    if attempt.status_code > 0 {
        value.push_str(&format!(" → HTTP {}", attempt.status_code));
    }
    if !attempt.error.is_empty() {
        value.push_str(&format!(" — {}", attempt.error));
    }
    RouteDecisionFactor {
        name: "Failover".into(),
        value: truncate_detail_text(&value, 300, "…"),
        status: "warning".into(),
        weight: 0.1,
        contribution: 0.1,
    }
}

/// `NINEROUTER_ROUTE_HEADERS` reading: on unless set to "0" or "false" (case-insensitive).
pub fn route_headers_enabled(env_value: Option<&str>) -> bool {
    match env_value {
        None | Some("") => true,
        Some(value) => {
            let lower = value.to_lowercase();
            lower != "0" && lower != "false"
        }
    }
}

/// Whether replies carry route headers; the environment is read once.
pub fn route_headers() -> bool {
    static ENABLED: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        route_headers_enabled(std::env::var("NINEROUTER_ROUTE_HEADERS").ok().as_deref())
    });
    *ENABLED
}

/// Informational headers naming which provider, model, combo and attempt count served the request.
pub fn inject_route_headers(
    headers: &mut HeaderMap,
    enabled: bool,
    provider: &str,
    model: &str,
    combo: &str,
    attempts: usize,
) {
    if !enabled {
        return;
    }
    let mut set = |name: &'static str, value: &str| {
        if let Ok(value) = HeaderValue::from_str(value) {
            headers.insert(HeaderName::from_static(name), value);
        }
    };
    if !provider.is_empty() {
        set("x-9router-provider", provider);
    }
    if !model.is_empty() {
        set("x-9router-model", model);
    }
    if !combo.is_empty() {
        set("x-9router-combo", combo);
    }
    set("x-9router-attempts", &attempts.max(1).to_string());
}

/// Fallback attempts recorded so far plus one for the attempt about to be dispatched.
pub fn attempt_count(recorder: Option<&FallbackAttemptRecorder>) -> usize {
    recorder.map_or(1, |recorder| recorder.snapshot().map_or(0, |a| a.len()) + 1)
}
