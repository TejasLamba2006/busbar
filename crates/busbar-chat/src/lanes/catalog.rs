//! Provider catalog sync status wire representation.

use serde::Serialize;

/// Installs synced models.dev prices for model pricing and compression analytics.
pub fn install_pricing_lookup() {
    busbar_policy::pricing::install_catalog_pricing_lookup(Box::new(|provider, model| {
        let price = busbar_providers::catalog::get_catalog_pricing(provider, model)?;
        Some(busbar_policy::pricing::ModelPricing {
            input_per_1m: price.input.unwrap_or_default(),
            output_per_1m: price.output.unwrap_or_default(),
            cached_per_1m: price.cached.unwrap_or_default(),
            reasoning_per_1m: price.reasoning.unwrap_or_default(),
            cache_creation_per_1m: price.cache_creation.unwrap_or_default(),
            long_context: price.long_context.filter(|tier| tier.threshold > 0 && tier.input.is_some() && tier.output.is_some()).map(|tier| busbar_policy::pricing::LongContextPricing {
                threshold: i64::from(tier.threshold),
                input_per_1m: tier.input.unwrap_or_default(),
                output_per_1m: tier.output.unwrap_or_default(),
                cached_per_1m: tier.cached.unwrap_or_default(),
                reasoning_per_1m: tier.reasoning.unwrap_or_default(),
                cache_creation_per_1m: tier.cache_creation.unwrap_or_default(),
            }),
        })
    }));
}

/// Public sync status, matching the models.dev catalog endpoint.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogSyncStatus {
    pub running: bool,
    pub last_sync: String,
    pub last_error: String,
    pub etag: String,
    pub model_count: usize,
    pub url: &'static str,
    pub interval_ms: u64,
}

impl CatalogSyncStatus {
    /// Build status metadata using catalog constants from provider registry.
    pub fn empty() -> Self {
        Self {
            url: busbar_providers::catalog::MODELS_DEV_CATALOG_URL,
            interval_ms: busbar_providers::catalog::CATALOG_SYNC_INTERVAL_SECS * 1_000,
            ..Self::default()
        }
    }
}
