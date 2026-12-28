use std::sync::Arc;

/// Policy values inherited by an API key.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub id: String,
    pub rpm: i32,
    pub tpm: i32,
    pub rph: i32,
    pub rpd: i32,
    pub concurrency: i32,
    pub limit_micros: i64,
    pub limit_tokens: i64,
    pub period: String,
    pub alert_pct: i32,
    pub hard_cutoff: bool,
    pub allowed_models: Vec<String>,
}

/// The subset of key columns that override a plan when explicitly configured.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyOverrides {
    pub plan_id: Option<String>,
    pub rpm: Option<i32>,
    pub tpm: Option<i32>,
    pub rph: Option<i32>,
    pub rpd: Option<i32>,
    pub concurrency: Option<i32>,
    pub queue_timeout_ms: Option<i32>,
    pub token_quota: Option<i32>,
    pub limit_micros: i64,
    pub limit_tokens: i64,
    pub period: String,
    pub alert_pct: i32,
    pub hard_cutoff: bool,
}

/// Plan lookup boundary. Read errors intentionally degrade to no plan.
pub trait PlanSource: Send + Sync {
    fn get_plan(&self, id: &str) -> Option<Plan>;
}

/// Effective limits after plan defaults and key overrides.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectivePolicy {
    pub plan_id: String,
    pub rpm: i32,
    pub tpm: i32,
    pub rph: i32,
    pub rpd: i32,
    pub concurrency: i32,
    pub queue_timeout_ms: i32,
    pub token_quota: i32,
    pub limit_micros: i64,
    pub limit_tokens: i64,
    pub period: String,
    pub alert_pct: i32,
    pub hard_cutoff: bool,
    pub allowed_models: Vec<String>,
}

/// Resolve plan values, then apply only positive/non-empty key overrides.
pub fn resolve(plans: Option<&dyn PlanSource>, key: Option<&KeyOverrides>) -> EffectivePolicy {
    let Some(key) = key else {
        return EffectivePolicy::default();
    };
    let mut result = EffectivePolicy::default();
    if let (Some(source), Some(id)) = (plans, key.plan_id.as_deref()) {
        let id = id.trim();
        if !id.is_empty()
            && let Some(plan) = source.get_plan(id)
        {
            result = EffectivePolicy {
                plan_id: plan.id,
                rpm: plan.rpm,
                tpm: plan.tpm,
                rph: plan.rph,
                rpd: plan.rpd,
                concurrency: plan.concurrency,
                limit_micros: plan.limit_micros,
                limit_tokens: plan.limit_tokens,
                period: plan.period,
                alert_pct: plan.alert_pct,
                hard_cutoff: plan.hard_cutoff,
                allowed_models: plan.allowed_models,
                ..EffectivePolicy::default()
            };
        }
    }
    macro_rules! positive {
        ($field:ident) => {
            if let Some(v) = key.$field.filter(|v| *v > 0) {
                result.$field = v;
            }
        };
    }
    positive!(rpm);
    positive!(tpm);
    positive!(rph);
    positive!(rpd);
    positive!(concurrency);
    positive!(queue_timeout_ms);
    positive!(token_quota);
    if key.limit_micros > 0 {
        result.limit_micros = key.limit_micros;
    }
    if key.limit_tokens > 0 {
        result.limit_tokens = key.limit_tokens;
    }
    if !key.period.is_empty() {
        result.period.clone_from(&key.period);
    }
    if key.alert_pct > 0 {
        result.alert_pct = key.alert_pct;
    }
    if key.hard_cutoff {
        result.hard_cutoff = true;
    }
    result
}

/// Shared immutable plan source adapter.
pub type SharedPlanSource = Arc<dyn PlanSource>;

#[cfg(test)]
mod tests {
    use super::*;
    struct Plans(Plan);
    impl PlanSource for Plans {
        fn get_plan(&self, id: &str) -> Option<Plan> {
            (id == self.0.id).then(|| self.0.clone())
        }
    }
    #[test]
    fn key_overrides_plan_and_unset_columns_preserve_plan() {
        let source = Plans(Plan {
            id: "pro".into(),
            rpm: 10,
            limit_tokens: 5000,
            period: "monthly".into(),
            allowed_models: vec!["m".into()],
            ..Plan::default()
        });
        // go: internal/policy/policy_test.go::TestResolvePlanIDWhitespaceIsTrimmed
        let got = resolve(
            Some(&source),
            Some(&KeyOverrides {
                plan_id: Some(" pro ".into()),
                rpm: Some(20),
                ..KeyOverrides::default()
            }),
        );
        assert_eq!(
            (got.rpm, got.limit_tokens, got.period.as_str()),
            (20, 5000, "monthly")
        );
        assert_eq!(got.allowed_models, ["m"]);
    }
    #[test]
    fn missing_plan_and_nil_key_degrade_to_empty() {
        assert_eq!(resolve(None, None), EffectivePolicy::default());
        assert_eq!(
            resolve(None, Some(&KeyOverrides::default())),
            EffectivePolicy::default()
        );
    }
}
