//! Per-provider limits, held while one upstream attempt is in flight.

use super::{Limits, RateLimiter};
use std::{sync::Arc, time::Duration};

pub fn provider_scope_key(provider_id: &str) -> String {
    format!("prov:{provider_id}")
}

/// Why a provider attempt was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderRefusal {
    pub axis: &'static str,
    pub retry_after: Duration,
    pub limit: i64,
}

/// Slot and TPM reservation of an admitted provider attempt; dropping it releases both.
pub struct ProviderSlot {
    limiter: Arc<RateLimiter>,
    key: String,
    tpm: i64,
    reserved: i64,
    held: bool,
}

impl ProviderSlot {
    /// Charges only the part of the usage the reservation under-estimated.
    pub fn settle(&mut self, actual: i64) {
        if self.tpm > 0 && self.reserved > 0 {
            self.limiter
                .settle_token_usage(&self.key, self.tpm, self.reserved, actual);
        }
        self.reserved = 0;
    }

    /// Frees the concurrency slot and refunds an unsettled reservation; safe to call twice.
    pub fn release(&mut self) {
        if self.held {
            self.limiter.release_concurrency(&self.key);
            self.held = false;
        }
        if self.reserved > 0 {
            self.limiter.refund_tpm(&self.key, self.tpm, self.reserved);
            self.reserved = 0;
        }
    }
}

impl Drop for ProviderSlot {
    fn drop(&mut self) {
        self.release();
    }
}

impl RateLimiter {
    /// `Ok(None)`: the provider has no limits and nothing is tracked.
    pub async fn acquire_provider(
        self: &Arc<Self>,
        provider_id: &str,
        limits: &Limits,
        prompt_tokens: i64,
    ) -> Result<Option<ProviderSlot>, ProviderRefusal> {
        if provider_id.is_empty() || (limits.rpm <= 0 && limits.tpm <= 0 && limits.concurrency <= 0)
        {
            return Ok(None);
        }
        let key = provider_scope_key(provider_id);
        let mut slot = ProviderSlot {
            limiter: Arc::clone(self),
            key: key.clone(),
            tpm: limits.tpm,
            reserved: 0,
            held: false,
        };
        if limits.tpm > 0 && prompt_tokens > 0 {
            if let Err((retry_after, axis)) = self.check_tpm_only(&key, limits.tpm, prompt_tokens) {
                return Err(ProviderRefusal {
                    axis,
                    limit: limits.tpm,
                    retry_after: Duration::from_secs(retry_after as u64),
                });
            }
            slot.reserved = prompt_tokens;
        }
        let (waited, ok) = self
            .acquire(&key, limits.rpm, limits.concurrency, limits.queue_timeout)
            .await;
        if waited > Duration::ZERO {
            busbar_resilience::observ::default_metrics()
                .observe_rate_limit_queue_wait_for("provider", waited.as_secs_f64());
        }
        if !ok {
            slot.release();
            return Err(ProviderRefusal {
                axis: super::layer::queue_scope(limits),
                limit: super::layer::queue_limit(limits),
                retry_after: Duration::from_secs(super::layer::queue_retry_after(limits) as u64),
            });
        }
        slot.held = limits.concurrency > 0;
        Ok(Some(slot))
    }
}
