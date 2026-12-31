//! Static provider model catalogs, wire-format declarations, free-model checks, and deprecation parsing.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{LazyLock, RwLock};

pub const CODEX_AUTO_PING_MODEL: &str = "gpt-5.6-terra";
pub const CODEX_IMAGES_MAIN_MODEL: &str = "gpt-6-sol";
pub const CODEX_IMAGES_FALLBACK_MODEL: &str = "gpt-5.6-terra";

/// Wire id of a Codex catalog model: drops the catalog-only `[1m]` and `-review` suffixes and keeps
/// a trailing `(level)` thinking modifier. An id with a vendor prefix belongs to another provider
/// and is left alone, as is the CLI's virtual `codex-auto-review`.
pub fn codex_upstream_model_id(model: &str) -> String {
    let (base, modifier) = model
        .rfind('(')
        .filter(|_| model.ends_with(')'))
        .map_or((model, ""), |open| (model[..open].trim(), &model[open..]));
    let wire = if base == "codex-auto-review" || base.contains('/') {
        base
    } else {
        base.strip_suffix("[1m]")
            .or_else(|| base.strip_suffix("-review"))
            .unwrap_or(base)
    };
    format!("{wire}{modifier}")
}

type NestedStringMap = BTreeMap<String, BTreeMap<String, String>>;
// The rows generated from Busbar (`scripts/busbar_providers.mjs`) join the Go-ported catalog; a key
// the Go catalog already has keeps its list.
static PROVIDER_MODELS: LazyLock<BTreeMap<String, Vec<String>>> = LazyLock::new(|| {
    let mut models: BTreeMap<String, Vec<String>> =
        serde_json::from_str(include_str!("provider_models.json"))
            .expect("generated model catalog JSON must parse");
    for (provider, ids) in crate::registry::BUSBAR_MODELS {
        models
            .entry((*provider).to_owned())
            .or_insert_with(|| ids.iter().map(|id| (*id).to_owned()).collect());
    }
    models
});
static MODEL_KINDS: LazyLock<NestedStringMap> = LazyLock::new(|| {
    let mut kinds: NestedStringMap = serde_json::from_str(include_str!("provider_model_kinds.json"))
        .expect("generated model kinds JSON must parse");
    for (provider, rows) in crate::registry::BUSBAR_MODEL_KINDS {
        kinds.entry((*provider).to_owned()).or_insert_with(|| {
            rows.iter()
                .map(|(model, kind)| ((*model).to_owned(), (*kind).to_owned()))
                .collect()
        });
    }
    kinds
});
static PAYLOAD_SHAPES: LazyLock<NestedStringMap> = LazyLock::new(|| {
    serde_json::from_str(include_str!("provider_model_payload_shapes.json"))
        .expect("generated payload shapes JSON must parse")
});
static UPSTREAM_IDS: LazyLock<NestedStringMap> = LazyLock::new(|| {
    let mut ids: NestedStringMap = serde_json::from_str(include_str!("provider_model_upstream_ids.json"))
        .expect("generated upstream IDs JSON must parse");
    for (provider, rows) in crate::registry::BUSBAR_UPSTREAM_IDS {
        ids.entry((*provider).to_owned()).or_insert_with(|| {
            rows.iter()
                .map(|(model, upstream)| ((*model).to_owned(), (*upstream).to_owned()))
                .collect()
        });
    }
    ids
});
static PROVIDER_ALIASES: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("provider_aliases.json"))
        .expect("generated provider aliases JSON must parse")
});
static OPEN_CODE_FREE_MODELS: LazyLock<Vec<String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("opencode_free_models.json"))
        .expect("generated free model IDs JSON must parse")
});
static REGISTRY_ALIASES: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("registry_aliases.json"))
        .expect("generated registry aliases JSON must parse")
});
/// Alias supplied by upstream model IDs, keyed by canonical provider ID.
fn resolve_registry_alias(provider: &str) -> &str {
    REGISTRY_ALIASES
        .get(provider)
        .map_or(provider, String::as_str)
}
/// Reports the CommandCode Go provider ID or alias.
pub fn is_commandcode_go_provider(provider: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "commandcode-go" | "cmc-go"
    )
}
/// Reports whether an Antigravity catalog ID is a discoverable chat model.
pub fn is_discoverable_antigravity_model(model: &str) -> bool {
    let id = model.trim();
    if id.is_empty()
        || matches!(
            id,
            "gemini-3-pro-image-preview"
                | "gemini-3.1-flash-image"
                | "gemini-3.1-flash-tts-preview"
                | "gemini-2.5-flash-preview-tts"
                | "tab_flash_lite_preview"
                | "tab_jump_flash_lite_preview"
                | "gemini-3-pro-preview"
                | "gemini-3.1-pro"
                | "gemini-3.6-flash-high"
                | "gemini-3.6-flash-medium"
                | "gemini-3.6-flash-low"
                | "gemini-3-flash-agent"
                | "gemini-3.5-flash"
                | "gemini-3.5-flash-extra-low"
                | "gemini-3.5-flash-low"
                | "gemini-3.5-flash-high"
                | "gemini-3.5-flash-medium"
                | "gemini-3.5-flash-preview"
                | "gemini-2.5-pro"
                | "gemini-2.5-flash-thinking"
                | "gemini-2.5-flash"
                | "gemini-2.5-flash-lite"
                | "gemini-2.5-computer-use-preview-10-2025"
        )
        || id.starts_with("chat_")
        || id.starts_with("tab_")
    {
        return false;
    }
    let lower = id.to_ascii_lowercase();
    ![
        "image",
        "imagen",
        "audio",
        "tts",
        "embedding",
        "embed",
        "video",
        "veo",
    ]
    .iter()
    .any(|token| {
        lower == *token
            || lower.starts_with(&format!("{token}-"))
            || lower.ends_with(&format!("-{token}"))
            || lower.contains(&format!("-{token}-"))
    })
}
/// Reports the CommandCode Goat provider ID or alias.
pub fn is_commandcode_goat_provider(provider: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "commandcode-goat" | "cmc-goat"
    )
}
/// Returns its per-model target format, defaulting to OpenAI chat for unknown IDs.
pub fn commandcode_goat_target(model: &str) -> WireFormat {
    MODEL_FORMATS
        .get("commandcodeGoatModelFormats")
        .and_then(|formats| formats.get(model))
        .and_then(convert_model_formats)
        .map_or(WireFormat::OpenAi, |formats| formats.target_format)
}
/// Returns the CommandCode Provider API context window for an exact model.
pub fn commandcode_goat_context_window(provider: &str, model: &str) -> Option<u32> {
    if !matches!(provider, "commandcode-goat" | "cmc-goat") {
        return None;
    }
    GOAT_CONTEXT_WINDOWS.get(model).copied().or_else(|| {
        let bare = model.rsplit('/').next().unwrap_or(model);
        GOAT_CONTEXT_WINDOWS.get(bare).copied()
    })
}

static MODEL_FORMATS: LazyLock<serde_json::Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("model_formats.json"))
        .expect("generated model formats JSON must parse")
});
static GOAT_CONTEXT_WINDOWS: LazyLock<BTreeMap<String, u32>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("commandcode_goat_context_windows.json"))
        .expect("generated CommandCode Goat context windows must parse")
});

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FreeRegime {
    RecurringDaily,
    RecurringMonthly,
    RecurringCredit,
    RecurringUncapped,
    OneTimeInitial,
    Keyless,
    Discontinued,
}
#[derive(Deserialize)]
struct FreeModelEntry {
    provider: String,
    model: String,
    regime: String,
    #[serde(rename = "displayId")]
    _display_id: String,
}
static FREE_MODELS: LazyLock<Vec<FreeModelEntry>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("free_model_catalog.json"))
        .expect("generated free model catalog JSON must parse")
});

/// Resolves a provider alias to its canonical provider ID.
pub fn resolve_provider_alias(provider: &str) -> &str {
    PROVIDER_ALIASES
        .get(provider)
        .map_or_else(|| crate::registry::resolve_alias(provider), String::as_str)
}
fn model_provider_keys(provider: &str) -> [&str; 3] {
    [
        provider,
        crate::registry::resolve_alias(provider),
        resolve_registry_alias(provider),
    ]
}
/// Iterates every static catalog key (aliases and provider ids) with its model ids, sorted by key.
pub fn provider_model_entries() -> impl Iterator<Item = (&'static str, &'static [String])> {
    PROVIDER_MODELS
        .iter()
        .map(|(key, models)| (key.as_str(), models.as_slice()))
}
/// Returns static model IDs for a provider or alias.
pub fn provider_models_for(provider: &str) -> Option<&'static [String]> {
    [
        provider,
        crate::registry::resolve_alias(provider),
        resolve_registry_alias(provider),
    ]
    .into_iter()
    .find_map(|key| PROVIDER_MODELS.get(key))
    .map(Vec::as_slice)
}


/// Returns declared non-chat service kind, if any.
pub fn provider_model_kind(provider: &str, model: &str) -> Option<&'static str> {
    let lookup = |key: &str| -> Option<&'static str> {
        let by_model = MODEL_KINDS.get(key)?;
        let prefixed = format!("{key}/{model}");
        let stripped = model.strip_prefix(&format!("{key}/"));
        by_model
            .get(model)
            .or_else(|| stripped.and_then(|id| by_model.get(id)))
            .or_else(|| by_model.get(&prefixed))
            .map(String::as_str)
    };
    [
        provider,
        crate::registry::resolve_alias(provider),
        resolve_registry_alias(provider),
    ]
    .into_iter()
    .find_map(lookup)
}
/// Returns every declared `model -> kind` entry of a provider, sorted by model id.
pub fn provider_model_kinds_for(provider: &str) -> Option<&'static BTreeMap<String, String>> {
    [
        provider,
        crate::registry::resolve_alias(provider),
        resolve_registry_alias(provider),
    ]
    .into_iter()
    .find_map(|key| MODEL_KINDS.get(key))
}
/// Reports registry free suffix conventions.
pub fn is_free_tier_model(model: &str) -> bool {
    model.ends_with(":free") || model.ends_with("/free") || model.ends_with("-free")
}
/// Returns System One payload shape; unknown models use `questions`.
pub fn provider_model_payload_shape(provider: &str, model: &str) -> &'static str {
    model_provider_keys(provider)
        .into_iter()
        .filter_map(|key| PAYLOAD_SHAPES.get(key))
        .find_map(|models| models.get(model))
        .map_or("questions", String::as_str)
}
/// Returns System One upstream selector; unknown models pass through unchanged.
pub fn provider_model_upstream_id(provider: &str, model: &str) -> String {
    model_provider_keys(provider)
        .into_iter()
        .filter_map(|key| UPSTREAM_IDS.get(key))
        .find_map(|models| models.get(model))
        .cloned()
        .unwrap_or_else(|| model.to_owned())
}

/// OpenAI-family, Anthropic, Responses, or Gemini wire format.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WireFormat {
    OpenAi,
    Claude,
    OpenAiResponses,
    Gemini,
}
/// A model's target transport and accepted native transports.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelFormats {
    pub target_format: WireFormat,
    pub supported_formats: Vec<WireFormat>,
}
impl ModelFormats {
    /// Reports whether upstream directly accepts this client wire format.
    pub fn supports_format(&self, format: WireFormat) -> bool {
        self.supported_formats.contains(&format)
    }
}
static DYNAMIC_FORMATS: LazyLock<RwLock<BTreeMap<(String, String), ModelFormats>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));
/// Replaces feed-declared contracts for one provider.
pub fn set_dynamic_model_formats(provider: &str, models: BTreeMap<String, ModelFormats>) {
    let Ok(mut table) = DYNAMIC_FORMATS.write() else {
        return;
    };
    let provider = provider.trim().to_ascii_lowercase();
    table.retain(|(p, _), _| p != &provider);
    for (model, formats) in models {
        if !model.trim().is_empty() && !formats.supported_formats.is_empty() {
            table.insert((provider.clone(), base_model_id(&model)), formats);
        }
    }
}
/// Clears feed-declared contracts for one provider.
pub fn clear_dynamic_model_formats(provider: &str) {
    if let Ok(mut table) = DYNAMIC_FORMATS.write() {
        table.retain(|(p, _), _| p != &provider.trim().to_ascii_lowercase());
    }
}
/// Returns feed-declared contract only, without static family defaults.
pub fn dynamic_model_formats_for(provider: &str, model: &str) -> Option<ModelFormats> {
    DYNAMIC_FORMATS
        .read()
        .ok()?
        .get(&(provider.to_ascii_lowercase(), base_model_id(model)))
        .cloned()
}
fn base_model_id(model: &str) -> String {
    model
        .rfind('(')
        .filter(|i| *i > 0 && model.ends_with(')'))
        .map_or(model, |i| &model[..i])
        .trim()
        .to_owned()
}
fn formats(target: WireFormat, supported: &[WireFormat]) -> ModelFormats {
    ModelFormats {
        target_format: target,
        supported_formats: supported.to_vec(),
    }
}
fn parse_wire_format_json(value: &serde_json::Value) -> Option<WireFormat> {
    match value.as_str()? {
        "FormatOpenAI" => Some(WireFormat::OpenAi),
        "FormatClaude" => Some(WireFormat::Claude),
        "FormatOpenAIResponses" => Some(WireFormat::OpenAiResponses),
        "FormatGemini" => Some(WireFormat::Gemini),
        _ => None,
    }
}
fn convert_model_formats(value: &serde_json::Value) -> Option<ModelFormats> {
    Some(ModelFormats {
        target_format: parse_wire_format_json(value.get("target")?)?,
        supported_formats: value
            .get("supported")?
            .as_array()?
            .iter()
            .filter_map(parse_wire_format_json)
            .collect(),
    })
}
/// Returns known transport declaration, including OpenCode family fallbacks.
pub fn get_model_formats(provider: &str, model: &str) -> Option<ModelFormats> {
    let base = base_model_id(model);
    let canonical = resolve_provider_alias(provider);
    if let Some(f) = dynamic_model_formats_for(provider, &base)
        .or_else(|| dynamic_model_formats_for(canonical, &base))
    {
        return Some(f);
    }
    if let Some((_, rows)) = crate::registry::BUSBAR_MODEL_FORMATS
        .iter()
        .find(|(id, _)| *id == canonical)
        && let Some((_, target, supported)) = rows.iter().find(|(id, _, _)| *id == base)
    {
        return Some(formats(*target, supported));
    }
    let table_name = MODEL_FORMATS
        .get("aliases")
        .and_then(|aliases| aliases.get(provider).or_else(|| aliases.get(canonical)))
        .and_then(serde_json::Value::as_str);
    if let Some(table_name) = table_name {
        let table = MODEL_FORMATS.get(table_name)?;
        if let Some(row) = table.get(&base) {
            return convert_model_formats(row);
        }
        if table_name == "commandcodeGoatModelFormats" {
            return MODEL_FORMATS
                .get("commandcodeGoatModelFormats")?
                .get(&base)
                .and_then(convert_model_formats);
        }
    }
    let lower = base.to_ascii_lowercase();
    let open_code = matches!(canonical, "opencode" | "opencode-go" | "opencode-zen");
    if !open_code {
        return None;
    }
    if [
        "grok",
        "gpt",
        "muse-spark",
        "muse_spark",
        "muse-ember",
        "muse_ember",
        "muse-wonder",
        "muse_wonder",
        "subq-savant",
        "subqsavant",
        "subq_savant",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
    {
        return Some(formats(
            WireFormat::OpenAiResponses,
            &[WireFormat::OpenAiResponses],
        ));
    }
    if lower.starts_with("deepseek-v4-pro") || lower.starts_with("deepseek-v4-flash") {
        return Some(formats(
            WireFormat::OpenAi,
            &[
                WireFormat::OpenAi,
                WireFormat::Claude,
                WireFormat::OpenAiResponses,
            ],
        ));
    }
    if lower.starts_with("minimax") {
        return Some(formats(
            WireFormat::OpenAi,
            &[WireFormat::OpenAi, WireFormat::Claude],
        ));
    }
    if lower.starts_with("qwen") {
        return Some(formats(
            WireFormat::OpenAi,
            &[WireFormat::OpenAi, WireFormat::Claude],
        ));
    }
    if lower.starts_with("claude-") {
        return Some(formats(WireFormat::Claude, &[WireFormat::Claude]));
    }
    if lower.starts_with("gemini-") {
        return Some(formats(WireFormat::Gemini, &[WireFormat::Gemini]));
    }
    Some(formats(WireFormat::OpenAi, &[WireFormat::OpenAi]))
}
/// Reports OpenCode free-tier routing suffixes and curated IDs.
pub fn is_opencode_free_tier_model(provider: &str, model: &str) -> bool {
    matches!(
        resolve_provider_alias(provider),
        "opencode" | "opencode-zen" | "opencode-go"
    ) && (OPEN_CODE_FREE_MODELS.iter().any(|id| id == model) || model.ends_with("-free"))
}

/// Reports whether a free tier regimen grants access.
pub fn free_budget_grants_access(regime: &str) -> bool {
    matches!(
        regime,
        "regimeRecurringDaily"
            | "regimeRecurringMonthly"
            | "regimeRecurringCredit"
            | "regimeRecurringUncapped"
            | "regimeOneTimeInitial"
            | "regimeKeyless"
    )
}
/// Reports whether provider or alias has any active catalogued free models.
pub fn provider_has_free_models(provider: &str) -> bool {
    let canonical = resolve_provider_alias(provider);
    let published = resolve_registry_alias(canonical);
    FREE_MODELS.iter().any(|entry| {
        (entry.provider == canonical || entry.provider == published)
            && free_budget_grants_access(&entry.regime)
    })
}
/// Reports provider-supplied free field signals accepted by upstream.
pub fn is_truthy_free_field(value: &serde_json::Value) -> bool {
    value == true
        || value.as_str().is_some_and(|text| {
            matches!(text.trim().to_ascii_lowercase().as_str(), "true" | "free")
        })
}
/// Candidate model fields used by free-model classification.
#[derive(Clone, Debug, Default)]
pub struct FreeModelCandidate<'a> {
    pub id: &'a str,
    pub display_name: &'a str,
    pub is_free: bool,
    pub free: Option<&'a serde_json::Value>,
    pub prompt_price: &'a str,
    pub completion_price: &'a str,
}
/// Checks exact upstream free catalogue entries and free-tier payload signals.
pub fn is_free_model(provider: &str, model: &FreeModelCandidate<'_>) -> bool {
    let p = resolve_provider_alias(provider);
    let published = resolve_registry_alias(p);
    if FREE_MODELS.iter().any(|entry| {
        (entry.provider == p || entry.provider == published)
            && entry.model == model.id
            && free_budget_grants_access(&entry.regime)
    }) {
        return true;
    }
    provider_has_free_models(p)
        && (model.is_free
            || model.id.ends_with(":free")
            || (zero_price(model.prompt_price) && zero_price(model.completion_price)))
}
/// Checks dashboard badge signals, which are broader than free access.
pub fn is_model_free_badge(provider: &str, model: &FreeModelCandidate<'_>) -> bool {
    let free_field = model.free.is_some_and(is_truthy_free_field);
    free_field
        || model.id.ends_with(":free")
        || contains_free_word(model.display_name)
        || is_free_model(provider, model)
}
/// Reports active free catalog identity or a documented provider payload signal.
pub fn is_catalog_free_model(provider: &str, model_id: &str) -> bool {
    let canonical = resolve_provider_alias(provider);
    let published = resolve_registry_alias(canonical);
    FREE_MODELS.iter().any(|entry| {
        (entry.provider == canonical || entry.provider == published)
            && entry.model == model_id
            && free_budget_grants_access(&entry.regime)
    })
}
pub fn zero_price(value: &str) -> bool {
    let s = value.trim();
    !s.is_empty()
        && s.bytes().all(|b| b == b'.' || b.is_ascii_digit())
        && !s.bytes().any(|b| b.is_ascii_digit() && b != b'0')
}
fn contains_free_word(text: &str) -> bool {
    let lower = text.to_lowercase();
    ["free", "grátis", "gratis"].iter().any(|needle| {
        lower.match_indices(needle).any(|(i, _)| {
            let before = lower[..i].chars().next_back();
            let after = lower[i + needle.len()..].chars().next();
            before.is_none_or(|c| !c.is_alphanumeric() && c != '_')
                && after.is_none_or(|c| !c.is_alphanumeric() && c != '_')
        })
    })
}

/// Deprecation state for one provider/model pair.
#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelDeprecation {
    pub provider: String,
    pub model: String,
    pub status: DeprecationStatus,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub successor: String,
    #[serde(default)]
    pub detected_at: String,
    #[serde(default)]
    pub cooldown_until: String,
}

impl ModelDeprecation {
    /// True while a cooldown record has a future RFC3339 expiry.
    pub fn is_cooldown(&self) -> bool {
        if self.status != DeprecationStatus::Cooldown {
            return false;
        }
        chrono::DateTime::parse_from_rfc3339(&self.cooldown_until)
            .is_ok_and(|until| until > chrono::Utc::now())
    }
}
/// Model deprecation status.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum DeprecationStatus {
    #[default]
    Unknown,
    Gone,
    Retired,
    Cooldown,
}
/// Operator-facing parsed deprecation payload.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DeprecationDetail {
    pub message: String,
    pub successor: String,
}
/// Detects model retirement; unrelated 410 error envelopes remain non-retirement.
pub fn is_model_deprecation(status: u16, body: &[u8]) -> bool {
    if status != 410 {
        return false;
    }
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else {
        return true;
    };
    let text = v.to_string().to_lowercase();
    [
        "modeldeprecated",
        "model_deprecated",
        "model-deprecated",
        "modelnotfound",
        "model_not_found",
        "model-retired",
        "modelretired",
        "modelnotavailable",
        "model_not_available",
        "modelunavailable",
        "model_unavailable",
        "model is deprecated",
        "model has been deprecated",
        "model was deprecated",
        "model is retired",
        "model was retired",
        "model is no longer available",
        "model is not available",
        "model has been retired",
    ]
    .iter()
    .any(|x| text.contains(x))
        || v.get("error").is_none() && v.get("message").is_none() && v.get("type").is_none()
}
/// Reads message and explicit or prose successor from deprecation payload.
pub fn parse_model_deprecation(body: &[u8]) -> DeprecationDetail {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else {
        return DeprecationDetail::default();
    };
    let err = v.get("error").and_then(serde_json::Value::as_object);
    let message = err
        .and_then(|e| e.get("message").or_else(|| e.get("detail")))
        .and_then(serde_json::Value::as_str)
        .or_else(|| v.get("message").and_then(serde_json::Value::as_str))
        .unwrap_or_default()
        .to_owned();
    let successor = err
        .and_then(|e| {
            e.get("successor")
                .or_else(|| e.get("replaced_by"))
                .or_else(|| e.get("replacement"))
        })
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .or_else(|| successor_from_message(&message))
        .unwrap_or_default();
    DeprecationDetail { message, successor }
}
fn successor_from_message(message: &str) -> Option<String> {
    let lower = message.to_lowercase();
    for lead in [
        "use ",
        "try ",
        "migrate to ",
        "replaced by ",
        "replacement:",
    ] {
        if let Some(i) = lower.find(lead) {
            let rest = message[i + lead.len()..].trim();
            let candidate = rest.split_once(", ").map_or(rest, |x| x.0);
            let candidate = [" instead", " rather", " going forward", " now"]
                .iter()
                .find_map(|tail| candidate.to_lowercase().find(tail).map(|i| &candidate[..i]))
                .unwrap_or(candidate)
                .trim_matches(|c: char| {
                    matches!(
                        c,
                        '"' | '\'' | '`' | '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']'
                    )
                });
            if !candidate.is_empty() && !candidate.chars().any(char::is_whitespace) {
                return Some(candidate.to_owned());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lookup_catalog_is_complete_and_suffix_detection_matches() {
        assert!(provider_models_for("anthropic").is_some());
        assert!(provider_models_for("cmc-goat").is_some());
        assert!(is_free_tier_model("a/free"));
        assert_eq!(provider_model_payload_shape("cf", "unknown"), "questions");
        assert!(provider_model_kind("fish", "s2.1-pro-free").is_some());
    }
    #[test]
    fn generated_model_table_counts_match_go_source() {
        // The pins describe the Go-ported JSON; the rows generated from Busbar are checked on their own.
        let go_models: BTreeMap<String, Vec<String>> =
            serde_json::from_str(include_str!("provider_models.json")).unwrap();
        assert_eq!(go_models.len(), 209);
        assert_eq!(go_models.values().map(Vec::len).sum::<usize>(), 2919);
        let busbar_rows = crate::registry::BUSBAR_MODELS
            .iter()
            .filter(|(provider, _)| !go_models.contains_key(*provider))
            .count();
        assert_eq!(PROVIDER_MODELS.len(), 209 + busbar_rows);
        assert_eq!(PROVIDER_ALIASES.len(), 151);
        assert_eq!(resolve_provider_alias("ag"), "antigravity");
        assert_eq!(resolve_provider_alias("mmf"), "mimo-free");
        assert_eq!(provider_models_for("hc").map(<[String]>::len), Some(19));
        assert_eq!(
            provider_models_for("gemini-web").map(<[String]>::len),
            Some(10)
        );
        let go_kinds: NestedStringMap =
            serde_json::from_str(include_str!("provider_model_kinds.json")).unwrap();
        assert_eq!(go_kinds.len(), 77);
        assert_eq!(go_kinds.values().map(BTreeMap::len).sum::<usize>(), 577);
        let busbar_kinds = crate::registry::BUSBAR_MODEL_KINDS
            .iter()
            .filter(|(provider, _)| !go_kinds.contains_key(*provider))
            .count();
        assert_eq!(MODEL_KINDS.len(), 77 + busbar_kinds);
        assert_eq!(PAYLOAD_SHAPES.len(), 2);
        assert_eq!(PAYLOAD_SHAPES.values().map(BTreeMap::len).sum::<usize>(), 2);
        assert_eq!(UPSTREAM_IDS.len(), 2 + crate::registry::BUSBAR_UPSTREAM_IDS.len());
        assert_eq!(
            UPSTREAM_IDS.values().map(BTreeMap::len).sum::<usize>(),
            8 + crate::registry::BUSBAR_UPSTREAM_IDS.iter().map(|(_, rows)| rows.len()).sum::<usize>()
        );
        assert_eq!(FREE_MODELS.len(), 70);
        assert_eq!(OPEN_CODE_FREE_MODELS.len(), 11);
        assert!(free_budget_grants_access("regimeKeyless"));
        assert!(!free_budget_grants_access("regimeDiscontinued"));
        assert!(provider_has_free_models("oc"));
        assert!(is_catalog_free_model("oc", "big-pickle"));
        assert!(zero_price("0.000"));
        assert!(!zero_price("0.001"));
        assert!(is_truthy_free_field(&serde_json::Value::String(
            "FREE".into()
        )));
        assert!(!is_truthy_free_field(&serde_json::Value::String(
            "false".into()
        )));
        assert_eq!(REGISTRY_ALIASES.len(), 95);
        assert_eq!(GOAT_CONTEXT_WINDOWS.len(), 115);
        assert_eq!(
            MODEL_FORMATS["commandcodeGoatModelFormats"]
                .as_object()
                .map_or(0, serde_json::Map::len),
            115
        );
    }
    #[test]
    fn free_badges_and_formats_preserve_public_behavior() {
        assert!(contains_free_word("Modelo Grátis"));
        assert!(!contains_free_word("Freedom"));
        assert_eq!(
            get_model_formats("ocz", "gpt-9.9-imaginary").map(|f| f.target_format),
            Some(WireFormat::OpenAiResponses)
        );
        assert!(is_opencode_free_tier_model(
            "oc",
            "longcat-2.5-preview-free"
        ));
        assert!(provider_has_free_models("gemini"));
    }
    #[test]
    fn deprecation_keys_and_successors_parse() {
        assert_eq!(
            parse_model_deprecation(
                br#"{"error":{"message":"deprecated, use mimo-v2.6-free instead."}}"#
            )
            .successor,
            "mimo-v2.6-free"
        );
        assert!(!is_model_deprecation(
            410,
            br#"{"error":"expired_token","message":"authorization code expired"}"#
        ));
    }
}
