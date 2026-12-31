//! Provider endpoint configuration, aliases, and display metadata.

mod alias_data;
mod busbar_data;
mod config;
mod known_data;
mod limits;
mod meta;
mod meta_data;
mod promo;

pub use config::{
    AuthScheme, ComputedHeaders, ExecutorKind, HeaderQuotaNames, HttpMethod, ProviderConfig,
    ProviderFormat, ThinkingFormat,
};
pub use meta::{
    AuthMode, AuthType, CATEGORY_ORDER, Category, CredentialForm, Fetcher, FetcherKind, Notice,
    ProviderMeta, Region, ServiceKind,
};
pub use limits::{FreeLimit, FreeLimits, free_limits};
pub use promo::{Promo, Tier};

use std::collections::BTreeMap;
use std::sync::LazyLock;

pub(crate) use busbar_data::{
    MODEL_FORMATS as BUSBAR_MODEL_FORMATS, MODEL_KINDS as BUSBAR_MODEL_KINDS,
    MODELS as BUSBAR_MODELS, UPSTREAM_IDS as BUSBAR_UPSTREAM_IDS,
};

/// Go-ported rows plus the rows generated from Busbar (`scripts/busbar_providers.mjs`), one sorted
/// table per lookup. The generator never emits an id or alias the Go tables already own.
fn merged<T: Copy>(go: &[T], busbar: &[T], key: impl Fn(&T) -> &str) -> Vec<T> {
    let mut all = [go, busbar].concat();
    all.sort_by(|a, b| key(a).cmp(key(b)));
    all
}

static KNOWN_PROVIDERS: LazyLock<Vec<(&'static str, ProviderConfig)>> =
    LazyLock::new(|| merged(known_data::KNOWN_PROVIDERS, busbar_data::PROVIDERS, |row| row.0));
static PROVIDER_ALIASES: LazyLock<Vec<(&'static str, &'static str)>> =
    LazyLock::new(|| merged(alias_data::PROVIDER_ALIASES, busbar_data::ALIASES, |row| row.0));
static REGISTRY_ALIASES: LazyLock<Vec<(&'static str, &'static str)>> = LazyLock::new(|| {
    merged(alias_data::REGISTRY_ALIASES, busbar_data::REGISTRY_ALIASES, |row| row.0)
});
static PROVIDER_META: LazyLock<Vec<ProviderMeta>> = LazyLock::new(|| {
    let mut all = merged(meta_data::PROVIDER_META, busbar_data::META, |row| row.id);
    for (id, offer) in promo::PROMOS {
        if let Ok(index) = all.binary_search_by_key(id, |meta| meta.id) {
            all[index].promo = Some(*offer);
        }
    }
    all
});

pub use known_data::{
    CODEX_CLI_USER_AGENT, CODEX_CLI_VERSION, CODEX_CLI_VERSION_HEADER, GROK_CLI_MINIMUM_VERSION,
    GROK_CLI_PAGER_USER_AGENT, GROK_CLI_USER_AGENT, GROK_CLI_VERSION,
};

pub fn node_platform_for(goos: &str) -> &str {
    if goos == "windows" { "win32" } else { goos }
}

pub fn cline_identity_headers(
    version: &str,
    platform: &str,
    platform_version: &str,
    extra: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::from([
        ("HTTP-Referer".into(), "https://cline.bot".into()),
        ("X-Title".into(), "Cline".into()),
        ("User-Agent".into(), format!("9Router/{version}")),
        ("X-PLATFORM".into(), platform.into()),
        ("X-PLATFORM-VERSION".into(), platform_version.into()),
        ("X-CLIENT-TYPE".into(), "9router".into()),
        ("X-CLIENT-VERSION".into(), version.into()),
        ("X-CORE-VERSION".into(), version.into()),
        ("X-IS-MULTIROOT".into(), "false".into()),
    ]);
    headers.extend(extra.clone());
    headers
}
/// Returns configuration for a canonical provider ID.
pub fn get(id: &str) -> Option<&'static ProviderConfig> {
    #[cfg(feature = "test-overrides")]
    if let Some(config) = thread_overrides::get(id) {
        return Some(config);
    }
    known(id)
}

fn known(id: &str) -> Option<&'static ProviderConfig> {
    KNOWN_PROVIDERS
        .binary_search_by_key(&id, |(name, _)| *name)
        .ok()
        .map(|index| &KNOWN_PROVIDERS[index].1)
}

#[cfg(feature = "test-overrides")]
pub use thread_overrides::{Endpoints, override_for_thread};

/// Test hook: a provider's lane URLs swapped for loopback ones on the calling thread (Go tests
/// mutate `providers.KnownProviders` the same way). Slots are a fixed static pool, so nothing is
/// leaked; each override uses one slot for the life of the process.
#[cfg(feature = "test-overrides")]
mod thread_overrides {
    use super::{AuthScheme, HttpMethod, ProviderConfig, known};
    use std::{
        cell::RefCell,
        collections::BTreeMap,
        sync::{
            OnceLock,
            atomic::{AtomicUsize, Ordering},
        },
    };

    pub struct Endpoints {
        pub search_url: Option<String>,
        pub fetch_url: Option<String>,
        pub fetch_method: Option<HttpMethod>,
        pub image_url: Option<String>,
        pub auth: Option<(&'static str, AuthScheme)>,
    }

    impl Endpoints {
        pub fn none() -> Self {
            Self { search_url: None, fetch_url: None, fetch_method: None, image_url: None, auth: None }
        }
    }

    struct Slot {
        image: OnceLock<String>,
        search: OnceLock<String>,
        fetch: OnceLock<String>,
        config: OnceLock<ProviderConfig>,
    }

    const POOL: usize = 16;
    static SLOTS: [Slot; POOL] = [const {
        Slot { image: OnceLock::new(), search: OnceLock::new(), fetch: OnceLock::new(), config: OnceLock::new() }
    }; POOL];
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    thread_local! {
        static ACTIVE: RefCell<BTreeMap<String, &'static ProviderConfig>> = const { RefCell::new(BTreeMap::new()) };
    }

    pub(super) fn get(id: &str) -> Option<&'static ProviderConfig> {
        ACTIVE.with(|active| active.borrow().get(id).copied())
    }

    pub struct OverrideGuard(String, Option<&'static ProviderConfig>);

    impl Drop for OverrideGuard {
        fn drop(&mut self) {
            ACTIVE.with(|active| match self.1 {
                Some(previous) => {
                    active.borrow_mut().insert(std::mem::take(&mut self.0), previous);
                }
                None => {
                    active.borrow_mut().remove(&self.0);
                }
            });
        }
    }

    /// Serves `id` with the given lane URLs on this thread until the guard drops.
    pub fn override_for_thread(id: &str, endpoints: Endpoints) -> OverrideGuard {
        let index = NEXT.fetch_add(1, Ordering::Relaxed);
        let slot = SLOTS.get(index).expect("test-overrides pool exhausted");
        let mut config = *known(id).expect("override of an unknown provider");
        if let Some(url) = endpoints.search_url {
            config.search_url = Some(slot.search.get_or_init(|| url).as_str());
        }
        if let Some(url) = endpoints.fetch_url {
            config.fetch_url = Some(slot.fetch.get_or_init(|| url).as_str());
        }
        if endpoints.fetch_method.is_some() {
            config.fetch_method = endpoints.fetch_method;
        }
        if let Some(url) = endpoints.image_url {
            config.image_url = Some(slot.image.get_or_init(|| url).as_str());
        }
        if let Some((header, scheme)) = endpoints.auth {
            config.auth_header = Some(header);
            config.auth_scheme = Some(scheme);
        }
        let config = slot.config.get_or_init(|| config);
        let previous = ACTIVE.with(|active| active.borrow_mut().insert(id.to_owned(), config));
        OverrideGuard(id.to_owned(), previous)
    }
}

/// Whether a provider keeps `cache_control` markers on its content blocks.
pub fn preserves_cache_control(provider: &str) -> bool {
    get(provider).is_some_and(|config| config.preserve_cache_control)
}

/// Reasoning dialect a provider expects ("" = the model's capability decides).
pub fn thinking_format_for(provider: &str) -> &'static str {
    get(provider)
        .and_then(|config| config.thinking_format)
        .map_or("", ThinkingFormat::as_str)
}

/// Iterates all canonical provider IDs and configurations in sorted order.
pub fn iter() -> impl ExactSizeIterator<Item = (&'static str, &'static ProviderConfig)> + Clone {
    KNOWN_PROVIDERS.iter().map(|(id, cfg)| (*id, cfg))
}

/// Resolves a model-prefix alias to canonical ID, or returns input unchanged.
pub fn resolve_alias(id: &str) -> &str {
    PROVIDER_ALIASES
        .binary_search_by_key(&id, |(alias, _)| *alias)
        .ok()
        .map(|index| PROVIDER_ALIASES[index].1)
        .unwrap_or(id)
}

/// Returns the provider's published model prefix, falling back to canonical ID.
pub fn provider_alias(id: &str) -> &str {
    REGISTRY_ALIASES
        .binary_search_by_key(&id, |(provider, _)| *provider)
        .ok()
        .map(|index| REGISTRY_ALIASES[index].1)
        .unwrap_or(id)
}

/// Iterates all short aliases and their canonical provider IDs in sorted order.
pub fn aliases() -> impl ExactSizeIterator<Item = (&'static str, &'static str)> + Clone {
    PROVIDER_ALIASES.iter().copied()
}

/// Iterates all provider display metadata in sorted order.
pub fn metadata() -> impl ExactSizeIterator<Item = &'static ProviderMeta> + Clone {
    PROVIDER_META.iter()
}

/// Looks up display metadata, resolving aliases case-insensitively.
pub fn get_metadata(id: &str) -> Option<&'static ProviderMeta> {
    let key = id.trim();
    let lower = key.to_ascii_lowercase();
    let canonical = resolve_alias(&lower);
    PROVIDER_META
        .binary_search_by_key(&key, |meta| meta.id)
        .ok()
        .map(|index| &PROVIDER_META[index])
        .or_else(|| {
            PROVIDER_META
                .binary_search_by_key(&canonical, |meta| meta.id)
                .ok()
                .map(|index| &PROVIDER_META[index])
        })
}

/// Returns the dashboard label for one normalized category.
pub fn category_label(category: Category) -> &'static str {
    match if category == Category::Free {
        Category::FreeTier
    } else {
        category
    } {
        Category::Custom => "Compatible Endpoints",
        Category::OAuth => "OAuth Providers",
        Category::FreeTier => "Free Tier Providers",
        Category::ApiKey => "API Key Providers",
        Category::WebCookie => "Web Cookie Providers",
        Category::Free => "Free Tier Providers",
    }
}
/// Returns chat-capable providers without user-supplied authentication.
pub const GITHUB_COPILOT_API_VERSION: &str = "2026-08-01";
pub const GITHUB_COPILOT_CLI_VERSION: &str = "1.0.104";

/// Returns an environment override only when safe to use in request headers.
pub fn github_copilot_cli_version_string() -> String {
    std::env::var("GITHUB_COPILOT_CLI_VERSION")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 32
                && value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        })
        .unwrap_or_else(|| GITHUB_COPILOT_CLI_VERSION.into())
}

/// Go `GitHubCopilotMachineID`: the CLI sends one stable UUID per install, so the value is the
/// operator's override or a random v4 minted once per process.
static GITHUB_COPILOT_MACHINE_ID: LazyLock<String> = LazyLock::new(|| {
    use std::hash::{BuildHasher, Hasher};
    if let Ok(value) = std::env::var("GITHUB_COPILOT_MACHINE_ID")
        && !value.trim().is_empty()
    {
        return value.trim().to_owned();
    }
    let mut bytes = [0u8; 16];
    for half in bytes.chunks_mut(8) {
        let random = std::collections::hash_map::RandomState::new().build_hasher().finish();
        half.copy_from_slice(&random.to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
});

pub fn github_copilot_machine_id() -> &'static str {
    &GITHUB_COPILOT_MACHINE_ID
}

pub fn github_copilot_chat_headers(accept: &str, initiator: &str) -> BTreeMap<String, String> {
    let version = github_copilot_cli_version_string();
    BTreeMap::from([
        (
            "copilot-integration-id".into(),
            "copilot-developer-cli".into(),
        ),
        ("editor-version".into(), format!("copilot/{version}")),
        ("user-agent".into(), format!("copilot/{version}")),
        ("openai-intent".into(), "conversation-agent".into()),
        ("x-interaction-type".into(), "conversation-user".into()),
        ("copilot-harness-id".into(), "copilot-sdk".into()),
        (
            "x-github-api-version".into(),
            GITHUB_COPILOT_API_VERSION.into(),
        ),
        (
            "x-client-machine-id".into(),
            github_copilot_machine_id().into(),
        ),
        (
            "X-Initiator".into(),
            if initiator.trim().is_empty() {
                "user"
            } else {
                initiator
            }
            .into(),
        ),
        (
            "Accept".into(),
            if accept.trim().is_empty() {
                "application/json"
            } else {
                accept
            }
            .into(),
        ),
        ("Content-Type".into(), "application/json".into()),
    ])
}
pub fn no_auth_chat_providers() -> Vec<&'static ProviderMeta> {
    metadata()
        .filter(|meta| {
            meta.no_auth
                && (meta.service_kinds.is_empty() || meta.service_kinds.contains(&ServiceKind::Llm))
        })
        .collect()
}
/// Returns all provider metadata grouped by dashboard category section.
pub fn by_category() -> BTreeMap<Category, Vec<&'static ProviderMeta>> {
    let mut categories = BTreeMap::new();
    for category in CATEGORY_ORDER {
        categories.insert(*category, Vec::new());
    }
    for meta in metadata() {
        let category = match meta.category {
            Category::Free => Category::FreeTier,
            category => category,
        };
        categories
            .entry(category)
            .or_insert_with(Vec::new)
            .push(meta);
    }
    categories
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn known_provider_entries_and_auth() {
        for id in [
            "openai",
            "anthropic",
            "deepseek",
            "groq",
            "nvidia",
            "openrouter",
            "cerebras",
            "together",
            "fireworks",
            "opencode",
            "gemini",
            "github",
            "mistral",
            "perplexity",
            "xai",
            "cohere",
            "ollama",
            "siliconflow",
            "cloudflare-ai",
            "mimo-free",
        ] {
            let cfg = get(id).unwrap_or_else(|| panic!("missing provider {id}"));
            assert!(cfg.base_url.is_some(), "{id} missing base URL");
            assert!(cfg.auth_header.is_some(), "{id} missing auth header");
            assert!(cfg.auth_scheme.is_some(), "{id} missing auth scheme");
        }
        let anthropic = get("anthropic").expect("known provider");
        assert_eq!(
            (anthropic.auth_scheme, anthropic.auth_header),
            (Some(AuthScheme::Raw), Some("x-api-key"))
        );
        let openai = get("openai").expect("known provider");
        assert_eq!(
            (openai.auth_scheme, openai.auth_header),
            (Some(AuthScheme::Bearer), Some("Authorization"))
        );
    }

    #[test]
    fn directionally_local_provider_is_registered_as_a_live_openai_compatible_catalog() {
        let config = get("directionally-local").expect("Directionally Local endpoint");
        assert_eq!(config.base_url, Some("https://api.dl.new/v1/chat/completions"));
        assert_eq!(config.auth_header, Some("Authorization"));
        assert_eq!(config.auth_scheme, Some(AuthScheme::Bearer));
        let metadata = get_metadata("directionally-local").expect("provider metadata");
        assert_eq!(metadata.models_fetcher.unwrap().url, "https://api.dl.new/v1/models");
        assert_eq!(resolve_alias("dl"), "directionally-local");
        assert_eq!(provider_alias("directionally-local"), "dl");
    }

    #[test]
    fn provider_metadata_and_endpoint_flags() {
        let anthropic = get_metadata("anthropic").expect("metadata");
        let fetcher = anthropic.models_fetcher.expect("anthropic fetcher");
        assert_eq!(
            fetcher.url,
            "https://api.anthropic.com/v1/models?limit=1000"
        );
        assert_eq!(fetcher.kind, FetcherKind::Anthropic);
        let web = get("perplexity-web").expect("known provider");
        assert!(web.hidden);
        let mimo = get("mimo-free").expect("known provider");
        assert!(mimo.no_auth && mimo.hidden);
        assert_eq!(mimo.default_api_key, Some("mimo-dynamic"));
        for id in [
            "minimax",
            "minimax-cn",
            "minimax-code",
            "minimax-code-global",
        ] {
            assert!(
                get(id).is_some_and(|cfg| cfg.require_claude_tool_type),
                "{id}"
            );
        }
        assert!(!get("openai").is_some_and(|cfg| cfg.require_claude_tool_type));
        assert!(
            get("opencode")
                .is_some_and(|cfg| cfg.static_headers.contains(&("x-opencode-client", "cli")))
        );
    }

    #[test]
    fn common_aliases_and_published_prefixes_resolve() {
        for (alias, canonical) in [
            ("ds", "deepseek"),
            ("oa", "openai"),
            ("ant", "anthropic"),
            ("gq", "groq"),
            ("or", "openrouter"),
            ("nv", "nvidia"),
            ("cb", "cerebras"),
            ("tg", "together"),
            ("fw", "fireworks"),
            ("gh", "github"),
            ("pplx", "perplexity"),
            ("mmf", "mimo-free"),
        ] {
            assert_eq!(resolve_alias(alias), canonical);
        }
        assert_eq!(resolve_alias("dl"), "directionally-local");
        assert_eq!(provider_alias("directionally-local"), "dl");
        assert_eq!(resolve_alias("ali-tp"), "alitp-intl");
        assert_eq!(provider_alias("kenari"), "ki");
        assert_eq!(resolve_alias("unknown"), "unknown");
    }

    #[test]
    fn registry_tables_are_complete_and_unique() {
        let mut ids = HashSet::new();
        for (id, _) in iter() {
            assert!(ids.insert(id), "duplicate provider ID: {id}");
        }
        for (alias, canonical) in aliases() {
            assert_ne!(alias, canonical, "self alias: {alias}");
            assert!(
                get(canonical).is_some(),
                "alias {alias} targets missing provider {canonical}"
            );
        }
        assert_eq!(known_data::KNOWN_PROVIDERS.len(), 183);
        assert_eq!(meta_data::PROVIDER_META.len(), 183);
        assert_eq!(iter().len(), 183 + busbar_data::PROVIDERS.len());
        assert_eq!(metadata().len(), 183 + busbar_data::META.len());
        assert_eq!(busbar_data::PROVIDERS.len(), busbar_data::META.len());
    }

    #[test]
    fn generated_aliases_never_shadow_go_rows() {
        let mut seen = HashSet::new();
        for (alias, _) in aliases() {
            assert!(seen.insert(alias), "duplicate alias: {alias}");
            assert!(get(alias).is_none(), "alias {alias} is also a provider id");
        }
        let mut prefixes = HashSet::new();
        for (id, prefix) in busbar_data::REGISTRY_ALIASES {
            assert!(prefixes.insert(prefix), "duplicate prefix: {prefix}");
            assert!(get(id).is_some() && resolve_alias(prefix) == *id, "prefix {prefix} of {id}");
        }
    }

    #[test]
    fn registry_metadata_is_sorted_and_categorized() {
        assert!(metadata().map(|meta| meta.id).is_sorted());
        let by_category = by_category();
        let mut found: Vec<_> = by_category.values().flatten().map(|meta| meta.id).collect();
        found.sort_unstable();
        let mut expected: Vec<_> = metadata().map(|meta| meta.id).collect();
        expected.sort_unstable();
        assert_eq!(found, expected);
        assert!(get_metadata(" AG ").is_some_and(|meta| meta.id == "antigravity"));
    }
}
