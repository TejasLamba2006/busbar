//! ChatGPT plan and workspace of a Codex credential (Go `internal/codexplan`).
//!
//! The access token's own claims win: the stored values are written at sign-in and go stale when
//! the account changes plan. The claims are routing metadata read off a token the provider issued,
//! never an authorization check, so the signature is not verified.

use base64::Engine;
use serde_json::Value;

const AUTH_CLAIM: &str = "https://api.openai.com/auth";

/// What the credential says about its seat; an empty field is unknown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seat {
    pub plan: String,
    pub account_id: String,
}

pub fn seat(credential: &str, provider_specific_data: Option<&Value>) -> Seat {
    let claims = auth_claims(credential);
    let claim = |key: &str| text(claims.as_ref(), key);
    let stored = |key: &str| text(provider_specific_data, key);
    Seat {
        plan: claim("chatgpt_plan_type").or_else(|| stored("chatgptPlanType")).unwrap_or_default(),
        account_id: claim("chatgpt_account_id")
            .or_else(|| stored("chatgptAccountId"))
            .or_else(|| stored("chatgpt_account_id"))
            .unwrap_or_default(),
    }
}

fn text(object: Option<&Value>, key: &str) -> Option<String> {
    let value = object?.get(key)?.as_str()?.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn auth_claims(credential: &str) -> Option<Value> {
    let payload = credential.trim().split('.').nth(1)?.trim_end_matches('=');
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload).ok()?;
    let mut claims: Value = serde_json::from_slice(&raw).ok()?;
    claims.get_mut(AUTH_CLAIM).map(Value::take)
}
