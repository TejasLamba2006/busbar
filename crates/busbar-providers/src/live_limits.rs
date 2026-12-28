use std::collections::BTreeMap;
use std::sync::{LazyLock, RwLock};

type ProviderModelLimits = BTreeMap<String, (u32, u32)>;
type LiveLimits = BTreeMap<String, ProviderModelLimits>;

static LIVE_LIMITS: LazyLock<RwLock<LiveLimits>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));

/// Replaces one provider's feed-derived model token limits; empty input clears provider rows.
pub fn register_live_provider_token_limits(provider: &str, limits: BTreeMap<String, (u32, u32)>) {
    let Ok(mut rows) = LIVE_LIMITS.write() else {
        return;
    };
    let provider = provider.to_ascii_lowercase();
    rows.remove(&provider);
    if !limits.is_empty() {
        rows.insert(
            provider,
            limits
                .into_iter()
                .map(|(model, limits)| (model.to_ascii_lowercase(), limits))
                .collect(),
        );
    }
}

/// Clears every provider's live token limit rows.
pub fn clear_live_provider_token_limits() {
    if let Ok(mut rows) = LIVE_LIMITS.write() {
        rows.clear();
    }
}

/// Looks up a live declaration by provider and canonical or bare model spelling.
pub fn lookup_live_provider_token_limits(
    provider: &str,
    model: &str,
    bare: &str,
) -> Option<(u32, u32)> {
    let rows = LIVE_LIMITS.read().ok()?;
    let provider = rows.get(&provider.to_ascii_lowercase())?;
    provider
        .get(&model.to_ascii_lowercase())
        .or_else(|| provider.get(&bare.to_ascii_lowercase()))
        .copied()
}
