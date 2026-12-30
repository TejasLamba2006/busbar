//! Live model-catalogue endpoints (`providers_models.go`).

/// OpenAI-compatible `/v1/models` endpoint of providers whose catalogue is
/// fetched live for the dashboard's model import. Sorted by provider id.
const MODELS_LIST_URL: &[(&str, &str)] = &[
    ("agnes", "https://apihub.agnes-ai.com/v1/models"),
    ("atlara", "https://api.atlara.ai/v1/models"),
    ("atria", "https://api.atria-asi.ai/v1/models"),
    ("bai", "https://api.b.ai/v1/models"),
    ("chutes", "https://llm.chutes.ai/v1/models"),
    (
        "commandcode",
        "https://api.commandcode.ai/provider/v1/models",
    ),
    (
        "commandcode-goat",
        "https://api.commandcode.ai/provider/v1/models",
    ),
    ("cmc-goat", "https://api.commandcode.ai/provider/v1/models"),
    ("agentastic", crate::agentastic::MODELS_URL),
    ("dahl", "https://inference.dahl.global/v1/models"),
    ("directionally-local", "https://api.dl.new/v1/models"),
    ("free-pi", "https://api.freepi.ai/client-version"),
    ("hcnsec", "https://api.hcnsec.cn/v1/models"),
    ("helbi", "https://api.helbi.id/v1/models"),
    ("muse", "https://api.meta.ai/v1/models"),
    ("nodecode", "https://api.nodecode.ai/v1/models"),
    ("nous", "https://inference-api.nousresearch.com/v1/models"),
    ("nvidia", "https://integrate.api.nvidia.com/v1/models"),
    ("ollama", "https://ollama.com/api/tags"),
    ("orcarouter", "https://api.orcarouter.ai/v1/models"),
    ("openrouter", "https://openrouter.ai/api/v1/models"),
    ("sumopod", "https://ai.sumopod.com/v1/models"),
    ("tokenharbor", "https://tokenharbor.ai/v1/models"),
    ("totu-ai", "https://totu-ai.com/v1/models"),
    (
        "vercel-ai-gateway",
        "https://ai-gateway.vercel.sh/v1/models",
    ),
    ("wellflow", "https://api.wellflow.dev/v1/models"),
];

/// Live catalogue endpoint for a provider, or `""` when it has none.
pub fn models_list_url(provider: &str) -> &'static str {
    let key = provider.to_lowercase();
    MODELS_LIST_URL
        .iter()
        .find(|(id, _)| *id == key)
        .map_or("", |(_, url)| url)
}

/// Extra headers a live-catalogue endpoint needs beyond the bearer token.
pub fn models_list_headers(provider: &str) -> &'static [(&'static str, &'static str)] {
    match provider.to_lowercase().as_str() {
        "muse" => &[
            ("x-api-version", "1.0.0"),
            ("Content-Type", "application/json"),
        ],
        "free-pi" => &[("User-Agent", crate::free_pi::USER_AGENT)],
        _ => &[],
    }
}
