//! Model-id aliases and reserved provider prefixes (`aliases.go`).

use crate::registry;
use std::sync::OnceLock;

/// Resolved form of a 9router model alias: the base model id a request is sent
/// as plus the thinking config to attach.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModelAliasResolution {
    /// Base model id to forward to the provider.
    pub model: &'static str,
    /// `"enabled"` / `"disabled"` / `""` for top-level `thinking.type`.
    pub thinking_type: &'static str,
    /// `reasoning_effort` value; empty deletes the field.
    pub reasoning_effort: &'static str,
}

/// Resolves the 9router-only deepseek-v4-pro catalog aliases; `None` means the
/// id is not an alias and is forwarded unchanged.
pub fn resolve_model_alias(model: &str) -> Option<ModelAliasResolution> {
    let (thinking_type, reasoning_effort) = match model {
        "deepseek-v4-pro-max" => ("enabled", "max"),
        "deepseek-v4-pro-none" => ("disabled", ""),
        _ => return None,
    };
    Some(ModelAliasResolution {
        model: "deepseek-v4-pro",
        thinking_type,
        reasoning_effort,
    })
}

/// True when a provider (or alias of one) is usable without any credential.
pub fn is_no_auth_provider(provider_id: &str) -> bool {
    registry::get(registry::resolve_alias(provider_id)).is_some_and(|config| config.no_auth)
}

fn reserved() -> &'static [String] {
    static RESERVED: OnceLock<Vec<String>> = OnceLock::new();
    RESERVED.get_or_init(|| {
        let mut names: Vec<String> = registry::iter()
            .map(|(id, _)| id)
            .chain(registry::aliases().map(|(alias, _)| alias))
            .map(str::to_owned)
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    })
}

/// Every string a provider node may not claim as its prefix: canonical
/// provider ids and their resolution aliases, sorted.
pub fn reserved_provider_prefixes() -> &'static [String] {
    reserved()
}

/// Whether a prefix belongs to a registry provider or alias, ignoring case and
/// surrounding space.
pub fn is_reserved_provider_prefix(prefix: &str) -> bool {
    let prefix = prefix.trim().to_lowercase();
    !prefix.is_empty() && reserved().binary_search(&prefix).is_ok()
}
