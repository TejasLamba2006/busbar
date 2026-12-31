//! Which connections the quota tracker lists (Go `connections.go` allowlists).

use busbar_db::repo::ProviderConnection;
use serde_json::Value;

/// Mirrors upstream `USAGE_SUPPORTED_PROVIDERS`; the order doubles as the list sort order.
pub(crate) const USAGE_SUPPORTED_PROVIDERS: &[&str] = &[
    "agy-acp",
    "antigravity",
    "autoclaw",
    "claude",
    "clinepass",
    "cloudflare-ai",
    "codebuddy-cn",
    "codebuddy-intl",
    "codex",
    "commandcode",
    "commandcode-go",
    "commandcode-goat",
    "deeprelay",
    "deepseek",
    "gemini-cli",
    "gemini-web",
    "github",
    "glm",
    "glm-cn",
    "grok-cli",
    "groq",
    "jarvislabs",
    "kimi",
    "kiro",
    "minimax",
    "minimax-cn",
    "minimax-code",
    "minimax-code-global",
    "ollama",
    "opendesign",
    "free-pi",
    "freebuff",
    "opencode-acp",
    "opencode-go",
    "opencode-zen",
    "openrouter",
    "qoder",
    "qoder-cn",
    "qoder-team",
    "synthetic",
    "trae",
    "vercel-ai-gateway",
    "xiaomi-mimo",
    "zed",
    "zcode",
];

/// Mirrors upstream `USAGE_APIKEY_PROVIDERS`: providers whose API key reads the quota endpoint.
pub(crate) const USAGE_APIKEY_PROVIDERS: &[&str] = &[
    "clinepass",
    "cloudflare-ai",
    "codebuddy-cn",
    "codebuddy-intl",
    "commandcode",
    "commandcode-go",
    "commandcode-goat",
    "deeprelay",
    "deepseek",
    "gemini-web",
    "glm",
    "glm-cn",
    "groq",
    "jarvislabs",
    "kimi",
    "kiro",
    "minimax",
    "minimax-cn",
    "ollama",
    "free-pi",
    "freebuff",
    "opencode-go",
    "opencode-zen",
    "opendesign",
    "openrouter",
    "qoder",
    "qoder-cn",
    "qoder-team",
    "synthetic",
    "vercel-ai-gateway",
    "xiaomi-mimo",
];

pub(crate) fn usage_provider_rank(provider: &str) -> usize {
    USAGE_SUPPORTED_PROVIDERS
        .iter()
        .position(|p| *p == provider)
        .unwrap_or(USAGE_SUPPORTED_PROVIDERS.len())
}

/// Providers whose usage this build can actually read live (or through the
/// antigravity quota path). Listed providers without a handler stay out of the
/// Quota Tracker instead of rendering an empty card.
pub(crate) fn has_live_usage_handler(provider: &str) -> bool {
    let resolved = busbar_providers::registry::resolve_alias(provider);
    matches!(provider, "cline-pass" | "cp")
        || matches!(
            resolved,
            "antigravity"
                | "agy-acp"
                | "autoclaw"
                | "claude"
                | "clinepass"
                | "cloudflare-ai"
                | "codebuddy-intl"
                | "codex"
                | "commandcode"
                | "commandcode-go"
                | "commandcode-goat"
                | "cursor"
                | "deeprelay"
                | "deepseek"
                | "glm"
                | "glm-cn"
                | "grok-cli"
                | "groq"
                | "google-ai-plan"
                | "jarvislabs"
                | "kiro"
                | "minimax-code"
                | "minimax-code-global"
                | "ollama"
                | "opendesign"
                | "free-pi"
                | "freebuff"
                | "opencode-zen"
                | "openrouter"
                | "qoder"
                | "qoder-cn"
                | "qoder-team"
                | "synthetic"
                | "zed"
                | "zcode"
        )
}

/// Jarvislabs Token Factory, either as the catalog provider or as a custom
/// compatible node whose base URL points at the Token Factory API.
pub(crate) fn is_jarvislabs_connection(provider: &str, data: &Value) -> bool {
    if busbar_providers::registry::resolve_alias(provider) == "jarvislabs" {
        return true;
    }
    let base = data
        .get("baseUrl")
        .and_then(Value::as_str)
        .filter(|url| !url.trim().is_empty())
        .or_else(|| {
            data.pointer("/providerSpecificData/baseUrl")
                .and_then(Value::as_str)
        })
        .unwrap_or_default();
    url::Url::parse(base.trim())
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .is_some_and(|host| host.eq_ignore_ascii_case("models.jarvislabs.net"))
}

/// A connection that can feed the header-quota cache: preset declares header names or its own data does.
fn connection_has_quota_headers(connection: &ProviderConnection) -> bool {
    let preset = busbar_providers::registry::get(busbar_providers::registry::resolve_alias(
        &connection.provider,
    ));
    if preset.is_some_and(|config| config.quota_headers.enabled()) {
        return true;
    }
    serde_json::from_str::<Value>(&connection.data)
        .ok()
        .and_then(|data| {
            data.pointer("/providerSpecificData/quotaHeaders")
                .and_then(Value::as_object)
                .map(|names| !names.is_empty())
        })
        .unwrap_or(false)
}

pub(crate) fn is_usage_eligible_connection(connection: &ProviderConnection) -> bool {
    let canonical = busbar_providers::registry::resolve_alias(&connection.provider);
    let listed =
        |list: &[&str]| list.contains(&connection.provider.as_str()) || list.contains(&canonical);
    if listed(USAGE_SUPPORTED_PROVIDERS)
        && has_live_usage_handler(&connection.provider)
        && (connection.auth_type == "oauth"
            || connection.auth_type == "mcode-lease"
            || listed(USAGE_APIKEY_PROVIDERS))
    {
        return true;
    }
    if connection_has_quota_headers(connection) {
        return true;
    }
    serde_json::from_str::<Value>(&connection.data)
        .ok()
        .is_some_and(|data| is_jarvislabs_connection(&connection.provider, &data))
}
