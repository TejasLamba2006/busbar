use std::collections::HashMap;

use parking_lot::RwLock;

use super::ModelPricing;

/// Operator price layer: provider to model to per-million-token rates.
pub type UserPricingOverrides = HashMap<String, HashMap<String, ModelPricing>>;

static OVERLAY: RwLock<Option<UserPricingOverrides>> = RwLock::new(None);

/// Replace the overlay wholesale. Keys are lowercased/trimmed and all-zero rows dropped
/// (an all-zero override is not a price).
pub fn set_user_pricing_overrides(overrides: UserPricingOverrides) {
    let norm: UserPricingOverrides = overrides
        .into_iter()
        .filter_map(|(provider, models)| {
            let provider = provider.trim().to_lowercase();
            let row: HashMap<String, ModelPricing> = models
                .into_iter()
                .filter_map(|(model, rates)| {
                    let model = model.trim().to_lowercase();
                    (!model.is_empty() && rates != ModelPricing::ZERO).then_some((model, rates))
                })
                .collect();
            (!provider.is_empty() && !row.is_empty()).then_some((provider, row))
        })
        .collect();
    *OVERLAY.write() = Some(norm);
}

/// Resolve an operator price. Falls back to the provider without a `-cn` suffix, and to the
/// model with dots folded to hyphens or its path tail.
pub fn lookup_user_pricing(provider: &str, model: &str) -> Option<ModelPricing> {
    if provider.is_empty() || model.is_empty() {
        return None;
    }
    let guard = OVERLAY.read();
    let overlay = guard.as_ref().filter(|o| !o.is_empty())?;
    let lower_provider = provider.to_lowercase();
    let row = overlay.get(&lower_provider).or_else(|| {
        overlay.get(
            lower_provider
                .strip_suffix("-cn")
                .unwrap_or(&lower_provider),
        )
    })?;
    let lower = model.to_lowercase();
    let dashed = lower.replace('.', "-");
    let tail = lower.rsplit_once('/').map_or(lower.as_str(), |(_, t)| t);
    [lower.as_str(), dashed.as_str(), tail]
        .into_iter()
        .filter(|k| !k.is_empty())
        .find_map(|k| row.get(k).copied())
}
