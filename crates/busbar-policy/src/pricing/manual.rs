//! Busbar's manual prices (`pricingRepo.js`): kv scope `pricing`, one row per provider key holding
//! `{model: rates}`. They sit above every other source and are merged field by field over the
//! price they replace; a merge that leaves no usable input and output rate is ignored.

use std::{collections::HashMap, sync::LazyLock};

use parking_lot::RwLock;
use serde_json::Value;

use super::{ModelPricing, PriceSource};

/// One stored row's rates; a field the row leaves out keeps the price underneath.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ManualRates {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cached: Option<f64>,
    pub reasoning: Option<f64>,
    pub cache_creation: Option<f64>,
}

impl ManualRates {
    /// Reads one `{input, output, cached, reasoning, cache_creation}` object. Only JSON numbers
    /// count as a rate; `cacheCreation` is the spelling Busbar's own normalizer prefers.
    pub fn from_json(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let rate = |key: &str| object.get(key).and_then(Value::as_f64);
        Some(Self {
            input: rate("input"),
            output: rate("output"),
            cached: rate("cached"),
            reasoning: rate("reasoning"),
            cache_creation: rate("cacheCreation").or_else(|| rate("cache_creation")),
        })
    }

    /// `{...base, ...self}` through Busbar's `normalizePricingRates`: input and output must both
    /// exist and be non-negative. A manual price has no long-context tier.
    fn over(&self, base: Option<ModelPricing>) -> Option<ModelPricing> {
        let input = self.input.or(base.map(|price| price.input_per_1m))?;
        let output = self.output.or(base.map(|price| price.output_per_1m))?;
        if input < 0.0 || output < 0.0 {
            return None;
        }
        let base = base.unwrap_or_default();
        Some(ModelPricing {
            input_per_1m: input,
            output_per_1m: output,
            cached_per_1m: self.cached.unwrap_or(base.cached_per_1m),
            reasoning_per_1m: self.reasoning.unwrap_or(base.reasoning_per_1m),
            cache_creation_per_1m: self.cache_creation.unwrap_or(base.cache_creation_per_1m),
            long_context: None,
        })
    }
}

/// Provider key to model id to rates, as stored.
pub type ManualPricing = HashMap<String, HashMap<String, ManualRates>>;

#[derive(Default)]
struct Manual {
    rows: ManualPricing,
    /// Provider node prefix to node id: a price keyed by either spelling reaches the node.
    nodes: HashMap<String, String>,
}

static MANUAL: LazyLock<RwLock<Manual>> = LazyLock::new(RwLock::default);

/// Replaces the stored prices wholesale; call after every write to kv scope `pricing`.
pub fn set_manual_pricing(rows: ManualPricing) {
    MANUAL.write().rows = rows;
}

/// Replaces the node prefix table (`prefix -> id`); call after every provider node write.
pub fn set_provider_node_prefixes(nodes: HashMap<String, String>) {
    MANUAL.write().nodes = nodes;
}

/// Prices `model` for `provider`: the provider is first canonicalised to its node id, the base
/// price comes from `base` under that id, and a manual row (keyed by the given provider, then by
/// the node id) is laid over it. `None` from `base` with an incomplete row stays `None`.
pub(super) fn resolve(
    provider: &str,
    model: &str,
    base: impl FnOnce(&str) -> Option<(ModelPricing, PriceSource)>,
) -> Option<(ModelPricing, PriceSource)> {
    let manual = MANUAL.read();
    let canonical = manual.nodes.get(provider).map_or(provider, String::as_str);
    let row = manual
        .rows
        .get(provider)
        .and_then(|models| models.get(model))
        .or_else(|| {
            manual
                .rows
                .get(canonical)
                .and_then(|models| models.get(model))
        });
    let base = base(canonical);
    match row.and_then(|rates| rates.over(base.map(|(price, _)| price))) {
        Some(price) => Some((price, PriceSource::Manual)),
        None => base,
    }
}
