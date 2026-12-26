//! Provider categories and dashboard metadata views.
use crate::registry::{self, Category, ProviderMeta, ServiceKind};
use std::collections::BTreeMap;

pub const CUSTOM_OPENAI_PREFIX: &str = "openai-compatible-";
pub const CUSTOM_ANTHROPIC_PREFIX: &str = "anthropic-compatible-";
pub const CUSTOM_EMBEDDING_PREFIX: &str = "custom-embedding-";
const SERVICE_KIND_LABELS: &[(&str, &str)] = &[
    ("llm", "LLM"),
    ("embedding", "Embedding"),
    ("image", "Text to Image"),
    ("imageToText", "Image to Text"),
    ("tts", "Text To Speech"),
    ("stt", "Speech To Text"),
    ("webSearch", "Web Search"),
    ("webFetch", "Web Fetch"),
    ("video", "Video"),
    ("music", "Music"),
];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedProviderMeta {
    pub id: String,
    pub name: String,
    pub alias: String,
    pub category: Category,
    pub auth_type: Option<registry::AuthType>,
    pub color: Option<String>,
    pub icon: Option<String>,
    pub priority: u32,
    pub description: Option<String>,
    pub no_auth: bool,
    pub hidden: bool,
    pub service_kinds: Vec<ServiceKind>,
}
impl From<ProviderMeta> for ResolvedProviderMeta {
    fn from(meta: ProviderMeta) -> Self {
        Self {
            id: meta.id.into(),
            name: meta.name.into(),
            alias: registry::provider_alias(meta.id).into(),
            category: meta.category,
            auth_type: meta.auth_type,
            color: meta.color.map(str::to_owned),
            icon: meta.icon.map(str::to_owned),
            priority: meta.priority,
            description: meta.description.map(str::to_owned),
            no_auth: meta.no_auth,
            hidden: meta.hidden,
            service_kinds: meta.service_kinds.to_vec(),
        }
    }
}
/// Identifies user-defined compatible provider IDs.
pub fn is_custom_compatible(id: &str) -> bool {
    let id = id.trim().to_ascii_lowercase();
    [
        CUSTOM_OPENAI_PREFIX,
        CUSTOM_ANTHROPIC_PREFIX,
        CUSTOM_EMBEDDING_PREFIX,
    ]
    .iter()
    .any(|prefix| id.starts_with(prefix))
}
fn section(category: Category) -> Category {
    if category == Category::Free {
        Category::FreeTier
    } else {
        category
    }
}
/// Returns label shown for normalized dashboard category section.
pub fn category_label(category: Category) -> &'static str {
    registry::category_label(category)
}
/// Resolves registry provider ID, aliases, or custom-compatible IDs.
pub fn get_provider_meta(id: &str) -> Option<ResolvedProviderMeta> {
    let key = id.trim();
    if let Some(meta) = registry::get_metadata(key) {
        return Some((*meta).into());
    }
    if !is_custom_compatible(key) {
        return None;
    }
    Some(ResolvedProviderMeta {
        id: key.to_owned(),
        name: key.to_owned(),
        alias: key.to_owned(),
        category: Category::Custom,
        auth_type: Some(registry::AuthType::ApiKey),
        color: Some("#2EA043".into()),
        icon: Some("dns".into()),
        priority: 90,
        description: None,
        no_auth: false,
        hidden: false,
        service_kinds: Vec::new(),
    })
}
/// Returns provider metadata grouped and sorted by UI category and provider.
pub fn get_catalog_by_category() -> BTreeMap<Category, Vec<ResolvedProviderMeta>> {
    let mut catalog: BTreeMap<Category, Vec<ResolvedProviderMeta>> = registry::CATEGORY_ORDER
        .iter()
        .map(|category| (*category, Vec::new()))
        .collect();
    catalog.insert(
        Category::Custom,
        vec![
            ProviderMeta {
                id: "openai-compatible",
                name: "OpenAI Compatible",
                alias: "openai-compatible",
                category: Category::Custom,
                auth_type: Some(registry::AuthType::ApiKey),
                description: Some(
                    "Any OpenAI-compatible endpoint (Ollama, vLLM, LiteLLM, LM Studio)",
                ),
                service_kinds: &[ServiceKind::Llm],
                ..ProviderMeta::EMPTY
            }
            .into(),
            ProviderMeta {
                id: "anthropic-compatible",
                name: "Anthropic Compatible",
                alias: "anthropic-compatible",
                category: Category::Custom,
                auth_type: Some(registry::AuthType::ApiKey),
                description: Some("Any Anthropic-compatible endpoint"),
                service_kinds: &[ServiceKind::Llm],
                ..ProviderMeta::EMPTY
            }
            .into(),
        ],
    );
    for meta in registry::metadata() {
        catalog
            .entry(section(meta.category))
            .or_default()
            .push((*meta).into());
    }
    for metas in catalog.values_mut() {
        metas.sort_by(|a, b| (a.priority, a.id.as_str()).cmp(&(b.priority, b.id.as_str())));
        metas.shrink_to_fit();
    }
    catalog
}
/// Returns sorted no-auth providers capable of chat completions.
pub fn no_auth_providers() -> Vec<ResolvedProviderMeta> {
    let mut out: Vec<ResolvedProviderMeta> = registry::no_auth_chat_providers()
        .into_iter()
        .copied()
        .map(Into::into)
        .collect();
    out.sort_by(|a, b| (a.priority, a.id.as_str()).cmp(&(b.priority, b.id.as_str())));
    out
}
/// Returns a copy of labels for all supported service kinds.
pub fn service_kind_labels() -> BTreeMap<&'static str, &'static str> {
    SERVICE_KIND_LABELS.iter().copied().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn category_alias_custom_and_noauth_contracts() {
        assert!(is_custom_compatible("anthropic-compatible-node"));
        assert_eq!(get_catalog_by_category()[&Category::Custom].len(), 2);
        assert!(no_auth_providers().iter().all(|meta| meta.no_auth
            && (meta.service_kinds.is_empty() || meta.service_kinds.contains(&ServiceKind::Llm))));
    }
}
