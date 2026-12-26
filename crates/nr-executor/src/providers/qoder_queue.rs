//! Qoder model-queue handling (Go `qoder_queue.go`). A model out of capacity answers the
//! inference request with a `{statusCodeValue, body}` envelope whose body carries a nested,
//! often double-encoded queue object; that is a transient capacity signal, not a quota block.

use std::{
    collections::{HashSet, VecDeque},
    time::Duration,
};

use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};

pub(crate) const QUEUE_CODE: &str = "10605";
pub(crate) const MODEL_QUEUE_MAX_WAIT_ENV: &str = "QODER_MODEL_QUEUE_MAX_WAIT_MS";
/// The queue clears in ~30s windows, so 10 minutes covers several and still returns a retryable
/// error instead of hanging.
pub(crate) const MAX_WAIT_DEFAULT_MS: u64 = 600_000;
pub(crate) const RETRY_DEFAULT_MS: u64 = 30_000;
/// Qoder answers `retryAfterSeconds:2` while still refusing; replaying that fast worsens the
/// throttle, so the floor is a full retry interval.
pub(crate) const RETRY_MIN_MS: u64 = 15_000;
pub(crate) const RETRY_MAX_MS: u64 = 60_000;
/// The status endpoint can say `isQueued:false` while inference is still refused.
pub(crate) const STATUS_HINT_FLOOR_MS: u64 = 30_000;
/// Time kept back from a caller's deadline so the request after a queue window can still answer.
pub(crate) const ATTEMPT_RESERVE: Duration = Duration::from_secs(2);

/// Go `QoderDeriveMachineID`: a stable machine id from the user id, so a connection without a
/// stored machine id keeps its queue position.
pub(crate) fn derive_machine_id(seed: &str) -> String {
    if seed.is_empty() {
        return uuid::Uuid::new_v4().to_string();
    }
    let digest = Sha256::digest([b"qoder-machine\0".as_slice(), seed.as_bytes()].concat());
    let raw = hex::encode(digest);
    format!(
        "{}-{}-5{}-a{}-{}",
        &raw[0..8],
        &raw[8..12],
        &raw[13..16],
        &raw[17..20],
        &raw[20..32]
    )
}

/// Go `qoderQueueInfo`: a normalized descriptor parsed out of an inference refusal.
#[derive(Clone, Debug, Default)]
pub(crate) struct QueueInfo {
    pub code: String,
    pub sub_code: String,
    pub is_queued: Option<bool>,
    pub model_key: String,
    pub queue_type: String,
    pub queue_count: Option<f64>,
    pub service_available: Option<bool>,
    pub retry_after_sec: Option<f64>,
    pub wait_time: Option<f64>,
}

const NESTED_KEYS: [&str; 7] = [
    "error", "data", "body", "message", "cause", "result", "payload",
];

fn try_parse(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if !trimmed.starts_with(['{', '[']) {
        return None;
    }
    serde_json::from_str(trimmed).ok()
}

/// Go `qoderWalkObjects`: nested objects and JSON-encoded string fields breadth-first. The cap
/// only bounds the work a pathological payload could force.
fn walk_objects(root: &Value) -> Vec<Map<String, Value>> {
    const MAX_OBJECTS: usize = 512;
    let mut out = Vec::new();
    let mut seen_strings = HashSet::new();
    let mut queue = VecDeque::from([root.clone()]);
    while let Some(node) = queue.pop_front() {
        if out.len() >= MAX_OBJECTS {
            break;
        }
        match node {
            Value::Object(object) => {
                for key in NESTED_KEYS {
                    let Some(value) = object.get(key) else {
                        continue;
                    };
                    match value {
                        Value::Object(_) | Value::Array(_) => queue.push_back(value.clone()),
                        Value::String(text) if seen_strings.insert(text.clone()) => {
                            if let Some(parsed) = try_parse(text)
                                && matches!(parsed, Value::Object(_) | Value::Array(_))
                            {
                                queue.push_back(parsed);
                            }
                        }
                        _ => {}
                    }
                }
                out.push(object);
            }
            Value::Array(items) => {
                for item in items {
                    if matches!(item, Value::Object(_) | Value::Array(_)) {
                        queue.push_back(item);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

pub(crate) fn info_string(object: &Map<String, Value>, key: &str, current: String) -> String {
    if !current.is_empty() {
        return current;
    }
    match object.get(key).and_then(Value::as_str).map(str::trim) {
        Some(text) if !text.is_empty() => text.to_owned(),
        _ => current,
    }
}

pub(crate) fn info_bool(
    object: &Map<String, Value>,
    key: &str,
    current: Option<bool>,
) -> Option<bool> {
    if current.is_some() {
        return current;
    }
    match object.get(key) {
        Some(Value::Bool(value)) => Some(*value),
        Some(Value::String(text)) if text == "true" => Some(true),
        Some(Value::String(text)) if text == "false" => Some(false),
        _ => current,
    }
}

fn number_shaped(text: &str) -> bool {
    let body = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = match body.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (body, None),
    };
    !whole.is_empty()
        && whole.bytes().all(|byte| byte.is_ascii_digit())
        && fraction
            .is_none_or(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

pub(crate) fn info_number(
    object: &Map<String, Value>,
    key: &str,
    current: Option<f64>,
) -> Option<f64> {
    if current.is_some() {
        return current;
    }
    match object.get(key) {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) if number_shaped(text.trim()) => text.trim().parse().ok(),
        _ => current,
    }
}

/// Go `ParseQoderQueueInfo` over an already-decoded payload. `None` unless the payload carries a
/// queue signal; a plain `code: "10605"` counts because the code alone is what the executor keys off.
pub(crate) fn parse_queue_info(root: &Value) -> Option<QueueInfo> {
    let mut info = QueueInfo::default();
    for object in walk_objects(root) {
        info.code = info_string(&object, "code", info.code);
        info.sub_code = info_string(&object, "subCode", info.sub_code);
        info.is_queued = info_bool(&object, "isQueued", info.is_queued);
        info.model_key = info_string(&object, "modelKey", info.model_key);
        info.queue_type = info_string(&object, "queueType", info.queue_type);
        info.queue_count = info_number(&object, "queueCount", info.queue_count);
        info.service_available = info_bool(&object, "serviceAvailable", info.service_available);
        info.retry_after_sec = info_number(&object, "retryAfterSeconds", info.retry_after_sec);
        info.wait_time = info_number(&object, "waitTime", info.wait_time);
    }
    let queued = info.is_queued == Some(true)
        || info.service_available == Some(false)
        || info.sub_code == "RESOURCE_LIMIT"
        || info.code == QUEUE_CODE;
    queued.then_some(info)
}

/// Go `ParseQoderQueueInfo` over raw text.
pub(crate) fn parse_queue_info_str(input: &str) -> Option<QueueInfo> {
    parse_queue_info(&try_parse(input)?)
}

/// Go `computeQoderQueueDelayMs`: the inference refusal's own hint is honoured; a status-derived
/// delay never drops below [`STATUS_HINT_FLOOR_MS`]. Both clamp into the retry bounds.
pub(crate) fn compute_queue_delay_ms(info: &QueueInfo, from_status: bool) -> u64 {
    let hint = info.retry_after_sec.or(info.wait_time);
    let mut millis = hint.map_or(RETRY_DEFAULT_MS as f64, |seconds| seconds * 1000.0);
    if from_status {
        millis = millis.max(STATUS_HINT_FLOOR_MS as f64);
    }
    millis.clamp(RETRY_MIN_MS as f64, RETRY_MAX_MS as f64) as u64
}

#[cfg(test)]
thread_local! {
    /// Stand-in for `t.Setenv(QoderModelQueueMaxWaitEnv, ...)`: process env is shared across
    /// parallel tests, a current-thread test runtime keeps this on the test's own thread.
    pub(crate) static MAX_WAIT_OVERRIDE: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Go `qoderQueueMaxWaitMs`.
pub(crate) fn queue_max_wait_ms() -> u64 {
    #[cfg(test)]
    if let Some(millis) = MAX_WAIT_OVERRIDE.with(std::cell::Cell::get) {
        return millis;
    }
    std::env::var(MODEL_QUEUE_MAX_WAIT_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|millis| *millis > 0)
        .unwrap_or(MAX_WAIT_DEFAULT_MS)
}

/// Go `qoderQueueFitsBudget`: whether one more queue window leaves room to act on the result,
/// inside both the executor's budget and the caller's deadline.
pub(crate) fn queue_fits_budget(
    deadline: Option<tokio::time::Instant>,
    delay_ms: u64,
    waited: Duration,
    max_wait_ms: u64,
) -> bool {
    let delay = Duration::from_millis(delay_ms);
    if waited + delay + ATTEMPT_RESERVE > Duration::from_millis(max_wait_ms) {
        return false;
    }
    deadline.is_none_or(|deadline| tokio::time::Instant::now() + delay + ATTEMPT_RESERVE < deadline)
}

/// Go `qoderQueueStatusURL`: all three parameters are required, omitting one answers HTTP 400.
pub(crate) fn queue_status_url(
    base_url: &str,
    request_set_id: &str,
    model_key: &str,
    queue_type: &str,
) -> String {
    let mut params = url::form_urlencoded::Serializer::new(String::new());
    for (name, value) in [
        ("modelKey", model_key),
        ("queueType", queue_type),
        ("requestSetId", request_set_id),
    ] {
        if !value.is_empty() {
            params.append_pair(name, value);
        }
    }
    format!(
        "{}/algo/api/v2/service/ask/queue/status?{}",
        base_url.trim_end_matches('/'),
        params.finish()
    )
}

/// Go `qoderQueueStatus`: a parsed queue-status response.
#[derive(Clone, Debug, Default)]
pub(crate) struct QueueStatus {
    pub is_queued: Option<bool>,
    pub service_available: Option<bool>,
    pub model_key: String,
    pub queue_type: String,
    pub queue_count: Option<f64>,
    pub retry_after_sec: Option<f64>,
    pub wait_time: Option<f64>,
}

/// Go `parseQoderQueueStatus`: `None` when the body is not the expected shape, which the caller
/// reads as "status endpoint unusable".
pub(crate) fn parse_queue_status(input: &str) -> Option<QueueStatus> {
    let Value::Object(object) = try_parse(input)? else {
        return None;
    };
    let is_queued = info_bool(&object, "isQueued", None)?;
    Some(QueueStatus {
        is_queued: Some(is_queued),
        service_available: info_bool(&object, "serviceAvailable", None),
        model_key: info_string(&object, "modelKey", String::new()),
        queue_type: info_string(&object, "queueType", String::new()),
        queue_count: info_number(&object, "queueCount", None),
        retry_after_sec: info_number(&object, "retryAfterSeconds", None),
        wait_time: info_number(&object, "waitTime", None),
    })
}

/// Go `qoderQueueReady`: `isQueued:false` with `serviceAvailable:false` is not ready, Qoder
/// would just re-queue the request.
pub(crate) fn queue_ready(status: Option<&QueueStatus>) -> bool {
    let Some(status) = status else { return false };
    status.is_queued == Some(false) && status.service_available != Some(false)
}

fn says(fields: [(&str, String); 8]) -> String {
    let parts = fields
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(name, value)| format!("{name} {value}"))
        .collect::<Vec<_>>();
    if parts.is_empty() {
        "nothing of the queue".to_owned()
    } else {
        parts.join(", ")
    }
}

fn flag(value: Option<bool>) -> String {
    value.map(|flag| flag.to_string()).unwrap_or_default()
}

fn number(value: Option<f64>) -> String {
    value.map(|number| number.to_string()).unwrap_or_default()
}

/// Go `qoderQueueSays` for a status, matching upstream's `queueSays`.
pub(crate) fn queue_says_status(status: Option<&QueueStatus>) -> String {
    let Some(status) = status else {
        return "nothing of the queue".to_owned();
    };
    says([
        ("isQueued", flag(status.is_queued)),
        ("serviceAvailable", flag(status.service_available)),
        ("queueType", status.queue_type.clone()),
        ("queueCount", number(status.queue_count)),
        ("retryAfterSeconds", number(status.retry_after_sec)),
        ("waitTime", number(status.wait_time)),
        ("subCode", String::new()),
        ("modelKey", status.model_key.clone()),
    ])
}

/// Go `qoderQueueSays` for an inference refusal.
pub(crate) fn queue_says_info(info: Option<&QueueInfo>) -> String {
    let Some(info) = info else {
        return "nothing of the queue".to_owned();
    };
    says([
        ("isQueued", flag(info.is_queued)),
        ("serviceAvailable", flag(info.service_available)),
        ("queueType", info.queue_type.clone()),
        ("queueCount", number(info.queue_count)),
        ("retryAfterSeconds", number(info.retry_after_sec)),
        ("waitTime", number(info.wait_time)),
        ("subCode", info.sub_code.clone()),
        ("modelKey", info.model_key.clone()),
    ])
}
