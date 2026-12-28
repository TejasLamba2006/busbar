//! Credential refresh for `GET /api/usage/{connectionId}`.
//!
//! Without it a connection whose access token aged out answers the quota API
//! with 401/403 while chat traffic, which refreshes on its own path, keeps
//! working. The route refreshes before the read and retries once when the
//! provider reports an auth-expired message.
//!
//! Two deliberate differences from upstream: a recoverable refresh failure is
//! surfaced as a quota message on a 200 (a 401 would log the dashboard user out),
//! and the stored row is re-read inside the refresh lock because providers that
//! rotate single-use refresh tokens revoke the whole session on reuse.

use std::time::Duration;

use chrono::{DateTime, Utc};
use busbar_core::Error;
use busbar_db::repo::ProviderConnection;
use serde_json::{Map, Value};

use crate::ApiState;

/// Mutable view of a connection's stored blob that a quota read and its refresh operate on.
#[derive(Clone, Debug)]
pub(crate) struct Credentials {
    pub raw: Map<String, Value>,
    pub provider: String,
}

fn text<'a>(raw: &'a Map<String, Value>, key: &str) -> &'a str {
    raw.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Mirrors upstream `getRefreshLeadMs`: how long before expiry a provider is refreshed.
fn refresh_lead(provider: &str) -> Duration {
    const MINUTE: u64 = 60;
    let canonical = busbar_providers::registry::resolve_alias(provider);
    Duration::from_secs(match canonical {
        "antigravity" | "grok-cli" | "kimi" | "kimi-coding" => 5 * MINUTE,
        "claude" => 4 * 60 * MINUTE,
        "codex" | "minimax-code" | "minimax-code-global" => 10 * MINUTE,
        "iflow" => 24 * 60 * MINUTE,
        _ => 5 * MINUTE,
    })
}

impl Credentials {
    pub fn new(provider: &str, raw: Map<String, Value>) -> Self {
        Self {
            raw,
            provider: provider.to_owned(),
        }
    }

    /// Token a quota read must present; providers that store an OAuth token in apiKey are covered.
    pub fn access_token(&self) -> &str {
        match text(&self.raw, "accessToken") {
            "" => text(&self.raw, "apiKey"),
            token => token,
        }
    }

    /// An absent or unparseable `expiresAt` means "no expiry to trust" and answers false.
    pub fn needs_refresh(&self) -> bool {
        let expires = text(&self.raw, "expiresAt").trim();
        let Ok(expires) = DateTime::parse_from_rfc3339(expires) else {
            return false;
        };
        let lead = chrono::Duration::from_std(refresh_lead(&self.provider)).unwrap_or_default();
        Utc::now() > expires.with_timezone(&Utc) - lead
    }
}

/// True when this connection carries refreshable credentials (upstream gates on authType oauth).
pub(super) fn is_usage_refreshable(auth_type: &str, raw: &Map<String, Value>) -> bool {
    auth_type == "oauth" && !text(raw, "refreshToken").trim().is_empty()
}

/// Mirrors upstream `isAuthExpiredMessage`.
pub(super) fn is_auth_expired_message(message: &str) -> bool {
    let message = message.to_lowercase();
    [
        "expired",
        "authentication",
        "unauthorized",
        "401",
        "re-authorize",
    ]
    .iter()
    .any(|pattern| message.contains(pattern))
}

/// What one guarded refresh did, so the caller can tell a skipped refresh from a failure.
#[derive(Debug, Default, Clone)]
pub(crate) struct RefreshOutcome {
    pub attempted: bool,
    pub refreshed: bool,
    pub error: Option<String>,
}

fn no_refresher(error: &Error) -> bool {
    matches!(error, Error::Internal(message)
        if message.starts_with("no OAuth refresher for") || message == "oauth refresh not configured")
}

/// One guarded refresh, through the shared entry in `busbar-chat`: one exchange per connection no
/// matter who asks, the stored row (not this caller's snapshot) decides which refresh token is
/// spent, and an account parked for a dead grant is skipped, because re-spending the single-use
/// token would answer invalid_grant again. `creds.raw` becomes the refreshed row, so the read
/// after the refresh sends the new token.
pub(crate) async fn run_usage_refresh(
    state: &ApiState,
    conn: &ProviderConnection,
    creds: &mut Credentials,
) -> RefreshOutcome {
    if !is_usage_refreshable(&conn.auth_type, &creds.raw) {
        return RefreshOutcome::default();
    }
    // Go `runUsageRefresh`: the row, not the snapshot, says whether the grant is already parked.
    match state.chat.repo.get_provider_connection_by_id(&conn.id) {
        Ok(Some(latest)) if busbar_db::repo::connection_requires_reauth(&latest.data) => {
            return RefreshOutcome::default();
        }
        Ok(Some(_)) => {}
        // Go `adoptStoredUsageCredentials`: a row that cannot be read back leaves the caller's
        // snapshot as the credentials to spend; there is no row to persist the rotation to.
        Ok(None) | Err(_) => return refresh_snapshot(state, conn, creds).await,
    }
    let rejected = text(&creds.raw, "accessToken").to_owned();
    let mode = busbar_chat::service::RefreshMode::Forced {
        rejected_access_token: rejected.clone(),
    };
    match busbar_chat::service::refresh_oauth_connection(&state.chat, &conn.id, mode).await {
        Ok(Some(row)) => match serde_json::from_str::<Map<String, Value>>(&row.data) {
            Ok(fresh) if text(&fresh, "accessToken") != rejected => {
                creds.raw = fresh;
                RefreshOutcome {
                    attempted: true,
                    refreshed: true,
                    error: None,
                }
            }
            // Nothing changed: the account is parked, or has no refresh token to spend.
            _ => RefreshOutcome::default(),
        },
        Ok(None) => RefreshOutcome::default(),
        // A provider with no refresher is nothing to do, not a failure.
        Err(error) if no_refresher(&error) => RefreshOutcome::default(),
        Err(error) => RefreshOutcome {
            attempted: true,
            refreshed: false,
            error: Some(busbar_chat::service::refresh_failure_message(
                &conn.provider,
                &error,
            )),
        },
    }
}

async fn refresh_snapshot(
    state: &ApiState,
    conn: &ProviderConnection,
    creds: &mut Credentials,
) -> RefreshOutcome {
    match state
        .chat
        .token_refresher
        .refresh_forced(&conn.provider, &creds.raw)
        .await
    {
        Ok(fresh) if !fresh.access_token.is_empty() => {
            creds.raw.insert("accessToken".into(), Value::String(fresh.access_token));
            if let Some(refresh_token) = fresh.refresh_token.filter(|token| !token.is_empty()) {
                creds.raw.insert("refreshToken".into(), Value::String(refresh_token));
            }
            RefreshOutcome {
                attempted: true,
                refreshed: true,
                error: None,
            }
        }
        Ok(_) => RefreshOutcome::default(),
        Err(error) if no_refresher(&error) => RefreshOutcome::default(),
        Err(error) => RefreshOutcome {
            attempted: true,
            refreshed: false,
            error: Some(busbar_chat::service::refresh_failure_message(
                &conn.provider,
                &error,
            )),
        },
    }
}

#[cfg(test)]
mod tests;
