//! Per-client-address ceilings, counted in the same limiter under an `ip:` scope.

use super::{DAY, HOUR, RateLimiter, Span};
use std::time::Duration;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IpLimits {
    pub per_minute: i64,
    pub per_hour: i64,
    pub per_day: i64,
    pub concurrency: i64,
}

impl IpLimits {
    pub fn armed(&self) -> bool {
        self.per_minute > 0 || self.per_hour > 0 || self.per_day > 0 || self.concurrency > 0
    }

    fn spans(&self, minute: Duration) -> Vec<Span> {
        [
            (self.per_minute, minute, "ip_rpm"),
            (self.per_hour, HOUR, "ip_rph"),
            (self.per_day, DAY, "ip_rpd"),
        ]
        .into_iter()
        .filter(|(limit, ..)| *limit > 0)
        .map(|(limit, length, axis)| Span {
            limit,
            length,
            axis,
        })
        .collect()
    }
}

/// Namespaced so an address can never collide with an API key id.
pub fn ip_scope_key(ip: &str) -> String {
    format!("ip:{ip}")
}

impl RateLimiter {
    /// Admits one request from `ip` against `limits`; an unarmed ceiling or unknown address is free.
    pub async fn acquire_ip(
        &self,
        ip: &str,
        limits: &IpLimits,
        timeout: Duration,
    ) -> (Duration, bool) {
        if ip.is_empty() || !limits.armed() {
            return (Duration::ZERO, true);
        }
        self.acquire_scoped(
            &ip_scope_key(ip),
            limits.spans(self.window),
            limits.concurrency,
            timeout,
            std::future::pending(),
        )
        .await
    }
}
