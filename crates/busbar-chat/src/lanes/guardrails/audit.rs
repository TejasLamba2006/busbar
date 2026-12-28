//! Guardrail audit rows (Go `handlers/guardrail_audit.go` and `guardrailAudit` in chat).

use std::sync::Arc;
use std::time::Duration;

use busbar_policy::guardrails::{Audit, Decision, Direction, Severity};

use crate::ChatState;

fn direction_name(direction: Direction) -> &'static str {
    match direction {
        Direction::Inbound => "inbound",
        Direction::Outbound => "outbound",
    }
}

/// Every detector that contributed to the decision, once each, in the order they fired.
fn detectors_of(d: &Decision) -> String {
    let mut names: Vec<&str> = Vec::new();
    for finding in &d.findings {
        if !names.contains(&finding.detector.as_str()) {
            names.push(&finding.detector);
        }
    }
    if names.is_empty() {
        "unknown".into()
    } else {
        names.join(",")
    }
}

fn worst_severity(d: &Decision) -> &'static str {
    let worst = d
        .findings
        .iter()
        .map(|f| f.severity)
        .max_by_key(|s| match s {
            Severity::Low => 1,
            Severity::Medium => 2,
            Severity::High => 3,
        })
        .unwrap_or(Severity::Low);
    match worst {
        Severity::Low => "low",
        Severity::Medium => "medium",
        Severity::High => "high",
    }
}

/// The sink one request's taps report to. The row is written on the usage writer, off the
/// request path, and a failed write never turns a filter into a client error.
pub(super) fn sink(state: &ChatState, direction: Direction, request_id: &str) -> Audit {
    let writer = state.usage_writer.clone();
    let request_id: Arc<str> = request_id.into();
    Arc::new(move |d: &Decision, target| {
        let detector = detectors_of(d);
        let direction = direction_name(direction);
        busbar_resilience::observ::default_metrics().record_guardrail_decision(
            &detector,
            d.action.as_str(),
            direction,
            Duration::ZERO,
        );
        let row = busbar_db::repo::GuardrailLog {
            id: String::new(),
            tenant_id: "default".into(),
            request_id: request_id.to_string(),
            api_key_id: target.api_key_id.clone(),
            provider: target.provider.clone(),
            model: target.model.clone(),
            chain_id: String::new(),
            detector,
            direction: direction.into(),
            action: d.action.as_str().into(),
            severity: worst_severity(d).into(),
            reason: d.reason.clone(),
            findings: serde_json::to_string(&d.findings).unwrap_or_else(|_| "[]".into()),
            created_at: String::new(),
        };
        writer.defer(move |repo| {
            if let Err(error) = repo.insert_guardrail_log(&row) {
                tracing::warn!(%error, "guardrail audit write failed");
            }
        });
    })
}
