//! Operator HTTP hooks: the operator names URLs in settings and the gateway POSTs
//! the request (or response) JSON to them around every dispatch.
//!
//! A pre-call hook may reject (its 4xx status and body are relayed to the client,
//! the upstream is never dialed) or pass through (2xx, optionally rewriting the
//! request body); a post-call hook may observe or rewrite the buffered response.
//! Every call is timeout-bounded. Hooks fail open by default (a dead endpoint
//! never breaks a request) and a hook marked blocking turns its own
//! infrastructure failure into a 503 instead.

use serde_json::{Value, json};
use std::pin::Pin;

pub const DEFAULT_HOOK_TIMEOUT_MS: u64 = 5000;
pub const MAX_HOOK_TIMEOUT_MS: u64 = 30000;

const STAGE_PRE_CALL: &str = "pre_call";
const STAGE_POST_CALL: &str = "post_call";

/// One operator hook endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HookConfig {
    pub url: String,
    /// Non-positive means the default.
    pub timeout_ms: i64,
    pub blocking: bool,
}

impl HookConfig {
    /// The call timeout, defaulted and capped.
    pub fn effective_timeout_ms(&self) -> u64 {
        match u64::try_from(self.timeout_ms) {
            Ok(0) | Err(_) => DEFAULT_HOOK_TIMEOUT_MS,
            Ok(ms) => ms.min(MAX_HOOK_TIMEOUT_MS),
        }
    }
}

/// Answer of one hook call; a timeout, refused connection or mid-body failure is
/// an `Err`, never a verdict.
pub type HookReply = Result<(u16, Vec<u8>), String>;

/// Transport for hook calls, so this crate stays free of an HTTP client.
pub trait HookCaller: Send + Sync {
    /// POST `payload` as JSON to `hook.url`, bounded by `hook.effective_timeout_ms()`.
    fn call<'a>(
        &'a self,
        hook: &'a HookConfig,
        payload: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = HookReply> + Send + 'a>>;
}

/// An answer the hook stage produced: the hook's own 4xx verdict or a blocking
/// hook's failure. Final for the whole turn the way a guardrail block is: a hook
/// verdict neither parks accounts nor replays the request at the next member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookRejection {
    pub status: u16,
    pub body: Vec<u8>,
}

impl std::fmt::Display for HookRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "hook rejected with status {}", self.status)
    }
}

impl std::error::Error for HookRejection {}

/// One request's resolved hook configuration plus the correlation fields every
/// payload carries.
#[derive(Debug, Clone, Default)]
pub struct HookStage {
    pub pre: Vec<HookConfig>,
    pub post: Vec<HookConfig>,
    /// Resolved wire model of this attempt.
    pub model: String,
    pub request_id: String,
    pub api_key_id: String,
}

impl HookStage {
    /// Whether the stage has any hook to call.
    pub fn is_empty(&self) -> bool {
        self.pre.is_empty() && self.post.is_empty()
    }

    /// Apply the pre-call stage to the body about to be dispatched. Hooks run in
    /// settings order and each sees the previous one's mutation.
    pub async fn run_pre(
        &self,
        caller: &dyn HookCaller,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, HookRejection> {
        self.run_stage(caller, STAGE_PRE_CALL, &self.pre, body)
            .await
    }

    /// Apply the post-call stage to the buffered response body, after the
    /// guardrail pass and before the client dialect is rendered.
    pub async fn run_post(
        &self,
        caller: &dyn HookCaller,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, HookRejection> {
        self.run_stage(caller, STAGE_POST_CALL, &self.post, body)
            .await
    }

    fn envelope(&self, stage: &str, body: &[u8]) -> Option<Vec<u8>> {
        let body: Value = serde_json::from_slice(body).ok()?;
        let mut env = json!({
            "stage": stage,
            "request_id": self.request_id,
            "api_key_id": self.api_key_id,
            "body": body,
        });
        if !self.model.is_empty() {
            env["model"] = Value::String(self.model.clone());
        }
        serde_json::to_vec(&env).ok()
    }

    async fn run_stage(
        &self,
        caller: &dyn HookCaller,
        stage: &str,
        hooks: &[HookConfig],
        mut body: Vec<u8>,
    ) -> Result<Vec<u8>, HookRejection> {
        if hooks.is_empty() {
            return Ok(body);
        }
        // The stage cannot send a body that is not JSON; failing open keeps the
        // request alive.
        let Some(mut payload) = self.envelope(stage, &body) else {
            return Ok(body);
        };
        for (i, hook) in hooks.iter().enumerate() {
            match caller.call(hook, &payload).await {
                Err(e) if hook.blocking => return Err(failure_rejection(stage, i, &e)),
                Err(_) => {}
                Ok((status, resp)) if stage == STAGE_PRE_CALL && (400..500).contains(&status) => {
                    // The hook's own verdict: relay its status and body.
                    return Err(HookRejection { status, body: resp });
                }
                Ok((status, resp)) if (200..300).contains(&status) => {
                    if resp.is_empty() {
                        continue; // observe-only: the bytes pass through unchanged
                    }
                    // A mutation that is not a JSON object would corrupt the
                    // pipeline downstream, so it is refused.
                    if !matches!(serde_json::from_slice::<Value>(&resp), Ok(Value::Object(_))) {
                        continue;
                    }
                    body = resp;
                    match self.envelope(stage, &body) {
                        Some(p) => payload = p,
                        None => return Ok(body),
                    }
                }
                Ok((status, _)) => {
                    if hook.blocking {
                        return Err(failure_rejection(
                            stage,
                            i,
                            &format!("hook answered {status}"),
                        ));
                    }
                }
            }
        }
        Ok(body)
    }
}

/// The 503 a blocking hook's failure reports. Names the hook by its list index,
/// never by URL: operator hook URLs routinely carry tokens and the body goes to
/// the client.
fn failure_rejection(stage: &str, index: usize, cause: &str) -> HookRejection {
    let body = json!({"error": {
        "message": format!("{stage} hook #{index} failed: {cause}"),
        "type": "hook_error",
        "code": 503,
    }});
    HookRejection {
        status: 503,
        body: serde_json::to_vec(&body).unwrap_or_default(),
    }
}
