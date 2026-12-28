//! Token-per-minute buckets: charge, refund and settle against the real usage.

use super::{RateLimiter, Span};
use std::time::Instant;

impl RateLimiter {
    /// Charges `tokens` against the key's bucket; `Err((retry_after_s, "tpm"))` when it is short.
    pub(crate) fn check_tpm_only(
        &self,
        key: &str,
        tpm: i64,
        tokens: i64,
    ) -> Result<(), (i64, &'static str)> {
        if self.check_tpm(key, tpm, tokens, Instant::now()) {
            Ok(())
        } else {
            Err((self.tpm_retry_after(key, tpm, tokens), "tpm"))
        }
    }

    pub(crate) fn check_tpm(&self, key: &str, tpm: i64, tokens: i64, now: Instant) -> bool {
        let mut inner = self.lock();
        let limit = tpm as f64;
        let bucket = inner
            .tokens
            .entry(key.to_owned())
            .or_insert_with(|| super::TokenBucket {
                tokens: limit,
                last_refill: now,
            });
        let elapsed = now
            .saturating_duration_since(bucket.last_refill)
            .as_secs_f64();
        if elapsed > 0.0 {
            bucket.tokens =
                (bucket.tokens + elapsed * limit / self.window.as_secs_f64()).min(limit);
            bucket.last_refill = now;
        }
        if bucket.tokens < tokens as f64 {
            return false;
        }
        bucket.tokens -= tokens as f64;
        true
    }

    pub(crate) fn tpm_retry_after(&self, key: &str, tpm: i64, tokens: i64) -> i64 {
        let inner = self.lock();
        let Some(bucket) = inner.tokens.get(key) else {
            return 1;
        };
        let deficit = tokens as f64 - bucket.tokens;
        if deficit <= 0.0 {
            return 1;
        }
        let refill_rate = tpm as f64 / self.window.as_secs_f64();
        (deficit / refill_rate) as i64 + 1
    }

    /// Returns a charge that never became a served request, capped at the bucket size.
    pub fn refund_tpm(&self, key: &str, tpm: i64, amount: i64) {
        if tpm <= 0 || key.is_empty() || amount <= 0 {
            return;
        }
        if let Some(bucket) = self.lock().tokens.get_mut(key) {
            bucket.tokens = (bucket.tokens + amount as f64).min(tpm as f64);
        }
    }

    /// Charges the part of the real usage the reservation under-estimated; an over-estimate is
    /// never refunded.
    pub fn settle_token_usage(&self, key: &str, tpm: i64, reserved: i64, actual: i64) {
        if tpm <= 0 || key.is_empty() || actual <= reserved {
            return;
        }
        if let Some(bucket) = self.lock().tokens.get_mut(key) {
            bucket.tokens = (bucket.tokens - (actual - reserved) as f64).max(0.0);
        }
    }

    /// Seconds until the oldest stamp inside the named span ages out.
    pub(crate) fn window_retry_after(&self, key: &str, spans: &[Span], axis: &str) -> i64 {
        let inner = self.lock();
        let Some(list) = inner
            .windows
            .get(key)
            .filter(|list| !list.stamps.is_empty())
        else {
            return 1;
        };
        let length = spans
            .iter()
            .find(|span| span.axis == axis)
            .map_or(self.window, |span| span.length);
        let now = Instant::now();
        let cutoff = now.checked_sub(length);
        let Some(oldest) = list
            .stamps
            .iter()
            .filter(|stamp| cutoff.is_none_or(|cutoff| **stamp > cutoff))
            .min()
        else {
            return 1;
        };
        (*oldest + length).saturating_duration_since(now).as_secs() as i64 + 1
    }
}
