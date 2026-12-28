//! Mounts the per-key admission middleware (Go `RequireRateLimit`) over the engine routes.

use std::{sync::Arc, time::Duration};

use busbar_auth::middleware::ratelimit::{Defaults, IpLimits, Limits, RateLimitState, RateLimiter};
use busbar_db::repo::Repo;
use busbar_policy::{
    budget,
    policy::{Plan, PlanSource},
};

struct PlanLookup(Arc<Repo>);

impl PlanSource for PlanLookup {
    fn get_plan(&self, id: &str) -> Option<Plan> {
        let plan = self.0.get_plan(id).ok().flatten()?;
        Some(Plan {
            id: plan.id,
            rpm: plan.rpm_limit as i32,
            tpm: plan.tpm_limit as i32,
            rph: plan.rph_limit as i32,
            rpd: plan.rpd_limit as i32,
            concurrency: plan.concurrency_limit as i32,
            limit_micros: plan.limit_micros,
            limit_tokens: plan.limit_tokens,
            period: plan.period,
            alert_pct: plan.alert_pct as i32,
            hard_cutoff: plan.hard_cutoff != 0,
            allowed_models: plan.allowed_models,
        })
    }
}

struct Ledger(Arc<Repo>);

impl budget::Reader for Ledger {
    fn spend_for_key_since(&self, raw_key: &str, since: &str) -> Result<budget::Spend, String> {
        self.0
            .spend_for_key_since(raw_key, since)
            .map_err(|error| error.to_string())
    }
}

/// One limiter per router: the window is a startup read, the fallback limits are read per request.
pub(crate) fn rate_limit_state(
    repo: &Arc<Repo>,
    db: &busbar_db::Db,
    provider_limiter: Arc<RateLimiter>,
) -> RateLimitState {
    let window = busbar_db::settings::get_rate_limit_defaults(db)
        .window_seconds
        .max(0) as u64;
    let limiter = RateLimiter::new(Duration::from_secs(window));
    limiter.set_plan_source(Arc::new(PlanLookup(repo.clone())));
    limiter.set_budget_reader(Arc::new(Ledger(repo.clone())));
    limiter.set_notifier(Arc::new(busbar_auth::webhook::WebhookNotifier));
    provider_limiter.set_plan_source(Arc::new(PlanLookup(repo.clone())));
    provider_limiter.set_budget_reader(Arc::new(Ledger(repo.clone())));
    busbar_api::providers::set_provider_limiter(provider_limiter);
    let (db, pushed) = (db.clone(), limiter.clone());
    let defaults: Defaults = Arc::new(move || {
        let d = busbar_db::settings::get_rate_limit_defaults(&db);
        // Pushed even when the master switch is off: the IP gate checks its own zero value.
        pushed.set_ip_limits(IpLimits {
            per_minute: d.per_ip_minute,
            per_hour: d.per_ip_hour,
            per_day: d.per_ip_day,
            concurrency: d.per_ip_concurrency,
        });
        if d.enabled {
            Limits {
                rpm: d.rpm,
                tpm: d.tpm,
                concurrency: d.concurrency,
                ..Limits::default()
            }
        } else {
            Limits::default()
        }
    });
    RateLimitState {
        limiter,
        defaults: Some(defaults),
        usage: Some(repo.clone()),
    }
}
