//! Provider catalog sync data normalization and merge logic.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Catalog sync endpoint.
pub const MODELS_DEV_CATALOG_URL: &str = "https://models.dev/api.json";
/// Refresh interval in seconds.
pub const CATALOG_SYNC_INTERVAL_SECS: u64 = 86_400;

/// Synced input modalities for one provider/model.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SyncedModelModalities {
    pub vision: bool,
    pub pdf: bool,
    pub audio_input: bool,
    pub video_input: bool,
}
/// Synced token limits.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncedModelLimits {
    #[serde(default, skip_serializing_if = "is_zero")]
    pub context_window: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub max_output: u32,
}
fn is_zero(v: &u32) -> bool {
    *v == 0
}

fn deserialize_synced_at<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum SyncedAt {
        Text(String),
        Millis(i64),
    }
    match Option::<SyncedAt>::deserialize(deserializer)? {
        None => Ok(String::new()),
        Some(SyncedAt::Text(text)) => Ok(text),
        Some(SyncedAt::Millis(millis)) => {
            let timestamp = chrono::DateTime::from_timestamp_millis(millis)
                .ok_or_else(|| serde::de::Error::custom("syncedAt is out of range"))?;
            Ok(timestamp.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        }
    }
}
/// One synced long-context price tier.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncedLongContextPricing {
    pub threshold: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation: Option<f64>,
}
/// Synced per-model prices; `Some(0.0)` preserves explicit free price.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncedModelPricing {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_context: Option<SyncedLongContextPricing>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncedCatalog {
    #[serde(rename = "v", default, skip_serializing_if = "is_zero_i32")]
    pub version: i32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub etag: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_synced_at"
    )]
    pub synced_at: String,
    #[serde(default)]
    pub models: BTreeMap<String, SyncedModelModalities>,
    #[serde(default)]
    pub providers: BTreeMap<String, BTreeMap<String, SyncedModelLimits>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub prices: BTreeMap<String, SyncedModelPricing>,
}

static CATALOG: std::sync::RwLock<Option<SyncedCatalog>> = std::sync::RwLock::new(None);

/// Replace the in-process snapshot after a successful sync or boot load.
pub fn set_synced_catalog(catalog: SyncedCatalog) {
    if let Ok(mut current) = CATALOG.write() {
        *current = Some(catalog);
    }
}

/// Resolve one price from the current synced catalog.
pub fn get_catalog_pricing(provider: &str, model: &str) -> Option<SyncedModelPricing> {
    CATALOG.read().ok()?.as_ref()?.price(provider, model).cloned()
}

/// Synced input modalities of a model, if the catalog knows it.
pub fn get_catalog_modalities(provider: &str, model: &str) -> Option<SyncedModelModalities> {
    CATALOG.read().ok()?.as_ref()?.modalities(provider, model).copied()
}

/// Resolve provider-scoped context and output limits from the current catalog.
pub fn get_catalog_limits(provider: &str, model: &str) -> Option<SyncedModelLimits> {
    if model.is_empty() {
        return None;
    }
    let full = model.to_ascii_lowercase().split(':').next()?.to_owned();
    let base = catalog_base_id(model);
    let mut candidates = vec![base.clone()];
    if full != base {
        candidates.push(full.clone());
    }
    if let Some((_, tail)) = full.split_once('/')
        && tail != base
    {
        candidates.push(tail.to_owned());
    }

    let catalog = CATALOG.read().ok()?;
    let catalog = catalog.as_ref()?;
    let keys = catalog_provider_keys(provider);
    keys.iter()
        .flat_map(|key| {
            catalog.providers.get(key).into_iter().flat_map(|models| {
                candidates.iter().filter_map(move |candidate| models.get(candidate))
            })
        })
        .copied().next()
}


impl SyncedCatalog {
    /// Looks up a synced model price by provider and model, including catalog suffix aliases.
    pub fn price(&self, provider: &str, model: &str) -> Option<&SyncedModelPricing> {
        if model.is_empty() {
            return None;
        }
        let base = catalog_base_id(model);
        let full = model.to_ascii_lowercase().split(':').next().unwrap_or_default().to_owned();
        let mut candidates = vec![base.clone()];
        if full != base {
            candidates.push(full.clone());
        }
        if let Some((_, tail)) = full.split_once('/')
            && tail != base
        {
            candidates.push(tail.to_owned());
        }
        let keys = catalog_provider_keys(provider);
        let price = keys
            .iter()
            .flat_map(|key| candidates.iter().map(move |candidate| format!("{key}:{candidate}")))
            .find_map(|key| self.prices.get(&key))
            .or_else(|| candidates.iter().find_map(|candidate| self.prices.get(candidate)))?;
        Some(price)
    }

    /// Looks up provider-scoped modalities, then legacy bare model keys.
    pub fn modalities(&self, provider: &str, model: &str) -> Option<&SyncedModelModalities> {
        if model.is_empty() {
            return None;
        }
        let base = catalog_base_id(model);
        for key in catalog_provider_keys(provider) {
            if let Some(modalities) = self.models.get(&format!("{key}:{base}")) {
                return Some(modalities);
            }
        }
        self.models.get(&base)
    }
}
fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}

/// Lowercases model id and strips provider namespace and `:` suffix.
pub fn catalog_base_id(model: &str) -> String {
    model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .split(':')
        .next()
        .unwrap_or_default()
        .to_lowercase()
}
/// Provider spellings checked for provider-specific catalog rows.
pub fn catalog_provider_keys(provider: &str) -> Vec<String> {
    let id = provider.to_ascii_lowercase();
    let canonical = crate::registry::resolve_alias(&id);
    let mapped = match id.as_str() {
        "claude" => "anthropic",
        "gemini" => "google",
        "glm" => "zai",
        "glm-cn" => "zhipuai",
        "zcode" => "zai-coding-plan",
        "qwen" => "alibaba",
        "qwen-cn" => "alibaba-cn",
        "cloudflare-ai" => "cloudflare-workers-ai",
        "codex" => "openai",
        "kilo-gateway" => "kilo",
        "together" => "togetherai",
        "github" => "github-copilot",
        "opencode-acp" => "opencode",
        _ => id.as_str(),
    };
    let mut keys = vec![id.clone()];
    if canonical != id {
        keys.push(canonical.to_owned());
    }
    if mapped != id {
        keys.push(mapped.to_owned());
    }
    if id == "anthropic" {
        keys.push("claude".into());
    }
    if id == "google" {
        keys.push("gemini".into());
    }
    for (alias, target) in crate::registry::aliases() {
        if target == canonical && !keys.iter().any(|key| key == alias) {
            keys.push(alias.to_owned());
        }
    }
    keys.sort();
    keys.dedup();
    keys
}

/// Models.dev input model shape used by the pure catalog merger.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct CatalogModelInput {
    #[serde(default)]
    pub modalities: CatalogModalitiesInput,
    pub limit: Option<CatalogLimitInput>,
    pub cost: Option<CatalogCostInput>,
}
/// Models.dev declared input modality names.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct CatalogModalitiesInput {
    #[serde(default)]
    pub input: Vec<String>,
}
/// Models.dev context and output limit declaration.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
pub struct CatalogLimitInput {
    #[serde(default)]
    pub context: u32,
    #[serde(default)]
    pub output: u32,
}
/// One models.dev context pricing tier.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct CatalogTierInput {
    #[serde(default)]
    pub input: Option<f64>,
    #[serde(default)]
    pub output: Option<f64>,
    #[serde(default)]
    pub cache_read: Option<f64>,
    #[serde(default)]
    pub cache_write: Option<f64>,
    #[serde(default)]
    pub reasoning: Option<f64>,
    #[serde(default)]
    pub tier: CatalogTier,
}
/// Models.dev pricing tier selector.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct CatalogTier {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub size: u32,
}
/// Models.dev price declaration.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct CatalogCostInput {
    #[serde(default)]
    pub input: Option<f64>,
    #[serde(default)]
    pub output: Option<f64>,
    #[serde(default)]
    pub cache_read: Option<f64>,
    #[serde(default)]
    pub cache_write: Option<f64>,
    #[serde(default)]
    pub reasoning: Option<f64>,
    #[serde(default)]
    pub tiers: Vec<CatalogTierInput>,
}
/// Raw upstream provider/model catalog.
pub type RawCatalog = BTreeMap<String, BTreeMap<String, CatalogModelInput>>;

pub fn merge_catalog(raw: &RawCatalog, synced_at: String, etag: String) -> SyncedCatalog {
    let mut output = SyncedCatalog {
        synced_at,
        etag,
        ..SyncedCatalog::default()
    };
    for (provider, models) in raw {
        let mut seen = BTreeSet::new();
        for (model, data) in models {
            let base = catalog_base_id(model);
            let is_first = seen.insert(base.clone());
            let mut modalities = SyncedModelModalities::default();
            for input in &data.modalities.input {
                match input.as_str() {
                    "image" => modalities.vision = true,
                    "pdf" => modalities.pdf = true,
                    "audio" => modalities.audio_input = true,
                    "video" => modalities.video_input = true,
                    _ => {}
                }
            }
            if is_first && modalities != SyncedModelModalities::default() {
                for key in catalog_provider_keys(provider) {
                    output.models.insert(format!("{key}:{base}"), modalities);
                }
            }
            if is_first {
                if let Some(limits) = data.limit.filter(|l| l.context > 0 || l.output > 0) {
                    output
                        .providers
                        .entry(provider.clone())
                        .or_default()
                        .insert(
                            base.clone(),
                            SyncedModelLimits {
                                context_window: limits.context,
                                max_output: limits.output,
                            },
                        );
                }
                if let Some(cost) = data
                    .cost
                    .as_ref()
                    .filter(|c| c.input.is_some() && c.output.is_some())
                {
                    let long_context = cost
                        .tiers
                        .iter()
                        .find(|t| {
                            t.tier.kind == "context"
                                && t.tier.size > 0
                                && t.input.is_some()
                                && t.output.is_some()
                        })
                        .map(|t| SyncedLongContextPricing {
                            threshold: t.tier.size,
                            input: t.input,
                            output: t.output,
                            cached: t.cache_read,
                            reasoning: t.reasoning,
                            cache_creation: t.cache_write,
                        });
                    let price = SyncedModelPricing {
                        input: cost.input,
                        output: cost.output,
                        cached: cost.cache_read,
                        reasoning: cost.reasoning,
                        cache_creation: cost.cache_write,
                        long_context,
                    };
                    for key in catalog_provider_keys(provider) {
                        output.prices.insert(format!("{key}:{base}"), price.clone());
                    }
                }
            }
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_merge_qualifies_modalities_and_limits() {
        let raw: RawCatalog = serde_json::from_str(r#"{"anthropic":{"claude-4:8192":{"modalities":{"input":["image","pdf"]},"limit":{"context":200000,"output":64000}},"claude-4:zz":{"modalities":{"input":["audio"]}}}}"#).expect("valid fixture");
        let cat = merge_catalog(&raw, "2026-12-19T00:00:00Z".into(), "e".into());
        assert_eq!(
            cat.models["anthropic:claude-4"],
            SyncedModelModalities {
                vision: true,
                pdf: true,
                audio_input: false,
                video_input: false
            }
        );
        assert_eq!(
            cat.models["claude:claude-4"],
            cat.models["anthropic:claude-4"]
        );
        assert_eq!(
            cat.providers["anthropic"]["claude-4"].context_window,
            200000
        );
    }
    #[test]
    fn model_key_strips_vendor_and_suffix() {
        assert_eq!(catalog_base_id("moonshotai/Kimi-K2.5:free"), "kimi-k2.5");
    }
}
