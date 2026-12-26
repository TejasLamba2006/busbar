//! Port of `internal/proxy/antigravity429_guard.go`. Cloud Code answers some requests with a bare
//! 429 RESOURCE_EXHAUSTED that follows the request content, not the account's quota. Without a
//! bound, the in-lane re-send, the combo rotation and the client's own retry multiply that single
//! refusal into dozens of upstream calls, which is what gets an account flagged. Two guards:
//! a per-request budget of upstream 429s, and a short-lived memory of request bodies that spent
//! it, so an identical re-send is answered locally until the block expires.

use std::{
    collections::HashMap,
    sync::LazyLock,
    time::{Duration, Instant},
};

use http::HeaderMap;
use parking_lot::Mutex;
use serde_json::{json, value::RawValue};
use sha2::{Digest, Sha256};

const ATTEMPTS_DEFAULT: usize = 2;
const ATTEMPTS_MAX: usize = 12;
const BLOCK_BASE: Duration = Duration::from_secs(2 * 60);
const BLOCK_MAX: Duration = Duration::from_secs(30 * 60);
const STRIKE_WINDOW: Duration = Duration::from_secs(60 * 60);
pub(crate) const MAX_ENTRIES: usize = 500;
pub(crate) const REPLAY_MARKER: &str = "9router is not resending it to Antigravity";

/// Upstream 429s one client request may spend on the Antigravity lane.
pub(crate) struct Budget {
    max: usize,
    count: usize,
}

impl Budget {
    pub(crate) fn new(max: usize) -> Self {
        Self { max, count: 0 }
    }

    /// Records one upstream 429 and reports whether another re-send is still inside the budget.
    pub(crate) fn spend(&mut self) -> bool {
        self.count += 1;
        self.count < self.max
    }
}

/// `ANTIGRAVITY_MAX_429_ATTEMPTS`: 1..=12, default 2.
pub(crate) fn attempt_budget() -> usize {
    parse_attempt_budget(&std::env::var("ANTIGRAVITY_MAX_429_ATTEMPTS").unwrap_or_default())
}

pub(crate) fn parse_attempt_budget(raw: &str) -> usize {
    raw.trim()
        .parse::<i64>()
        .ok()
        .filter(|raw| *raw >= 1)
        .map_or(ATTEMPTS_DEFAULT, |raw| (raw as usize).min(ATTEMPTS_MAX))
}

struct Entry {
    blocked_until: Instant,
    strikes: u32,
    seq: u64,
}

#[derive(Default)]
struct Guard {
    refusals: HashMap<String, Entry>,
    seq: u64,
}

static GUARD: LazyLock<Mutex<Guard>> = LazyLock::new(Mutex::default);

/// Active-block snapshot an identical re-send is answered with.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Refusal {
    pub(crate) remaining_ms: i64,
    pub(crate) strikes: u32,
}

/// Stable key for "the same request to the same account": connection + model + request content.
/// Per-call ids (requestId, sessionId, project) are left out so a client retry maps to the same
/// key. An unparseable envelope yields `None`.
pub(crate) fn fingerprint(account_id: &str, envelope: &[u8]) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Request<'a> {
        #[serde(borrow, rename = "systemInstruction")]
        system_instruction: Option<&'a RawValue>,
        #[serde(borrow)]
        contents: Option<&'a RawValue>,
        #[serde(borrow)]
        tools: Option<&'a RawValue>,
        #[serde(borrow, rename = "toolConfig")]
        tool_config: Option<&'a RawValue>,
        #[serde(borrow, rename = "generationConfig")]
        generation_config: Option<&'a RawValue>,
    }
    #[derive(serde::Deserialize)]
    struct Outer<'a> {
        #[serde(default)]
        model: String,
        #[serde(borrow)]
        request: Option<Request<'a>>,
    }
    let outer: Outer = serde_json::from_slice(envelope).ok()?;
    let request = outer.request;
    let part = |value: Option<&RawValue>| value.map_or("null", RawValue::get).to_owned();
    let material = [
        serde_json::to_string(account_id).ok()?,
        serde_json::to_string(&outer.model).ok()?,
        part(
            request
                .as_ref()
                .and_then(|request| request.system_instruction),
        ),
        part(request.as_ref().and_then(|request| request.contents)),
        part(request.as_ref().and_then(|request| request.tools)),
        part(request.as_ref().and_then(|request| request.tool_config)),
        part(
            request
                .as_ref()
                .and_then(|request| request.generation_config),
        ),
    ];
    Some(hex::encode(Sha256::digest(
        format!("[{}]", material.join(",")).as_bytes(),
    )))
}

/// Records that `key` spent its 429 budget. `hint_ms` is the delay Google stated (Retry-After);
/// it replaces the escalating default, capped at 30 minutes.
pub(crate) fn remember_refusal(key: &str, hint_ms: i64) {
    if key.is_empty() {
        return;
    }
    let now = Instant::now();
    let mut guard = GUARD.lock();
    let strikes = guard
        .refusals
        .get(key)
        .filter(|previous| previous.blocked_until + STRIKE_WINDOW >= now)
        .map_or(1, |previous| previous.strikes + 1);
    let mut block = if hint_ms > 0 {
        Duration::from_millis(hint_ms as u64)
    } else {
        let mut block = BLOCK_BASE;
        for _ in 1..strikes {
            if block >= BLOCK_MAX {
                break;
            }
            block *= 2;
        }
        block
    };
    block = block.min(BLOCK_MAX);
    guard.seq += 1;
    let seq = guard.seq;
    guard.refusals.insert(
        key.to_owned(),
        Entry {
            blocked_until: now + block,
            strikes,
            seq,
        },
    );
    guard
        .refusals
        .retain(|_, entry| entry.blocked_until + STRIKE_WINDOW >= now);
    while guard.refusals.len() > MAX_ENTRIES {
        let Some(oldest) = guard
            .refusals
            .iter()
            .min_by_key(|(_, entry)| entry.seq)
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        guard.refusals.remove(&oldest);
    }
}

/// The active block for `key`, or `None` when the request may go upstream.
pub(crate) fn active_refusal(key: &str) -> Option<Refusal> {
    if key.is_empty() {
        return None;
    }
    let now = Instant::now();
    let guard = GUARD.lock();
    let entry = guard
        .refusals
        .get(key)
        .filter(|entry| entry.blocked_until > now)?;
    Some(Refusal {
        remaining_ms: (entry.blocked_until - now).as_millis() as i64,
        strikes: entry.strikes,
    })
}

/// The local 429 for a blocked re-send, in the Google error shape the pipeline already parses.
pub(crate) fn replay_body(refusal: Refusal) -> Vec<u8> {
    let seconds = ((refusal.remaining_ms + 999) / 1000).max(1);
    let message = format!(
        "Antigravity refused this exact request with 429 RESOURCE_EXHAUSTED and {REPLAY_MARKER} for another {seconds}s (repeat {}), \
         to avoid hammering the upstream. If the account still has quota, the upstream is refusing the request \
         content itself (for example a third-party agent identity in the system prompt); change the request \
         or use another provider.",
        refusal.strikes
    );
    json!({"error": {"code": 429, "message": message, "status": "RESOURCE_EXHAUSTED"}})
        .to_string()
        .into_bytes()
}

/// `Retry-After` in its seconds form; an HTTP date or prose is no hint.
pub(crate) fn retry_after_hint_ms(headers: &HeaderMap) -> i64 {
    headers
        .get(http::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .filter(|seconds| *seconds > 0)
        .map_or(0, |seconds| seconds.saturating_mul(1000))
}

/// An identical re-send of a request the upstream already refused: the local refusal body.
pub(crate) fn refusal_replay(connection_id: &str, send_body: &[u8]) -> Option<Vec<u8>> {
    let refusal = active_refusal(&fingerprint(connection_id, send_body)?)?;
    tracing::warn!(
        strikes = refusal.strikes,
        remaining_ms = refusal.remaining_ms,
        "antigravity refused this exact request again; answering locally instead of re-sending it upstream"
    );
    Some(replay_body(refusal))
}

pub(crate) fn remember_bare_refusal(connection_id: &str, send_body: &[u8], headers: &HeaderMap) {
    if let Some(key) = fingerprint(connection_id, send_body) {
        remember_refusal(&key, retry_after_hint_ms(headers));
    }
}

/// A 429 body that is RESOURCE_EXHAUSTED with no explicit quota marker: the backend flagged the
/// request content itself.
pub(crate) fn is_bare_resource_exhausted(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body);
    text.contains("RESOURCE_EXHAUSTED")
        && ![
            "QUOTA_EXHAUSTED",
            "RATE_LIMIT_EXCEEDED",
            "Individual quota reached",
        ]
        .iter()
        .any(|marker| text.contains(marker))
}

#[cfg(test)]
pub(crate) fn reset() {
    *GUARD.lock() = Guard::default();
}

#[cfg(test)]
pub(crate) fn size() -> usize {
    GUARD.lock().refusals.len()
}
