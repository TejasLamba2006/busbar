//! Outbound event notifications (Go `internal/webhook`, issues #2665 and #2684): one generic
//! webhook URL, per-event flags, HMAC-signed bodies and credential masking. Delivery is
//! fire-and-forget: a failed POST is logged and retried once, never propagated to the request
//! that produced the event.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use hmac::{Hmac, Mac};
use busbar_db::settings::SettingsData;
use serde_json::{Map, Value};
use sha2::Sha256;

use crate::middleware::ratelimit::QuotaNotifier;

/// How long the settings row is cached, so an enabled event costs no DB read per row.
const CONFIG_TTL: Duration = Duration::from_secs(30);
/// Budget-alert dedupe window: one delivery per scope+event per window.
const DEDUPE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const RETRY_BACKOFF: Duration = Duration::from_secs(2);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// HMAC-SHA256 tag of the exact body bytes as `sha256=<hex>`.
pub const SIGNATURE_HEADER: &str = "X-Webhook-Signature";
/// The event type, so a receiver can route without decoding the body.
pub const EVENT_HEADER: &str = "X-Webhook-Event";

/// Resolves the current settings; `None` means "no configuration".
pub type Source = Arc<dyn Fn() -> Option<SettingsData> + Send + Sync>;

#[derive(Default)]
struct State {
    source: Option<Source>,
    cached: Option<Arc<SettingsData>>,
    read_at: Option<Instant>,
    /// `scope|event` to the time its window started.
    dedupe: HashMap<String, Instant>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);
static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .unwrap_or_default()
});

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Go `SetSource`: wires the settings reader used to resolve webhook configuration.
pub fn set_source(source: Source) {
    let mut state = state();
    state.source = Some(source);
    state.cached = None;
}

/// Go `ResetForTest`: forgets the source, the config cache and the dedupe windows.
#[doc(hidden)]
pub fn reset_for_test() {
    *state() = State::default();
}

/// The cached settings, re-read through the source at most once per [`CONFIG_TTL`]. A failed read
/// is remembered as "no config" only until the next call, as in Go, where nil is never cached.
fn current() -> Option<Arc<SettingsData>> {
    let source = {
        let state = state();
        let source = state.source.clone()?;
        if let (Some(cached), Some(read_at)) = (&state.cached, state.read_at)
            && read_at.elapsed() < CONFIG_TTL
        {
            return Some(cached.clone());
        }
        source
    };
    let fresh = source().map(Arc::new);
    let mut state = state();
    state.cached.clone_from(&fresh);
    state.read_at = Some(Instant::now());
    fresh
}

fn event_enabled(settings: &SettingsData, event: &str) -> bool {
    match event {
        "usage" => settings.webhook_events.usage,
        "quota" => settings.webhook_events.quota,
        "error" => settings.webhook_events.error,
        _ => false,
    }
}

/// Go `Notify`: fires one event fire-and-forget. `event` is `usage`, `quota` or `error`; anything
/// else is dropped. The payload must already carry aggregates and no raw credential; key-like
/// fields are replaced with `[masked]` unless the operator disabled masking.
pub fn notify(event: &str, payload: Value) {
    if !matches!(event, "usage" | "quota" | "error") {
        return;
    }
    // Outside a runtime (a sync unit test) there is nobody to deliver for.
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let event = event.to_owned();
    runtime.spawn(async move {
        let Some(settings) = current() else {
            return;
        };
        if !settings.webhook_enabled
            || settings.webhook_url.is_empty()
            || !event_enabled(&settings, &event)
        {
            return;
        }
        if event == "quota" && !claim_dedupe(&quota_scope(&payload), Instant::now()) {
            return;
        }
        let masked = mask_payload(payload, settings.webhook_events.masking_enabled());
        match serde_json::to_vec(&masked) {
            Ok(body) => {
                deliver(&settings.webhook_url, &settings.webhook_secret, &event, body).await;
            }
            Err(error) => tracing::warn!(%event, %error, "[webhook] marshal payload failed"),
        }
    });
}

/// One key's ID plus the event name; a payload without both is unscoped and always delivers.
fn quota_scope(payload: &Value) -> String {
    let field = |name: &str| payload.get(name).and_then(Value::as_str).unwrap_or_default();
    format!("{}|{}", field("apiKeyId"), field("name"))
}

/// Records a delivery for `scope` and reports whether the caller owns it: the first claim inside
/// the window delivers, every later one is suppressed. Expired entries go on the same walk.
fn claim_dedupe(scope: &str, now: Instant) -> bool {
    let mut state = state();
    if state
        .dedupe
        .get(scope)
        .is_some_and(|at| now.saturating_duration_since(*at) < DEDUPE_TTL)
    {
        return false;
    }
    state.dedupe.insert(scope.to_owned(), now);
    state
        .dedupe
        .retain(|_, at| now.saturating_duration_since(*at) < DEDUPE_TTL);
    true
}

/// POSTs the body and retries once after a short backoff. A 4xx is a permanent rejection.
async fn deliver(url: &str, secret: &str, event: &str, body: Vec<u8>) {
    for attempt in 0..2 {
        if attempt > 0 {
            tokio::time::sleep(RETRY_BACKOFF).await;
        }
        let mut request = CLIENT
            .post(url)
            .header("Content-Type", "application/json")
            .header(EVENT_HEADER, event)
            .body(body.clone());
        if !secret.is_empty() {
            request = request.header(SIGNATURE_HEADER, signature(secret, &body));
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                tracing::warn!(event, attempt = attempt + 1, %error, "[webhook] delivery failed");
                continue;
            }
        };
        let status = response.status();
        if status.is_success() {
            return;
        }
        if status.is_server_error() {
            tracing::warn!(event, attempt = attempt + 1, status = status.as_u16(), "[webhook] delivery rejected");
        } else {
            tracing::warn!(event, status = status.as_u16(), "[webhook] delivery rejected, not retrying");
            return;
        }
    }
}

/// `sha256=` plus the lowercase hex HMAC-SHA256 of the exact body bytes.
pub fn signature(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes any key length");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// Field names the masker replaces: lower-cased with `_` and `-` stripped, so `apiKey`, `api_key`
/// and `Api-Key` all match. Defense in depth; payload builders never put a raw credential in.
fn is_sensitive(key: &str) -> bool {
    let key: String = key
        .chars()
        .filter(|c| !matches!(c, '_' | '-'))
        .flat_map(char::to_lowercase)
        .collect();
    matches!(
        key.as_str(),
        "apikey" | "key" | "token" | "secret" | "password" | "authorization" | "credential" | "cookie"
    )
}

/// Copies the payload with every key-like field replaced by `[masked]`; maps and arrays are walked.
pub fn mask_payload(payload: Value, mask: bool) -> Value {
    if mask { mask_value(payload) } else { payload }
}

fn mask_value(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| {
                    let value = if is_sensitive(&key) {
                        Value::String("[masked]".into())
                    } else {
                        mask_value(value)
                    };
                    (key, value)
                })
                .collect::<Map<_, _>>(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(mask_value).collect()),
        other => other,
    }
}

/// Feeds the budget limiter's `quota` events (Go `middleware.notifyBudgetWebhook`).
pub struct WebhookNotifier;

impl QuotaNotifier for WebhookNotifier {
    fn notify(&self, event: &str, payload: Map<String, Value>) {
        notify(event, Value::Object(payload));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_key_like_fields_at_any_depth_without_touching_the_input() {
        let payload = serde_json::json!({
            "apiKey": "sk-1", "api_key": "sk-2", "Api-Key": "sk-3",
            "model": "m", "nested": {"token": "t", "list": [{"Password": "p", "n": 1}]},
        });
        let masked = mask_payload(payload.clone(), true);
        assert_eq!(masked["apiKey"], "[masked]");
        assert_eq!(masked["api_key"], "[masked]");
        assert_eq!(masked["Api-Key"], "[masked]");
        assert_eq!(masked["model"], "m");
        assert_eq!(masked["nested"]["token"], "[masked]");
        assert_eq!(masked["nested"]["list"][0]["Password"], "[masked]");
        assert_eq!(masked["nested"]["list"][0]["n"], 1);
        assert_eq!(mask_payload(payload.clone(), false), payload);
    }

    #[test]
    fn signature_is_hmac_sha256_of_the_body() {
        // RFC 4231 test case 2.
        assert_eq!(
            signature("Jefe", b"what do ya want for nothing?"),
            "sha256=5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn quota_scope_dedupes_per_key_and_event() {
        let first = claim_dedupe("k1|budget_approaching", Instant::now());
        let second = claim_dedupe("k1|budget_approaching", Instant::now());
        let other = claim_dedupe("k1|budget_exhausted", Instant::now());
        assert!(first && !second && other);
        assert_eq!(
            quota_scope(&serde_json::json!({"apiKeyId": "k1", "name": "budget_exhausted"})),
            "k1|budget_exhausted"
        );
    }
}
