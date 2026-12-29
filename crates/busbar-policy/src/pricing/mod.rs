//! Model price tables and cost computation, a port of upstream's
//! `open-sse/providers/pricing.js` (rates in $/1M tokens).

mod cost;
mod format;
mod manual;
mod tables;
mod user;

use std::collections::HashMap;
use std::sync::LazyLock;

use parking_lot::RwLock;

pub use cost::{
    CostBreakdown, TokenCounts, WireCostEstimator, calculate_cost, calculate_cost_breakdown,
    estimate_cost, estimate_cost_breakdown,
};
pub use format::{OpenRouterPricing, build_openrouter_pricing, format_per_token_price};
pub use manual::{ManualPricing, ManualRates, set_manual_pricing, set_provider_node_prefixes};
pub use user::{UserPricingOverrides, lookup_user_pricing, set_user_pricing_overrides};

/// Rates for a prompt longer than `threshold` tokens; zero rates fall back to the standard ones.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LongContextPricing {
    pub threshold: i64,
    pub input_per_1m: f64,
    pub output_per_1m: f64,
    pub cached_per_1m: f64,
    pub reasoning_per_1m: f64,
    pub cache_creation_per_1m: f64,
}

/// Per-million-token rates for a model, in dollars.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ModelPricing {
    pub input_per_1m: f64,
    pub output_per_1m: f64,
    pub cached_per_1m: f64,
    pub reasoning_per_1m: f64,
    pub cache_creation_per_1m: f64,
    pub long_context: Option<LongContextPricing>,
}

impl ModelPricing {
    /// What a free-namespace model costs.
    pub const ZERO: Self = Self {
        input_per_1m: 0.0,
        output_per_1m: 0.0,
        cached_per_1m: 0.0,
        reasoning_per_1m: 0.0,
        cache_creation_per_1m: 0.0,
        long_context: None,
    };
}

/// Model-id prefixes billed at zero; checked before the canonical table so the vendor-prefix
/// strip cannot turn `cline-free/x` into a priced `x`.
const FREE_MODEL_NAMESPACES: &[&str] = &["cline-free/"];

/// Model ids billed at zero that lack a `-free` suffix.
pub const KNOWN_FREE_MODELS: &[&str] = &["big-pickle"];

/// Hook installed by the provider catalog to expose models.dev-synced list prices.
pub type CatalogPricingLookup = Box<dyn Fn(&str, &str) -> Option<ModelPricing> + Send + Sync>;

static CATALOG_LOOKUP: RwLock<Option<CatalogPricingLookup>> = RwLock::new(None);

/// Install the synced provider-catalog lookup once at process startup.
pub fn install_catalog_pricing_lookup(lookup: CatalogPricingLookup) {
    set_catalog_pricing_lookup(Some(lookup));
}

/// Install (or clear with `None`) the synced-catalog price lookup.
pub fn set_catalog_pricing_lookup(lookup: Option<CatalogPricingLookup>) {
    *CATALOG_LOOKUP.write() = lookup;
}

static MODEL_PRICING: LazyLock<HashMap<&'static str, ModelPricing>> =
    LazyLock::new(|| tables::MODEL_PRICING.iter().copied().collect());

static PROVIDER_PRICING: LazyLock<HashMap<&'static str, HashMap<&'static str, ModelPricing>>> =
    LazyLock::new(|| {
        tables::PROVIDER_PRICING
            .iter()
            .map(|(provider, rows)| (*provider, rows.iter().copied().collect()))
            .collect()
    });

/// The built-in per-provider price rows: `(provider, model, rates)`.
pub fn provider_pricing_rows() -> impl Iterator<Item = (&'static str, &'static str, ModelPricing)> {
    tables::PROVIDER_PRICING.iter().flat_map(|(provider, rows)| {
        rows.iter()
            .map(move |(model, price)| (*provider, *model, *price))
    })
}

/// Reports whether a model id sits in a free namespace or is a known zero-billed model.
pub fn is_free_model(model: &str) -> bool {
    let lower = model.to_lowercase();
    FREE_MODEL_NAMESPACES.iter().any(|ns| lower.starts_with(ns))
        || KNOWN_FREE_MODELS.contains(&lower.as_str())
}

/// Where a resolved price came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriceSource {
    /// The operator's own row (kv scope `pricing`).
    Manual,
    /// The synced models.dev catalog.
    Catalog,
    /// The built-in tables and the free namespaces.
    Hardcoded,
}

/// Resolve the rates for a model: the id as given, then with a catalog-only suffix
/// (`[1m]`, codex `-review`) stripped. `None` means nothing prices it (cost 0, never invented).
pub fn get_pricing_for_model(provider: &str, model: &str) -> Option<ModelPricing> {
    get_pricing_with_source(provider, model).map(|(price, _)| price)
}

/// Whether usage recorded at no cost only looks free, because nothing prices its model.
pub fn is_unpriced(provider: &str, model: &str, cost: f64, tokens: i64) -> bool {
    let free = [":free", "-free"].iter().any(|suffix| model.to_lowercase().ends_with(suffix));
    cost <= 0.0 && tokens > 0 && !free && get_pricing_for_model(provider, model).is_none()
}

/// [`get_pricing_for_model`] with the layer that decided the price.
pub fn get_pricing_with_source(provider: &str, model: &str) -> Option<(ModelPricing, PriceSource)> {
    if model.is_empty() {
        return None;
    }
    if let Some(p) = resolve_exact(provider, model) {
        return Some(p);
    }
    let stripped = strip_pricing_suffix(provider, model);
    if stripped != model && !stripped.is_empty() {
        return resolve_exact(provider, stripped);
    }
    None
}

/// Resolution without suffix substitution: a manual row over the built-in order (Busbar
/// `pricingRepo`), with the provider first canonicalised to its node id.
fn resolve_exact(provider: &str, model: &str) -> Option<(ModelPricing, PriceSource)> {
    manual::resolve(provider, model, |provider| resolve_table(provider, model))
}

/// The prices below the manual layer: operator overlay, provider table, synced catalog (never
/// for a free model), free namespace, canonical table (vendor prefix stripped first), then the
/// pattern table. Busbar asks the catalog before the provider table; the Go tests pin this order.
fn resolve_table(provider: &str, model: &str) -> Option<(ModelPricing, PriceSource)> {
    if let Some(p) = lookup_user_pricing(provider, model) {
        return Some((p, PriceSource::Hardcoded));
    }
    if let Some(p) = PROVIDER_PRICING
        .get(provider.to_lowercase().as_str())
        .and_then(|by_model| by_model.get(model))
    {
        return Some((*p, PriceSource::Hardcoded));
    }
    let free = is_free_model(model);
    if !free
        && let Some(p) = CATALOG_LOOKUP
            .read()
            .as_ref()
            .and_then(|f| f(provider, model))
    {
        return Some((p, PriceSource::Catalog));
    }
    if free {
        return Some((ModelPricing::ZERO, PriceSource::Hardcoded));
    }

    let base = model.rsplit_once('/').map_or(model, |(_, tail)| tail);
    if let Some(p) = MODEL_PRICING.get(base).or_else(|| MODEL_PRICING.get(model)) {
        return Some((*p, PriceSource::Hardcoded));
    }
    tables::PATTERN_PRICING
        .iter()
        .find(|(pattern, _)| {
            match_pricing_pattern(pattern, base) || match_pricing_pattern(pattern, model)
        })
        .map(|(_, p)| (*p, PriceSource::Hardcoded))
}

/// Remove a catalog-only suffix so the static table can price the underlying model: a trailing
/// `[1m]` always; on `codex`/`cx` also `-review` (not `codex-auto-review`, not ids containing `/`).
/// `-free`/`:free` are never stripped. Returns the input when nothing applies.
fn strip_pricing_suffix<'a>(provider: &str, model: &'a str) -> &'a str {
    fn strip_ext(id: &str) -> &str {
        let n = id.len();
        if n >= 4 && id.as_bytes()[n - 4..].eq_ignore_ascii_case(b"[1m]") {
            // The four trailing bytes are ASCII, so `n - 4` is a char boundary.
            id[..n - 4].trim()
        } else {
            id
        }
    }
    let base = strip_ext(model.trim());
    if !provider.eq_ignore_ascii_case("codex") && !provider.eq_ignore_ascii_case("cx") {
        return base;
    }
    if base.contains('/') || base == "codex-auto-review" {
        return base;
    }
    strip_ext(base.strip_suffix("-review").unwrap_or(base))
}

/// Glob match where `*` is any run of characters (including `/`), the whole string must match,
/// and comparison is ASCII-case-insensitive. Walks segments in place; never allocates.
pub fn match_pricing_pattern(pattern: &str, model: &str) -> bool {
    let pattern = pattern.as_bytes();
    let mut model = model.as_bytes();
    let Some(star) = pattern.iter().position(|&b| b == b'*') else {
        return pattern.eq_ignore_ascii_case(model);
    };
    if star > 0 {
        if model.len() < star || !model[..star].eq_ignore_ascii_case(&pattern[..star]) {
            return false;
        }
        model = &model[star..];
    }
    // Everything after the first star: middle segments must appear in order, the last is a suffix.
    let mut seg = &pattern[star..];
    while let Some(next) = seg[1..].iter().position(|&b| b == b'*') {
        let frag = &seg[1..=next];
        if !frag.is_empty() {
            let Some(idx) = index_fold(model, frag) else {
                return false;
            };
            model = &model[idx + frag.len()..];
        }
        seg = &seg[next + 1..];
    }
    let last = &seg[1..];
    model.len() >= last.len() && model[model.len() - last.len()..].eq_ignore_ascii_case(last)
}

fn index_fold(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod claude_5_6_tests {
    #[test]
    fn claude_5_6_has_a_price() {
        for (model, input, output) in [("claude-opus-5-6", 4.0, 20.0), ("claude-sonnet-5-6", 2.0, 10.0)] {
            let price = super::get_pricing_for_model("claude", model).expect(model);
            assert_eq!((price.input_per_1m, price.output_per_1m), (input, output), "{model}");
        }
    }
}
