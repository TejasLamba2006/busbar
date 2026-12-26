//! Request-side taps as pure functions over the buffered body: the HTTP layer
//! reads the body, calls these, and forwards the result or the rejection.

use super::masking::{Masker, RestoreWriter, mask_json};
use super::resolver::{PolicyStore, ResolveMemo, resolve_for_request};
use super::types::{Action, Audit, MaskAllow, Switch, Target, switch_enabled};
use serde_json::Value;

/// Caps how much of a request body is scanned. A larger body is forwarded
/// unscanned rather than buffered without bound, so a hostile client cannot make
/// the gateway hold an arbitrarily large body on the guardrails path, and a
/// request that is not inspected is still delivered intact.
pub const MAX_SCAN_BODY: usize = 8 << 20;

/// Message of the 400 a blocked request is answered with.
pub const INBOUND_BLOCKED_MESSAGE: &str = "Request blocked by a configured guardrail policy.";

/// Body of the 503 sent when masking was asked for but cannot run.
pub const MASKING_UNAVAILABLE_BODY: &str = r#"{"error":{"message":"masking is enabled but unavailable","type":"masking_unavailable","code":503}}"#;

/// What the inbound tap decided for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inbound {
    /// Hand the handler `body` (rewritten when a mask action fired). `mask_allow`
    /// is the restore set the response tap must honour.
    Forward {
        body: Vec<u8>,
        mask_allow: Option<MaskAllow>,
    },
    /// Answer with this status and message; the handler never runs.
    Reject { status: u16, message: String },
}

impl Inbound {
    fn pass(body: &[u8]) -> Self {
        Self::Forward {
            body: body.to_vec(),
            mask_allow: None,
        }
    }
}

/// Scan the request body for policy violations before the handler sees it.
///
/// A no-op unless a policy resolves to an enabled engine for this key, so an
/// install that never configured guardrails pays one policy lookup and nothing
/// else. When it does act it either rejects the request or hands over a
/// rewritten body.
pub fn inbound(
    store: Option<&dyn PolicyStore>,
    audit: Option<&Audit>,
    sw: Option<&Switch>,
    memo: Option<&ResolveMemo>,
    target: &Target,
    body: &[u8],
) -> Inbound {
    if !switch_enabled(sw) {
        return Inbound::pass(body);
    }
    let Ok(Some(engine)) = resolve_for_request(memo, store, target) else {
        return Inbound::pass(body);
    };
    if !engine.enabled() || body.is_empty() || body.len() > MAX_SCAN_BODY {
        return Inbound::pass(body);
    }
    // Non-object bodies (a proxy relay, a raw upload, an array) have no text
    // structure to walk; the handler owns them.
    let Ok(mut payload @ Value::Object(_)) = serde_json::from_slice::<Value>(body) else {
        return Inbound::pass(body);
    };
    let decision = engine.scan_json(&mut payload);
    if decision.action == Action::Allow {
        return Inbound::pass(body);
    }
    if let Some(a) = audit {
        a(&decision, target);
    }
    if decision.blocked() {
        return Inbound::Reject {
            status: 400,
            message: INBOUND_BLOCKED_MESSAGE.to_owned(),
        };
    }
    // The masked originals travel with the request: the response tap restores
    // exactly these values when the provider echoes one back, instead of masking
    // the agent's own input a second time.
    let mask_allow =
        (!decision.masked.is_empty()).then(|| decision.masked.iter().cloned().collect());
    // A log_only or warn policy fires without changing a value; re-encoding an
    // unchanged payload would hand the provider a body that differs from the
    // client's byte for byte.
    if !decision.was_mutated() {
        return Inbound::Forward {
            body: body.to_vec(),
            mask_allow,
        };
    }
    match serde_json::to_vec(&payload) {
        Ok(rewritten) => Inbound::Forward {
            body: rewritten,
            mask_allow,
        },
        // An unencodable rewrite cannot happen for a payload that decoded cleanly.
        Err(_) => Inbound::Forward {
            body: body.to_vec(),
            mask_allow,
        },
    }
}

/// What the masking tap decided for one request.
#[derive(Debug)]
pub enum Masking {
    /// Masking is switched off: relay request and response untouched.
    Off,
    /// Masking is on and cannot run: answer 503 with [`MASKING_UNAVAILABLE_BODY`];
    /// the request is held back, never sent as written.
    Unavailable,
    /// Send `body` upstream and pass the response through `restore`.
    Masked {
        body: Vec<u8>,
        restore: Box<RestoreWriter>,
    },
}

/// Mask outbound request bodies so a request leaves the machine masked and its
/// reply comes back with the values restored.
pub fn masking(
    store: Option<&dyn PolicyStore>,
    sw: Option<&Switch>,
    memo: Option<&ResolveMemo>,
    target: &Target,
    body: &[u8],
) -> Masking {
    if !switch_enabled(sw) {
        return Masking::Off;
    }
    let Ok(Some(engine)) = resolve_for_request(memo, store, target) else {
        return Masking::Unavailable;
    };
    if !engine.enabled() {
        return Masking::Unavailable;
    }
    let mut masker = Masker::new(engine);
    let mut out = body.to_vec();
    // Over the cap the body is forwarded rather than truncated: truncated would
    // be a corrupt request claiming to have been inspected.
    let trimmed = body.trim_ascii();
    if !body.is_empty()
        && body.len() <= MAX_SCAN_BODY
        && matches!(trimmed.first(), Some(b'{' | b'['))
        && let Ok(payload) = serde_json::from_slice::<Value>(body)
    {
        match mask_json(payload, Some(&mut masker)) {
            Ok(masked) => {
                if let Ok(rendered) = serde_json::to_vec(&masked) {
                    out = rendered;
                }
            }
            Err(_) => return Masking::Unavailable,
        }
    }
    Masking::Masked {
        body: out,
        restore: Box::new(RestoreWriter::new(masker)),
    }
}

/// The human-visible text of a decoded chat message, so the outbound tap can scan
/// the same shape the inbound tap rewrites.
pub fn extract_content(m: &serde_json::Map<String, Value>) -> String {
    let mut out = String::new();
    match m.get("content") {
        Some(Value::String(s)) => out.push_str(s),
        Some(Value::Array(parts)) => {
            for part in parts {
                if let Some(t) = part.get("text").and_then(Value::as_str) {
                    out.push_str(t);
                    out.push('\n');
                }
            }
        }
        _ => {}
    }
    out
}
