use super::{ModelPricing, get_pricing_for_model};

/// What the cost formula reads. `prompt_tokens` is cache-INCLUSIVE: cached and cache-creation
/// tokens are subsets of it, taken out before the input rate applies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenCounts {
    pub prompt_tokens: i64,
    /// Includes `reasoning_tokens`.
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cache_creation_tokens: i64,
    /// Subset of `cache_creation_tokens` written with the 1-hour ttl (2x input vs 1.25x).
    pub cache_creation_1h_tokens: i64,
    pub reasoning_tokens: i64,
}

/// A request's cost split into the input side and the output side.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CostBreakdown {
    pub prompt_cost: f64,
    pub completion_cost: f64,
}

/// Pick the long-context tier when the prompt exceeds its (exclusive) threshold; tier rates left
/// at zero inherit the standard ones, like upstream's `{ ...pricing, ...longContext }` merge.
fn effective_pricing(tokens: &TokenCounts, p: &ModelPricing) -> ModelPricing {
    let Some(lc) = p
        .long_context
        .filter(|lc| lc.threshold > 0 && tokens.prompt_tokens > lc.threshold)
    else {
        return *p;
    };
    let pick = |tier: f64, base: f64| {
        if tier != 0.0 {
            tier
        } else if base > 0.0 {
            base
        } else {
            0.0
        }
    };
    ModelPricing {
        input_per_1m: lc.input_per_1m,
        output_per_1m: lc.output_per_1m,
        cached_per_1m: pick(lc.cached_per_1m, p.cached_per_1m),
        reasoning_per_1m: pick(lc.reasoning_per_1m, p.reasoning_per_1m),
        cache_creation_per_1m: pick(lc.cache_creation_per_1m, p.cache_creation_per_1m),
        long_context: p.long_context,
    }
}

/// Port of upstream `calculateCostFromTokens`. Zero rates fall back (cached to input, reasoning
/// to output, cache creation to input). Returns the two sides and the ledger total, which
/// accumulates in the historical term order so it stays bit-identical.
pub fn calculate_cost_breakdown(tokens: &TokenCounts, p: &ModelPricing) -> (CostBreakdown, f64) {
    const M: f64 = 1_000_000.0;
    let p = effective_pricing(tokens, p);
    let non_cached_input =
        (tokens.prompt_tokens - tokens.cached_tokens - tokens.cache_creation_tokens).max(0);

    let input_term = non_cached_input as f64 / M * p.input_per_1m;
    let mut cached_term = 0.0;
    if tokens.cached_tokens > 0 {
        let rate = if p.cached_per_1m == 0.0 {
            p.input_per_1m
        } else {
            p.cached_per_1m
        };
        cached_term = tokens.cached_tokens as f64 / M * rate;
    }
    // Reasoning is a slice of completion, priced at its own rate and never twice.
    let reasoning = tokens.reasoning_tokens.min(tokens.completion_tokens).max(0);
    let output_term = (tokens.completion_tokens - reasoning) as f64 / M * p.output_per_1m;
    let mut reasoning_term = 0.0;
    if reasoning > 0 {
        let rate = if p.reasoning_per_1m == 0.0 {
            p.output_per_1m
        } else {
            p.reasoning_per_1m
        };
        reasoning_term = reasoning as f64 / M * rate;
    }
    let (mut write_1h_term, mut write_rest_term) = (0.0, 0.0);
    if tokens.cache_creation_tokens > 0 {
        let rate = if p.cache_creation_per_1m == 0.0 {
            p.input_per_1m
        } else {
            p.cache_creation_per_1m
        };
        let hourly = tokens
            .cache_creation_1h_tokens
            .min(tokens.cache_creation_tokens);
        if hourly > 0 {
            // 2x input over 1.25x input is exactly 1.6x the 5-minute rate.
            write_1h_term = hourly as f64 / M * rate * 8.0 / 5.0;
        }
        write_rest_term = (tokens.cache_creation_tokens - hourly) as f64 / M * rate;
    }

    let mut total = input_term;
    total += cached_term;
    total += output_term;
    total += reasoning_term;
    total += write_1h_term;
    total += write_rest_term;
    (
        CostBreakdown {
            prompt_cost: input_term + cached_term + write_1h_term + write_rest_term,
            completion_cost: output_term + reasoning_term,
        },
        total,
    )
}

/// Total cost of a request at the given rates.
pub fn calculate_cost(tokens: &TokenCounts, p: &ModelPricing) -> f64 {
    calculate_cost_breakdown(tokens, p).1
}

/// Resolve rates and price a request with the input/output split; `None` when the model is
/// unpriced so callers omit cost fields rather than invent a rate.
pub fn estimate_cost_breakdown(
    provider: &str,
    model: &str,
    tokens: &TokenCounts,
) -> Option<(CostBreakdown, f64)> {
    get_pricing_for_model(provider, model).map(|p| calculate_cost_breakdown(tokens, &p))
}

/// Resolve rates and price a request; an unpriced model costs 0.
pub fn estimate_cost(provider: &str, model: &str, tokens: &TokenCounts) -> f64 {
    get_pricing_for_model(provider, model).map_or(0.0, |p| calculate_cost(tokens, &p))
}

/// Prices Claude-wire usage from this crate's tables (operator overrides first), so the
/// translator stamps the same cost the usage ledger records.
#[derive(Debug, Clone, Copy, Default)]
pub struct WireCostEstimator;

impl busbar_translator::claude::CostEstimator for WireCostEstimator {
    fn estimate(
        &self,
        provider: &str,
        model: &str,
        tokens: &busbar_translator::claude::PricingTokens,
    ) -> Option<busbar_translator::claude::CostBreakdown> {
        let signed = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        let counts = TokenCounts {
            prompt_tokens: signed(tokens.prompt_tokens),
            completion_tokens: signed(tokens.completion_tokens),
            cached_tokens: signed(tokens.cached_tokens),
            cache_creation_tokens: signed(tokens.cache_creation_tokens),
            cache_creation_1h_tokens: 0,
            reasoning_tokens: signed(tokens.reasoning_tokens),
        };
        estimate_cost_breakdown(provider, model, &counts).map(|(split, total)| {
            busbar_translator::claude::CostBreakdown {
                total,
                prompt_cost: split.prompt_cost,
                completion_cost: split.completion_cost,
            }
        })
    }
}
