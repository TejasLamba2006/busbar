//! The operator's end-to-end bound on one chat request (Go `deadline.go`).
//!
//! It is the last line of defence against a hung upstream, not a limit on a slow one, which is
//! why it is off by default. A request cut by it is the gateway's own timeout (504): the account
//! was never exercised, so nothing is parked.

use std::time::Duration;

use axum::response::Response;
use http::StatusCode;

use crate::ChatState;

/// The body clients see when the gateway's own deadline cut the request.
pub const TOTAL_REQUEST_TIMEOUT_BODY: &str = r#"{"error":{"message":"request exceeded the gateway's total request timeout","type":"server_error","code":"gateway_timeout"}}"#;

pub fn total_request_timeout_response() -> Response {
    let mut response = Response::new(axum::body::Body::from(TOTAL_REQUEST_TIMEOUT_BODY));
    *response.status_mut() = StatusCode::GATEWAY_TIMEOUT;
    response.headers_mut().insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/json"),
    );
    response
}

/// Bounds one upstream attempt (Go `withProviderAttemptDeadline`): an expiry fails over to the
/// next candidate like any other upstream failure, and it composes inside the total-request
/// timeout, so the node value never extends an outer bound.
pub async fn within_attempt_bound<T>(
    bound: Option<Duration>,
    attempt: impl Future<Output = busbar_core::Result<T>>,
) -> busbar_core::Result<T> {
    let Some(bound) = bound else {
        return attempt.await;
    };
    tokio::time::timeout(bound, attempt).await.unwrap_or_else(|_| {
        Err(busbar_core::Error::Transport(format!(
            "upstream did not answer within the provider's {}ms bound",
            bound.as_millis()
        )))
    })
}

impl ChatState {
    /// Go `providerUpstreamTimeout`: the node's stored `upstreamTimeoutMs`, tightened to the
    /// global total timeout when that is smaller. A node that stores nothing answers `None`: the
    /// global regime governs exactly as before.
    pub fn provider_upstream_timeout(
        &self,
        memo: &busbar_db::repo::RequestMemo,
        provider: &str,
    ) -> Option<Duration> {
        if provider.is_empty() || busbar_providers::registry::get(provider).is_some() {
            return None;
        }
        let state = crate::provider_limits::ProviderLimitState::for_request(memo);
        let limits = crate::provider_limits::provider_limits_for(&self.repo, &state, provider);
        if limits.upstream_timeout_ms <= 0 {
            return None;
        }
        let bound = Duration::from_millis(limits.upstream_timeout_ms as u64);
        Some(self.total_request_timeout(memo).map_or(bound, |global| global.min(bound)))
    }

    /// The operator's end-to-end bound from the settings row; `None` when unset, zero or the row
    /// cannot be read (an unbounded request is the "off" state).
    pub fn total_request_timeout(&self, memo: &busbar_db::repo::RequestMemo) -> Option<Duration> {
        let ms = self.repo.settings_for_request(memo)?.total_request_timeout_ms;
        (ms > 0).then(|| Duration::from_millis(ms as u64))
    }
}
