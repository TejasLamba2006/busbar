//! Per-request cost on the Claude-shaped wire (Go `OpenAIUsage.StampCost`,
//! issue #2688). Pricing tables live above this crate, so the translator asks
//! an injected [`CostEstimator`] instead of linking them.

use busbar_core::Usage;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// Counts the pricing formula reads. `prompt_tokens` is cache-inclusive: the
/// cached and cache-creation subsets let the formula take them out of the input rate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PricingTokens {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    pub cache_creation_tokens: u64,
    pub reasoning_tokens: u64,
}

impl From<&Usage> for PricingTokens {
    fn from(usage: &Usage) -> Self {
        Self {
            prompt_tokens: usage.prompt_tokens,
            completion_tokens: usage.completion_tokens,
            cached_tokens: usage.cached_tokens,
            cache_creation_tokens: usage.cache_creation_tokens,
            reasoning_tokens: usage.reasoning_tokens,
        }
    }
}

/// A request's cost: the total and its input/output split.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CostBreakdown {
    pub total: f64,
    pub prompt_cost: f64,
    pub completion_cost: f64,
}

/// Prices a turn from the gateway's own tables; `None` when the model is unpriced.
pub trait CostEstimator: Send + Sync {
    fn estimate(
        &self,
        provider: &str,
        model: &str,
        tokens: &PricingTokens,
    ) -> Option<CostBreakdown>;
}

/// The `(provider, model)` pair the gateway prices a request with, plus the
/// estimator to price it. The default seed prices nothing, so the wire shape
/// is unchanged for callers that never seed one.
#[derive(Clone, Default)]
pub struct PricingSeed {
    pub provider: String,
    pub model: String,
    pub estimator: Option<Arc<dyn CostEstimator>>,
}

impl std::fmt::Debug for PricingSeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PricingSeed")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("priced", &self.estimator.is_some())
            .finish()
    }
}

impl PricingSeed {
    pub fn new(provider: &str, model: &str, estimator: Arc<dyn CostEstimator>) -> Self {
        Self {
            provider: provider.to_owned(),
            model: model.to_owned(),
            estimator: Some(estimator),
        }
    }

    /// Writes `cost` and `cost_details` onto a wire usage object. A model the
    /// tables do not price, or one priced at zero, leaves the object alone: an
    /// invented zero is worse than an absent field.
    pub fn stamp_wire_usage(&self, usage: &Usage, wire: &mut Value) {
        let Some(estimator) = self
            .estimator
            .as_ref()
            .filter(|_| !self.provider.is_empty() && !self.model.is_empty())
        else {
            return;
        };
        let Some(cost) = estimator
            .estimate(&self.provider, &self.model, &PricingTokens::from(usage))
            .filter(|cost| cost.total != 0.0)
        else {
            return;
        };
        let mut details = Map::new();
        for (key, value) in [
            ("upstream_inference_prompt_cost", cost.prompt_cost),
            ("upstream_inference_completions_cost", cost.completion_cost),
        ] {
            if value != 0.0 {
                details.insert(key.into(), json!(value));
            }
        }
        wire["cost"] = json!(cost.total);
        wire["cost_details"] = Value::Object(details);
    }
}
