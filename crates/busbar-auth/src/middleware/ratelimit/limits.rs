//! Effective limits for one key: global defaults, then plan, then the key's own columns.

use super::RateLimiter;
use busbar_db::repo::ApiKey;
use busbar_policy::{
    budget,
    policy::{self, KeyOverrides, PlanSource},
};
use serde_json::Value;
use std::{sync::Arc, time::Duration};

/// How long a key that opted into queueing waits for a slot.
pub const DEFAULT_QUEUE_TIMEOUT: Duration = Duration::from_secs(60);

/// Global fallback limits, evaluated per request.
pub type Defaults = Arc<dyn Fn() -> Limits + Send + Sync>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    pub rpm: i64,
    pub tpm: i64,
    pub concurrency: i64,
    pub rph: i64,
    pub rpd: i64,
    pub token_quota: i64,
    pub queue_timeout: Duration,
    pub budget: budget::Limits,
}

/// First present integer under any of `names` (the table's `rateLimitRPM` and the API's
/// `rateLimitRpm` spellings both occur in the row map).
fn int_field(key: &ApiKey, names: &[&str]) -> Option<i64> {
    names
        .iter()
        .find_map(|name| key.extra.get(*name).and_then(Value::as_i64))
}

fn text_field(key: &ApiKey, name: &str) -> String {
    key.extra
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn small(value: Option<i64>) -> Option<i32> {
    value.map(|value| i32::try_from(value).unwrap_or(i32::MAX))
}

fn overrides(key: &ApiKey) -> KeyOverrides {
    KeyOverrides {
        plan_id: Some(text_field(key, "planId")).filter(|id| !id.is_empty()),
        rpm: small(int_field(key, &["rateLimitRPM", "rateLimitRpm"])),
        tpm: small(int_field(key, &["rateLimitTPM", "rateLimitTpm"])),
        rph: small(int_field(key, &["rateLimitRPH", "rateLimitRph"])),
        rpd: small(int_field(key, &["rateLimitRPD", "rateLimitRpd"])),
        concurrency: small(int_field(key, &["rateLimitConcurrency"])),
        queue_timeout_ms: small(int_field(key, &["queueTimeoutMs"])),
        token_quota: small(int_field(key, &["tokenQuota"])),
        limit_micros: int_field(key, &["limitMicros"]).unwrap_or_default(),
        limit_tokens: int_field(key, &["limitTokens"]).unwrap_or_default(),
        period: text_field(key, "budgetPeriod"),
        alert_pct: small(int_field(key, &["alertPct"])).unwrap_or_default(),
        hard_cutoff: key.extra.get("hardCutoff").is_some_and(|value| {
            value
                .as_bool()
                .unwrap_or_else(|| value.as_i64().unwrap_or_default() != 0)
        }),
    }
}

pub fn limits_for(
    key: &ApiKey,
    defaults: Option<&Defaults>,
    plans: Option<&dyn PlanSource>,
) -> Limits {
    let mut out = defaults.map(|defaults| defaults()).unwrap_or_default();
    let overrides = overrides(key);
    let pol = policy::resolve(plans, Some(&overrides));
    for (target, value) in [
        (&mut out.rpm, pol.rpm),
        (&mut out.tpm, pol.tpm),
        (&mut out.rph, pol.rph),
        (&mut out.rpd, pol.rpd),
        (&mut out.concurrency, pol.concurrency),
        (&mut out.token_quota, pol.token_quota),
    ] {
        if value > 0 {
            *target = i64::from(value);
        }
    }
    out.budget = budget::Limits {
        limit_micros: pol.limit_micros,
        limit_tokens: pol.limit_tokens,
        period: pol.period.clone(),
        alert_pct: pol.alert_pct,
        hard_cutoff: pol.hard_cutoff,
    };
    let key_concurrency = overrides.concurrency.unwrap_or_default();
    let key_queue = overrides.queue_timeout_ms.unwrap_or_default();
    // A key that asked for a concurrency cap (or a plan that imposes one) queues by default; a cap
    // that only comes from the global fallback refuses at once unless the key opts in.
    if key_queue > 0 {
        out.queue_timeout = Duration::from_millis(key_queue as u64);
    } else if key_concurrency > 0 || (!pol.plan_id.is_empty() && pol.concurrency > 0) {
        out.queue_timeout = DEFAULT_QUEUE_TIMEOUT;
    }
    out
}

/// The TPM ceiling a key is held to, for callers that settle usage themselves.
pub fn effective_tpm(limiter: &RateLimiter, defaults: Option<&Defaults>, key: &ApiKey) -> i64 {
    limits_for(key, defaults, limiter.plan_source().as_deref()).tpm
}
