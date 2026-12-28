//! Duplicate connection detection: the stable account identity a credential carries.
//!
//! Re-running an OAuth flow for an account that is already connected must not insert a second
//! row, because fallback would then lock the same account's quota twice. Providers without a
//! stable identity (kiro, cloudflare-ai, openai-compatible-*) are deliberately not deduplicated.

use base64::Engine;
use serde_json::{Map, Value};

use crate::ApiState;
use busbar_db::repo::ProviderConnection;

/// Stable identity of a connection; an empty `kind` means the provider has none.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ConnectionIdentity {
    pub kind: &'static str,
    pub value: String,
}

fn text<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

pub(crate) fn identity_of(provider: &str, data: &Map<String, Value>) -> ConnectionIdentity {
    let canonical = busbar_providers::registry::resolve_alias(provider);
    let psd = data.get("providerSpecificData").and_then(Value::as_object);
    let found = |kind, value: &str| ConnectionIdentity {
        kind,
        value: value.to_owned(),
    };
    match canonical {
        "github" => {
            for (key, kind) in [
                ("githubUserId", "githubUserId"),
                ("githubLogin", "githubLogin"),
                ("githubEmail", "githubEmail"),
            ] {
                if let Some(value) = psd.and_then(|psd| text(psd, key)) {
                    return found(kind, value);
                }
            }
        }
        "antigravity" => {
            if let Some(email) = text(data, "email").or_else(|| psd.and_then(|psd| text(psd, "email")))
            {
                return found("googleEmail", email);
            }
        }
        "codebuddy-cn" | "codebuddy-intl" | "codebuddy" => {
            if let Some(sub) = jwt_subject(access_token_of(data)) {
                return found("jwtSubject", &sub);
            }
            if let Some(email) = text(data, "email") {
                return found("email", email);
            }
        }
        _ => {}
    }
    match jwt_subject(access_token_of(data)) {
        Some(sub) => found("jwtSubject", &sub),
        None => ConnectionIdentity::default(),
    }
}

fn access_token_of(data: &Map<String, Value>) -> &str {
    ["accessToken", "apiKey", "authToken"]
        .iter()
        .find_map(|key| {
            data.get(*key)
                .and_then(Value::as_str)
                .filter(|token| !token.trim().is_empty())
        })
        .unwrap_or_default()
}

/// The `sub` claim of an unverified JWT; the signature is the provider's business.
fn jwt_subject(token: &str) -> Option<String> {
    if !token.starts_with("eyJ") {
        return None;
    }
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| base64::engine::general_purpose::STANDARD.decode(payload))
        .ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    let sub = claims.get("sub")?.as_str()?.trim();
    (!sub.is_empty()).then(|| sub.to_owned())
}

pub(crate) fn same_identity(a: &ConnectionIdentity, b: &ConnectionIdentity) -> bool {
    !a.kind.is_empty() && a == b
}

/// The existing connection holding the same account as `data`, plus the identity kind that matched.
pub(crate) fn find_duplicate_connection(
    state: &ApiState,
    provider: &str,
    data: &Map<String, Value>,
) -> Option<(ProviderConnection, &'static str)> {
    let incoming = identity_of(provider, data);
    if incoming.kind.is_empty() {
        return None;
    }
    let canonical = busbar_providers::registry::resolve_alias(provider);
    state
        .repo
        .get_provider_connections("", false)
        .ok()?
        .into_iter()
        .find(|connection| {
            // Two providers may hold the same Google account without duplicating each other.
            !connection.id.is_empty()
                && busbar_providers::registry::resolve_alias(&connection.provider) == canonical
                && serde_json::from_str::<Map<String, Value>>(&connection.data)
                    .is_ok_and(|existing| {
                        same_identity(&incoming, &identity_of(&connection.provider, &existing))
                    })
        })
        .map(|connection| (connection, incoming.kind))
}
