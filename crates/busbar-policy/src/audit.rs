use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub mod chain;
pub mod otlp;
pub mod recorder;
pub mod retention;

pub use chain::{Break, ChainReader, VerifyReport, derive_key, detail_text, entry_hash, verify};
pub use otlp::{
    EVENT_NAME_PREFIX, ExporterStats, OtlpConfig, OtlpExporter, SCOPE_NAME, resolve_otlp_config,
};
pub use recorder::{Config, EntryStore, Exporter, Recorder, RecorderStats, new_instance_id};
pub use retention::{RetentionStore, Sweeper};

pub const OUTCOME_SUCCESS: &str = "success";
pub const OUTCOME_FAILURE: &str = "failure";
pub const OUTCOME_DENIED: &str = "denied";
pub const ACTOR_DASHBOARD: &str = "dashboard";
pub const ACTOR_API_KEY: &str = "api_key";
pub const ACTOR_SYSTEM: &str = "system";
pub const SEVERITY_INFO: &str = "INFO";
pub const SEVERITY_WARN: &str = "WARN";
pub const SEVERITY_ERROR: &str = "ERROR";

/// Audited action with request and trace context.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub action: String,
    #[serde(default)]
    pub actor: String,
    #[serde(default)]
    pub actor_type: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub resource_type: String,
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub client_ip: String,
    #[serde(default)]
    pub user_agent: String,
    #[serde(default)]
    pub http_method: String,
    #[serde(default)]
    pub http_route: String,
    #[serde(default)]
    pub status_code: u16,
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub trace_id: String,
    #[serde(default)]
    pub span_id: String,
    #[serde(default)]
    pub detail: serde_json::Value,
}

/// Stored audit row shape, excluding hash-chain writer state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    #[serde(flatten)]
    pub event: Event,
    pub id: String,
    pub tenant_id: String,
    pub severity: String,
    pub created_at: String,
    pub chain_id: String,
    pub chain_seq: i64,
    pub prev_hash: String,
    pub hash: String,
}

/// Convert HTTP status to upstream outcome labels.
pub fn outcome_for_status(status: u16) -> &'static str {
    match status {
        401 | 403 | 429 => OUTCOME_DENIED,
        400..=u16::MAX | 0 => OUTCOME_FAILURE,
        _ => OUTCOME_SUCCESS,
    }
}
/// One thing to record. The recorder stamps the id, time and hash chain.
#[derive(Debug, Clone, Default)]
pub struct NewEvent {
    pub time: Option<DateTime<Utc>>,
    pub tenant_id: String,
    pub action: String,
    pub outcome: String,
    pub severity: String,
    pub actor_type: String,
    pub actor_id: String,
    pub client_ip: String,
    pub user_agent: String,
    pub method: String,
    pub route: String,
    pub status_code: u16,
    pub resource_type: String,
    pub resource_id: String,
    pub request_id: String,
    pub trace_id: String,
    pub span_id: String,
    /// Non-sensitive extra attributes, never secrets.
    pub details: BTreeMap<String, String>,
}

/// New audit row id: `au_` + 32 hex of 16 random bytes.
pub fn new_entry_id() -> String {
    format!("au_{}", hex::encode(rand::random::<[u8; 16]>()))
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_owned();
    }
    let mut end = n;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

/// Build a stored row (without chain fields) from an event. `tenant_id` is the
/// default used when the event names none.
pub fn to_entry(ev: NewEvent, tenant_id: &str) -> Entry {
    let now = ev.time.unwrap_or_else(Utc::now);
    let outcome = if ev.outcome.is_empty() {
        OUTCOME_SUCCESS.to_owned()
    } else {
        ev.outcome
    };
    let severity = if ev.severity.is_empty() {
        severity_for(&outcome).to_owned()
    } else {
        ev.severity
    };
    let detail = serde_json::Value::Object(
        ev.details
            .into_iter()
            .map(|(k, v)| (k, serde_json::Value::String(v)))
            .collect(),
    );
    Entry {
        id: new_entry_id(),
        tenant_id: if ev.tenant_id.is_empty() {
            tenant_id.to_owned()
        } else {
            ev.tenant_id
        },
        event: Event {
            action: ev.action,
            actor: ev.actor_id,
            actor_type: ev.actor_type,
            target: ev.resource_id,
            resource_type: ev.resource_type,
            outcome,
            client_ip: ev.client_ip,
            user_agent: truncate(&ev.user_agent, 512),
            http_method: ev.method,
            http_route: ev.route,
            status_code: ev.status_code,
            request_id: ev.request_id,
            trace_id: ev.trace_id,
            span_id: ev.span_id,
            detail,
        },
        severity,
        // Microsecond precision: the chain hash covers `UnixMicro`.
        created_at: now.to_rfc3339_opts(SecondsFormat::Micros, true),
        ..Entry::default()
    }
}

/// Outcome severity as OpenTelemetry names.
pub fn severity_for(outcome: &str) -> &'static str {
    if outcome == OUTCOME_FAILURE || outcome == OUTCOME_DENIED {
        SEVERITY_WARN
    } else {
        SEVERITY_INFO
    }
}

/// Map an HTTP method and route pattern to action and resource type.
pub fn action_for_route(method: &str, pattern: &str) -> (String, String) {
    let segments: Vec<_> = pattern
        .trim_start_matches("/api")
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty() && *s != "*")
        .filter(|s| !s.starts_with('{'))
        .collect();
    let method = method.to_ascii_uppercase();
    if segments.is_empty() {
        return (method.to_lowercase(), String::new());
    }
    let resource = segments[0];
    let verb = match method.as_str() {
        "POST" => "create",
        "PUT" | "PATCH" => "update",
        "DELETE" => "delete",
        "GET" | "HEAD" => "read",
        _ => "request",
    };
    let action = if segments.len() == 1 {
        format!("{resource}.{verb}")
    } else if method == "POST" {
        segments.join(".")
    } else if ["PUT", "PATCH", "DELETE", "GET", "HEAD"].contains(&method.as_str()) {
        format!("{}.{}", segments.join("."), verb)
    } else {
        format!("{}.{}", segments.join("."), method.to_lowercase())
    };
    (action, resource.to_owned())
}

/// Parse W3C traceparent and return valid nonzero trace and span IDs.
pub fn parse_traceparent(value: &str) -> (String, String) {
    let parts: Vec<_> = value.split('-').collect();
    if parts.len() < 4
        || parts[0].len() != 2
        || parts[0].eq_ignore_ascii_case("ff")
        || !valid_hex(parts[0])
        || parts[1].len() != 32
        || parts[2].len() != 16
        || parts[3].len() != 2
        || !valid_hex(parts[3])
        || !valid_hex(parts[1])
        || !valid_hex(parts[2])
        || parts[1].bytes().all(|b| b == b'0')
        || parts[2].bytes().all(|b| b == b'0')
    {
        return (String::new(), String::new());
    }
    (parts[1].to_ascii_lowercase(), parts[2].to_ascii_lowercase())
}
fn valid_hex(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    // go: internal/audit/audit_test.go::TestActionForRoute
    #[test]
    fn action_for_route_go_cases() {
        for (method, pattern, action, resource) in [
            ("POST", "/api/keys", "keys.create", "keys"),
            ("PUT", "/api/keys/{id}", "keys.update", "keys"),
            ("PATCH", "/api/keys/{id}", "keys.update", "keys"),
            ("DELETE", "/api/keys/{id}", "keys.delete", "keys"),
            (
                "POST",
                "/api/settings/endpoint",
                "settings.endpoint",
                "settings",
            ),
            (
                "GET",
                "/api/settings/backup",
                "settings.backup.read",
                "settings",
            ),
            (
                "POST",
                "/api/proxy-pools/{id}/test",
                "proxy-pools.test",
                "proxy-pools",
            ),
        ] {
            assert_eq!(
                action_for_route(method, pattern),
                (action.into(), resource.into())
            );
        }
    }

    // go: internal/audit/audit_test.go::TestParseTraceparent
    #[test]
    fn parse_traceparent_go_cases() {
        let trace = "0af7651916cd43dd8448eb211c80319c";
        let span = "b7ad6b7169203331";
        assert_eq!(
            parse_traceparent(&format!("00-{trace}-{span}-01")),
            (trace.into(), span.into())
        );
        for invalid in [
            format!("00-{}-{span}-01", "0".repeat(32)),
            "garbage".into(),
            "".into(),
        ] {
            assert_eq!(parse_traceparent(&invalid), (String::new(), String::new()));
        }
    }

    // go: internal/audit/audit_test.go::TestOutcomeForStatus
    #[test]
    fn outcome_for_status_go_cases() {
        for (status, expected) in [
            (200, OUTCOME_SUCCESS),
            (201, OUTCOME_SUCCESS),
            (204, OUTCOME_SUCCESS),
            (400, OUTCOME_FAILURE),
            (401, OUTCOME_DENIED),
            (403, OUTCOME_DENIED),
            (429, OUTCOME_DENIED),
            (500, OUTCOME_FAILURE),
            (0, OUTCOME_FAILURE),
        ] {
            assert_eq!(outcome_for_status(status), expected);
        }
    }

    // go: internal/audit/audit_test.go::TestSeverityFor
    #[test]
    fn severity_for_go_cases() {
        assert_eq!(severity_for(OUTCOME_SUCCESS), SEVERITY_INFO);
        assert_eq!(severity_for(OUTCOME_FAILURE), SEVERITY_WARN);
    }

    #[test]
    fn traces_and_routes() {
        assert_eq!(
            parse_traceparent("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01").0,
            "4bf92f3577b34da6a3ce929d0e0e4736"
        );
        assert_eq!(
            action_for_route("GET", "/api/settings/backup"),
            ("settings.backup.read".into(), "settings".into())
        );
        assert_eq!(outcome_for_status(403), OUTCOME_DENIED);
    }
}
