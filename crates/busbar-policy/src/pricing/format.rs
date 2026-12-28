use serde::Serialize;

use super::{get_pricing_for_model, is_free_model};

/// OpenRouter-shaped price entry for `/v1/models`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OpenRouterPricing {
    pub prompt: String,
    pub completion: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub input_cache_read: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub input_cache_write: String,
    pub input: f64,
    pub output: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<f64>,
}

/// Convert a $/1M rate into a per-token decimal string (12 places, trailing zeros trimmed).
pub fn format_per_token_price(rate_per_1m: f64) -> String {
    if rate_per_1m == 0.0 {
        return "0".into();
    }
    let s = format!("{:.12}", rate_per_1m / 1_000_000.0);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() { "0".into() } else { s.into() }
}

/// Build the OpenRouter pricing block for a model; `None` when it is unpriced.
pub fn build_openrouter_pricing(provider: &str, model: &str) -> Option<OpenRouterPricing> {
    let clean = model.to_lowercase();
    let free = is_free_model(model) || clean.ends_with("-free") || clean.ends_with(":free");
    let mut res = OpenRouterPricing {
        prompt: "0".into(),
        completion: "0".into(),
        input_cache_read: String::new(),
        input_cache_write: String::new(),
        input: 0.0,
        output: 0.0,
        cached: None,
        cache_creation: None,
        reasoning: None,
    };
    if free {
        return Some(res);
    }
    let p = get_pricing_for_model(provider, model)?;
    res.prompt = format_per_token_price(p.input_per_1m);
    res.completion = format_per_token_price(p.output_per_1m);
    res.input = p.input_per_1m;
    res.output = p.output_per_1m;
    if p.cached_per_1m > 0.0 {
        res.input_cache_read = format_per_token_price(p.cached_per_1m);
        res.cached = Some(p.cached_per_1m);
    }
    if p.cache_creation_per_1m > 0.0 {
        res.input_cache_write = format_per_token_price(p.cache_creation_per_1m);
        res.cache_creation = Some(p.cache_creation_per_1m);
    }
    if p.reasoning_per_1m > 0.0 {
        res.reasoning = Some(p.reasoning_per_1m);
    }
    Some(res)
}
