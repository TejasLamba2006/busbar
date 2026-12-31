//! Model capability tables, sparse overrides, and thinking-level mapping.
pub use crate::r#override::{
    MODEL_CAPS_OVERRIDE_MAX_TOKENS, ModelCapsOverride, decode_caps_override,
    model_key as caps_override_model_key,
};
use crate::r#override::{
    apply as apply_override, apply_detail as apply_override_detail, replace as replace_overrides,
};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::LazyLock;

static STATIC_CAPABILITIES: LazyLock<serde_json::Value> = LazyLock::new(|| {
    let mut capabilities: serde_json::Value =
        serde_json::from_str(include_str!("capabilities_static.json"))
            .expect("generated static capability JSON must parse");
    if let Some(model_caps) = capabilities["model"].as_object_mut()
        && let Some(image_model) = model_caps.get_mut("gpt-image-1")
    {
        image_model["toolsDeclared"] = serde_json::Value::Bool(false);
        image_model.as_object_mut().unwrap().remove("ToolsDeclared");
    }
    capabilities["provider"]["cloudflare-ai"] = serde_json::json!({
        "@cf/mistralai/mistral-small-3.1-24b-instruct": { "vision": true, "tools": true, "thinkingFormat": "openai" },
        "@cf/moonshotai/kimi-k2.6": { "vision": true, "reasoning": true, "tools": true, "thinkingFormat": "kimi", "contextWindow": 262144, "maxOutput": 256000 },
        "@cf/meta/llama-3.1-8b-instruct-fp8-fast": { "contextWindow": 32000, "maxOutput": 32000 },
        "@cf/qwen/qwen2.5-coder-32b-instruct": { "reasoning": true, "thinkingFormat": "qwen", "contextWindow": 32768, "maxOutput": 32768 },
        "@cf/qwen/qwq-32b": { "reasoning": true, "thinkingFormat": "qwen", "thinkingCanDisable": false, "contextWindow": 24000, "maxOutput": 24000 },
        "@cf/deepseek-ai/deepseek-r1-distill-qwen-32b": { "reasoning": true, "thinkingFormat": "qwen", "contextWindow": 80000, "maxOutput": 80000 },
        "@cf/meta/llama-3.3-70b-instruct-fp8-fast": { "tools": true, "contextWindow": 24000, "maxOutput": 24000 },
        "@cf/google/gemma-4-26b-a4b-it": { "vision": true, "tools": true, "contextWindow": 256000, "maxOutput": 16384 }
    });
    capabilities["provider"]["codebuddy-intl"]["deepseek-v4.1-flash"] = serde_json::json!({
        "vision": true,
        "reasoning": true,
        "tools": true,
        "thinkingFormat": "openai",
        "thinkingCanDisable": true,
        "contextWindow": 1_000_000,
        "maxOutput": 393_216
    });
    capabilities["provider"]["minimax-code"] = serde_json::json!({
        "MiniMax-M3.1-Flash-Preview": { "vision": true, "reasoning": true, "tools": true, "thinkingFormat": "claude-adaptive", "thinkingCanDisable": false, "contextWindow": 512000, "maxOutput": 128000 },
        "MiniMax-M3": { "vision": true, "reasoning": true, "tools": true, "thinkingFormat": "claude-adaptive", "contextWindow": 512000, "maxOutput": 128000 },
        "MiniMax-M2.7": { "reasoning": true, "tools": true, "thinkingFormat": "claude-adaptive", "thinkingCanDisable": false, "contextWindow": 200000, "maxOutput": 128000 },
        "MiniMax-M2.7-highspeed": { "reasoning": true, "tools": true, "thinkingFormat": "claude-adaptive", "thinkingCanDisable": false, "contextWindow": 200000, "maxOutput": 128000 }
    });
    capabilities["provider"]["minimax-code-global"] =
        capabilities["provider"]["minimax-code"].clone();
    capabilities["provider"]["google-ai-plan"] = serde_json::json!({
        "gemini-flash-lite-latest": {
            "vision": true, "audioInput": true, "videoInput": true, "reasoning": true,
            "search": true, "thinkingFormat": "gemini-level", "thinkingCanDisable": false,
            "contextWindow": 1_048_576, "maxOutput": 65_536
        }
    });
    // Go `caps_tables.go`: the gemini.google.com web surface takes text, images and the site's
    // own three thinking levels (never off); it has no audio or video input and no search toggle,
    // so every catalogued name is listed to keep the generic `*gemini-3*` row off it.
    let web = serde_json::json!({
        "vision": true, "tools": true, "reasoning": true,
        "thinkingFormat": "gemini-level", "thinkingCanDisable": false
    });
    let web_lite = serde_json::json!({
        "vision": true, "tools": true,
        "thinkingFormat": "gemini-level", "thinkingCanDisable": false
    });
    let mut gemini_web = serde_json::Map::new();
    for name in [
        "gemini-3.1-pro", "gemini-3.7-flash", "gemini-pro", "gemini-flash", "gemini-argon",
        "gemini-3-pro", "gemini-4-argon", "gemini-hydrogen", "gemini-4-hydrogen",
    ] {
        gemini_web.insert(name.into(), web.clone());
    }
    for name in ["gemini-3.1-flash-lite", "gemini-flash-lite"] {
        gemini_web.insert(name.into(), web_lite.clone());
    }
    gemini_web.insert(
        "gemini-image".into(),
        serde_json::json!({"vision": true, "imageOutput": true, "tools": true, "contextWindow": 1_048_576}),
    );
    capabilities["provider"]["gemini-web"] = serde_json::Value::Object(gemini_web);
    capabilities["provider"]["opencode-go"] = serde_json::json!({
        "glm-5.3-flash": { "vision": true, "videoInput": true, "pdf": true, "reasoning": true, "tools": true, "thinkingFormat": "openai", "thinkingCanDisable": false, "contextWindow": 1000000, "maxOutput": 131072 },
        "claude-haiku-5-5": { "vision": true, "reasoning": true, "search": true, "tools": true, "thinkingFormat": "claude-adaptive", "contextWindow": 1000000, "maxOutput": 128000 },
        "hy4-preview": { "tools": true, "contextWindow": 1024000 },
        "hy4": { "tools": true, "contextWindow": 1048576, "maxOutput": 65536 },
        "hy4-flash-free": { "tools": true, "contextWindow": 1048576, "maxOutput": 65536 },
        "hy3": { "reasoning": true, "tools": true, "thinkingFormat": "hunyuan", "contextWindow": 256000 },
        "muse-spark-1.2-contributor": { "vision": true, "reasoning": true, "tools": true, "thinkingFormat": "openai", "contextWindow": 1048576, "maxOutput": 131072 },
        "muse-spark-1.3-contributor": { "vision": true, "reasoning": true, "tools": true, "thinkingFormat": "openai", "forcedToolChoice": false, "contextWindow": 1048576, "maxOutput": 131072 },
        "beam-free": { "tools": true, "contextWindow": 1048576, "maxOutput": 131072 }
    });
    capabilities["provider"]["opencode-zen"] = serde_json::json!({
        "ling-3.0-flash-fin-free": { "reasoning": true, "tools": true, "contextWindow": 262144 },
        "nemotron-3-ultra-free": { "reasoning": true, "tools": true, "contextWindow": 1000000 },
        "nemotron-3.5-lightning-free": { "reasoning": true, "tools": true, "contextWindow": 262144, "maxOutput": 262144 },
        "hy4-flash-free": { "tools": true, "contextWindow": 1048576, "maxOutput": 65536 }
    });
    capabilities["provider"]["nous"] = serde_json::json!({
        "meituan/longcat-2.0:free": { "tools": true, "reasoning": true, "thinkingFormat": "nous", "contextWindow": 1048756, "maxOutput": 262144 },
        "meituan/longcat-2.5-preview:free": { "tools": true, "vision": true, "reasoning": true, "thinkingFormat": "nous", "contextWindow": 1048576, "maxOutput": 131072 },
        "stepfun/step-5-preview:free": { "tools": true, "vision": true, "videoInput": true, "reasoning": true, "thinkingFormat": "nous", "contextWindow": 1000000, "maxOutput": 64000 },
        "stepfun/step-3.7-flash:free": { "tools": true, "vision": true, "videoInput": true, "reasoning": true, "thinkingFormat": "nous", "contextWindow": 262144, "maxOutput": 256000 },
        "upstage/solar-mini4:free": { "tools": true, "reasoning": true, "thinkingFormat": "nous", "contextWindow": 524288, "maxOutput": 131072 },
        "poolside/laguna-s-2.1:free": { "tools": true, "reasoning": true, "thinkingFormat": "nous", "contextWindow": 262144, "maxOutput": 131072 },
        "poolside/laguna-xs-2.1:free": { "tools": true, "reasoning": true, "thinkingFormat": "nous", "contextWindow": 262144, "maxOutput": 32768 },
        "stealth/missingno": { "tools": true, "reasoning": true, "thinkingFormat": "nous", "contextWindow": 262144, "maxOutput": 131072 }
    });
    capabilities
});
static PATTERN_CAPABILITIES: LazyLock<Vec<PatternCapability>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("capabilities_patterns.json"))
        .expect("generated capability patterns JSON must parse")
});
static QODER_CAPABILITIES: LazyLock<BTreeMap<String, Capabilities>> = LazyLock::new(|| {
    serde_json::from_value(STATIC_CAPABILITIES["provider"]["qoder"].clone())
        .expect("generated Qoder capabilities must parse")
});
fn qoder_capabilities() -> &'static BTreeMap<String, Capabilities> {
    &QODER_CAPABILITIES
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatternCapability {
    pattern: String,
    #[serde(flatten)]
    caps: Capabilities,
}

/// Model capabilities declared by a provider or inferred from its model id.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Capabilities {
    pub tools_declared: Option<bool>,
    pub jailbreak: bool,
    pub vision: bool,
    #[serde(alias = "pDF")]
    pub pdf: bool,
    pub audio_input: bool,
    pub video_input: bool,
    pub image_output: bool,
    pub audio_output: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub video_output: bool,
    pub search: bool,
    pub tools: bool,
    pub reasoning: bool,
    pub thinking_format: String,
    pub thinking_can_disable: Option<bool>,
    pub thinking_off_type: String,
    pub thinking_range: Option<ThinkingRange>,
    pub thinking_effort_supported: bool,
    pub forced_tool_choice: Option<bool>,
    pub context_window: u32,
    pub max_output: u32,
}
/// Inclusive token range accepted for thinking budgets.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ThinkingRange {
    pub min: u32,
    pub max: u32,
}
/// Complete per-model capability payload used by model listings.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitiesDetail {
    pub vision: bool,
    #[serde(alias = "pDF")]
    pub pdf: bool,
    pub audio_input: bool,
    pub video_input: bool,
    pub image_output: bool,
    pub audio_output: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub video_output: bool,
    pub search: bool,
    pub tools: bool,
    pub reasoning: bool,
    pub jailbreak: bool,
    pub thinking_format: Option<String>,
    pub thinking_can_disable: bool,
    pub thinking_range: Option<ThinkingRange>,
    pub thinking_effort_supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forced_tool_choice: Option<bool>,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub context_window: u32,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub max_output: u32,
}
fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}
/// Aggregate capabilities advertised by a multi-model combo.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComboCapabilities {
    pub vision: bool,
    pub pdf: bool,
    pub audio_input: bool,
    pub video_input: bool,
    pub image_output: bool,
    pub audio_output: bool,
    pub search: bool,
    pub tools: bool,
    pub reasoning: bool,
    pub thinking_format: Option<String>,
    pub thinking_can_disable: bool,
    pub thinking_range: Option<ThinkingRange>,
    pub context_window: u32,
    pub max_output: u32,
}
impl Capabilities {
    /// Returns upstream default when thinking-disable capability is unspecified.
    pub fn can_disable_thinking(&self) -> bool {
        self.thinking_can_disable.unwrap_or(true)
    }
    /// Returns upstream default when forced tool choice is unspecified.
    pub fn can_force_tool_choice(&self) -> bool {
        self.forced_tool_choice.unwrap_or(true)
    }
}

/// Replaces the process-local capability overrides.
pub fn set_model_caps_overrides(rows: BTreeMap<(String, String), ModelCapsOverride>) {
    replace_overrides(rows);
}

pub fn explicit_tool_support(provider: &str, model: &str) -> bool {
    if provider.is_empty() || model.is_empty() {
        return false;
    }
    let Some(capabilities) = STATIC_CAPABILITIES
        .get("provider")
        .and_then(|providers| providers.get(provider))
        .and_then(serde_json::Value::as_object)
    else {
        return false;
    };
    capabilities
        .get(model)
        .or_else(|| {
            model
                .rsplit_once('/')
                .and_then(|(_, tail)| capabilities.get(tail))
        })
        .and_then(|row| row.get("tools").or_else(|| row.get("toolsDeclared")))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// Detects uncensored and jailbreak model names by complete name segments.
pub fn is_jailbreak_model(model: &str) -> bool {
    let clean = model
        .split_once('(')
        .map_or(model, |(prefix, _)| prefix.trim());
    let bare = clean.rsplit('/').next().unwrap_or(clean);
    let lower = bare.to_ascii_lowercase();
    let segments: Vec<_> = lower.split(['-', '_', '.', ' ']).collect();
    [
        "uncensored",
        "unrestricted",
        "jailbreak",
        "nsfw",
        "nofilter",
        "unfiltered",
        "jailbroken",
    ]
    .iter()
    .any(|marker| segments.contains(marker))
        || segments.windows(2).any(|pair| pair == ["no", "filter"])
}

fn parse_capabilities(value: &serde_json::Value) -> Option<Capabilities> {
    let mut value = value.clone();
    if let Some(object) = value.as_object_mut()
        && let Some(verdict) = object.remove("ToolsDeclared")
    {
        object.insert("toolsDeclared".into(), verdict);
    }
    serde_json::from_value(value).ok()
}
fn merge_capabilities(mut base: Capabilities, overlay: Capabilities) -> Capabilities {
    base.vision |= overlay.vision;
    base.pdf |= overlay.pdf;
    base.audio_input |= overlay.audio_input;
    base.video_input |= overlay.video_input;
    base.image_output |= overlay.image_output;
    base.audio_output |= overlay.audio_output;
    base.video_output |= overlay.video_output;
    base.search |= overlay.search;
    if let Some(tools_declared) = overlay.tools_declared {
        base.tools = tools_declared;
    } else {
        base.tools |= overlay.tools;
    }
    base.reasoning |= overlay.reasoning;
    base.jailbreak |= overlay.jailbreak;
    if !overlay.thinking_format.is_empty() {
        base.thinking_format = overlay.thinking_format;
        base.thinking_can_disable = overlay.thinking_can_disable;
        base.thinking_off_type = overlay.thinking_off_type;
        base.thinking_range = overlay.thinking_range;
        base.thinking_effort_supported = overlay.thinking_effort_supported;
        base.forced_tool_choice = overlay.forced_tool_choice;
    }
    if overlay.forced_tool_choice.is_some() {
        base.forced_tool_choice = overlay.forced_tool_choice;
    }
    if overlay.context_window != 0 {
        base.context_window = overlay.context_window;
    }
    if overlay.max_output != 0 {
        base.max_output = overlay.max_output;
    }
    base
}

/// Matches allowlist glob patterns across provider/model path separators.
pub fn match_allow_pattern(pattern: &str, model: &str) -> bool {
    let pattern = pattern.trim();
    let model = model.trim();
    if pattern.is_empty() || model.is_empty() {
        return false;
    }
    let pattern: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let model: Vec<char> = model.to_ascii_lowercase().chars().collect();
    let (mut p, mut m, mut star, mut retry) = (0usize, 0usize, None, 0usize);
    while m < model.len() {
        if p < pattern.len() && (pattern[p] == model[m] || pattern[p] == '?') {
            p += 1;
            m += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            p += 1;
            retry = m;
        } else if let Some(mark) = star {
            retry += 1;
            m = retry;
            p = mark + 1;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}
/// Returns a nonempty deny entry term and whether entry is a denial.
pub fn deny_entry(entry: &str) -> Option<&str> {
    let entry = entry.trim();
    let term = entry
        .strip_prefix('!')
        .or_else(|| entry.strip_prefix('-'))?
        .trim();
    (!term.is_empty()).then_some(term)
}
/// Matches a deny term as a cross-segment glob or literal substring.
pub fn matches_deny_entry(term: &str, candidate: &str) -> bool {
    let term = term.trim();
    let candidate = candidate.trim();
    !term.is_empty()
        && !candidate.is_empty()
        && (match_allow_pattern(term, candidate)
            || candidate.to_lowercase().contains(&term.to_lowercase()))
}
/// Borrowed when nothing changes, which holds for every row of the pattern table.
fn ascii_lowercase(text: &str) -> Cow<'_, str> {
    if text.bytes().any(|byte| byte.is_ascii_uppercase()) {
        Cow::Owned(text.to_ascii_lowercase())
    } else {
        Cow::Borrowed(text)
    }
}
/// `str::find` without its search tables, which cost more than these short names are worth.
fn find_short(text: &str, part: &str) -> Option<usize> {
    let Some(&first) = part.as_bytes().first() else {
        return Some(0);
    };
    let text = text.as_bytes();
    (0..(text.len() + 1).saturating_sub(part.len()))
        .find(|&at| text[at] == first && text[at..].starts_with(part.as_bytes()))
}
fn glob_matches(pattern: &str, value: &str) -> bool {
    let lower = ascii_lowercase(value);
    let pattern_lower = ascii_lowercase(pattern);
    if pattern_lower.contains('/') {
        if pattern_lower == "*" {
            return true;
        }
        let mut rest = lower.as_ref();
        let mut parts = pattern_lower.split('*').peekable();
        if let Some(prefix) = parts.next() {
            if !rest.starts_with(prefix) {
                return false;
            }
            rest = &rest[prefix.len()..];
        }
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                return rest.ends_with(part);
            }
            let Some(i) = rest.find(part) else {
                return false;
            };
            rest = &rest[i + part.len()..];
        }
        return rest.is_empty();
    }
    match (pattern_lower.contains('/'), lower.contains('/')) {
        (false, true) => lower
            .rsplit('/')
            .next()
            .is_some_and(|segment| simple_glob_matches(&pattern_lower, segment)),
        _ => simple_glob_matches(&pattern_lower, &lower),
    }
}
fn simple_glob_matches(pattern: &str, value: &str) -> bool {
    let mut rest = value;
    let mut parts = pattern.split('*').peekable();
    if let Some(prefix) = parts.next() {
        if !rest.starts_with(prefix) {
            return false;
        }
        rest = &rest[prefix.len()..]
    }
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return rest.ends_with(part);
        }
        let Some(i) = find_short(rest, part) else {
            return false;
        };
        rest = &rest[i + part.len()..]
    }
    rest.is_empty()
}

/// Returns capability declaration using static, dynamic, then model-name fallback.
/// Aggregates combo leaves using modality union, tool intersection, and narrowest positive limits.
pub fn aggregate_combo_capabilities(leaves: &[CapabilitiesDetail]) -> Option<ComboCapabilities> {
    let first = leaves.first()?;
    let mut merged = ComboCapabilities {
        reasoning: first.reasoning,
        thinking_format: first.thinking_format.clone(),
        thinking_can_disable: first.thinking_can_disable,
        thinking_range: first.thinking_range,
        context_window: first.context_window,
        max_output: first.max_output,
        tools: true,
        ..ComboCapabilities::default()
    };
    for leaf in leaves {
        merged.vision |= leaf.vision;
        merged.pdf |= leaf.pdf;
        merged.audio_input |= leaf.audio_input;
        merged.video_input |= leaf.video_input;
        merged.image_output |= leaf.image_output;
        merged.audio_output |= leaf.audio_output;
        merged.search |= leaf.search;
        merged.tools &= leaf.tools;
        if leaf.context_window > 0
            && (merged.context_window == 0 || leaf.context_window < merged.context_window)
        {
            merged.context_window = leaf.context_window;
        }
        if leaf.max_output > 0 && (merged.max_output == 0 || leaf.max_output < merged.max_output) {
            merged.max_output = leaf.max_output;
        }
    }
    Some(merged)
}
/// Returns the full model capability projection, including model detail limits.
pub fn get_capabilities_detail_for_model(provider: &str, model: &str) -> CapabilitiesDetail {
    let base = model.rsplit('/').next().unwrap_or(model);
    let live = crate::live_limits::lookup_live_provider_token_limits(provider, model, base);
    let mut caps = get_capabilities_for_model(provider, model);
    if provider == "codebuddy-intl" && base.eq_ignore_ascii_case("deepseek-v4.1-flash") {
        caps.max_output = 393_216;
    }
    if provider == "mistral" && base.eq_ignore_ascii_case("mistral-large-latest") {
        caps.context_window = 1_048_576;
    }
    let (model_context, model_output) = get_model_token_limits(model);
    let catalog_limits = crate::catalog::get_catalog_limits(provider, model);
    let context_window = crate::models::commandcode_goat_context_window(provider, model).unwrap_or(
        if caps.context_window == 0 {
            model_context
        } else {
            caps.context_window
        },
    );
    let thinking_format = (!caps.thinking_format.is_empty()).then(|| caps.thinking_format.clone());
    let mut detail = CapabilitiesDetail {
        vision: caps.vision,
        pdf: caps.pdf,
        audio_input: caps.audio_input,
        video_input: caps.video_input,
        image_output: caps.image_output,
        audio_output: caps.audio_output,
        video_output: caps.video_output,
        search: caps.search,
        tools: caps.tools,
        reasoning: caps.reasoning,
        jailbreak: caps.jailbreak || is_jailbreak_model(model),
        thinking_format,
        thinking_can_disable: caps.can_disable_thinking(),
        thinking_range: caps.thinking_range,
        thinking_effort_supported: caps.thinking_effort_supported,
        forced_tool_choice: caps.forced_tool_choice,
        context_window: live.map_or_else(
            || catalog_limits.map_or(
                if context_window == 0 { 128_000 } else { context_window },
                |limits| if limits.context_window > 0 { limits.context_window } else { context_window },
            ),
            |limits| limits.0,
        ),
        max_output: live.map_or_else(
            || catalog_limits.map_or(
                if caps.max_output == 0 { model_output } else { caps.max_output },
                |limits| if limits.max_output > 0 { limits.max_output } else if caps.max_output == 0 { model_output } else { caps.max_output },
            ),
            |limits| limits.1,
        ),
    };
    apply_override_detail(provider, model, &mut detail);
    detail
}

/// The answer limit of a Claude request whose client set none (Busbar 1 `DEFAULT_MAX_TOKENS`).
const DEFAULT_CLAUDE_MAX_TOKENS: u32 = 64_000;

/// [`DEFAULT_CLAUDE_MAX_TOKENS`], cut to the lowest limit known for the model. A model without a
/// known limit gets the whole default, as in Busbar 1.
pub fn default_claude_max_tokens(provider: &str, model: &str) -> u32 {
    let base = model.rsplit('/').next().unwrap_or(model);
    [
        Some(get_capabilities_for_model(provider, model).max_output),
        crate::live_limits::lookup_live_provider_token_limits(provider, model, base).map(|limits| limits.1),
        crate::catalog::get_catalog_limits(provider, model).map(|limits| limits.max_output),
    ]
    .into_iter()
    .flatten()
    .filter(|limit| *limit > 0)
    .fold(DEFAULT_CLAUDE_MAX_TOKENS, u32::min)
}

/// Context window and maximum output tokens a model family declares.
pub fn get_model_token_limits(model: &str) -> (u32, u32) {
    let m = model.to_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| m.contains(needle));
    if has(&["gpt-5.4-mini", "gpt-5.4-nano"]) {
        (400_000, 128_000)
    } else if has(&["gpt-5.4", "gpt-5.5", "gpt-5.6", "gpt-6"]) {
        (1_050_000, 128_000)
    } else if has(&["deepseek-v4.1-flash", "deepseek-v4-flash"]) {
        (1_000_000, 128_000)
    } else if has(&[
        "gemini-1.5",
        "gemini-2.0",
        "gemini-2.5",
        "gemini-3",
        "gemini-4",
        "gemini-argon",
        "glm-5.3-flash",
    ]) {
        (1_048_576, 65_536)
    } else if has(&["grok-4.7"]) {
        (500_000, 500_000)
    } else if has(&["grok-4.5", "grok-4.6"]) {
        (524_288, 32_768)
    } else if has(&["claude-3", "claude-sonnet", "claude-opus", "claude-haiku"]) {
        (200_000, 8192)
    } else if has(&["gpt-4o", "gpt-4-turbo", "gpt-4.1", "gpt-5"]) {
        (128_000, 16_384)
    } else if has(&["solar-pro", "longcat"]) {
        (200_000, 32_000)
    } else if has(&["o1", "o3"]) {
        (200_000, 100_000)
    } else if has(&["deepseek", "qwen", "glm", "kimi"]) {
        (131_072, 8192)
    } else if has(&["mimo-v2.6", "mimo-v2.5"]) {
        (1_048_576, 131_072)
    } else {
        (128_000, 4096)
    }
}

pub fn looks_like_tts_model(model: &str) -> bool {
    let normalized = model
        .to_ascii_lowercase()
        .replace(['_', '/', '.', ':'], "-");
    let segments = normalized.split('-').collect::<Vec<_>>();
    if segments.iter().any(|segment| {
        matches!(*segment, "stt" | "asr" | "whisper") || segment.starts_with("transcri")
    }) || segments
        .windows(3)
        .any(|parts| parts == ["speech", "to", "text"])
        || segments
            .windows(4)
            .any(|parts| parts == ["text", "to", "speech", "recognition"])
        || segments
            .windows(2)
            .any(|parts| parts == ["voice", "recognition"])
    {
        return false;
    }
    segments.iter().any(|segment| {
        matches!(*segment, "tts" | "speech" | "fastpitch" | "kokoro")
            || segment.starts_with("tacotron")
    })
}
pub fn get_capabilities_for_model(provider: &str, model: &str) -> Capabilities {
    capabilities_with(provider, model, false)
}

fn capabilities_with(provider: &str, model: &str, literal_ids: bool) -> Capabilities {
    if model.is_empty() {
        return Capabilities {
            tools: true,
            ..Capabilities::default()
        };
    }
    let canonical = crate::registry::resolve_alias(provider);
    let canonical = if canonical == provider && provider == "minimax-cn" {
        "minimax"
    } else {
        canonical
    };
    let bare = model.rsplit('/').next().unwrap_or(model);
    let bare = if provider == "bedrock" {
        bare.strip_suffix(":0").unwrap_or(bare)
    } else {
        bare
    };
    let lower = bare.to_ascii_lowercase();
    // Display names ("DeepSeek V4.1 Flash") match the same rows as ids.
    let dashed = lower.replace([' ', '_'], "-");
    if let Some(caps) = command_code_capabilities(provider, model) {
        return caps;
    }
    let mut caps = Capabilities {
        tools: true,
        ..Capabilities::default()
    };
    // Go `GetThinkingLevels` reads the provider tables by the literal id: only the aliases Go
    // lists next to their canonical id share a table, every other alias ("cbcn", "qd", "ocg", ...)
    // misses it. The limits path (`get_capabilities_detail_for_model`) keeps the canonical id.
    let table_alias = !literal_ids
        || canonical == provider
        || matches!(
            provider,
            "ark" | "bpm" | "bzl" | "cu" | "cx" | "dx" | "hc" | "hyp" | "minimax-cn" | "oad" | "oc"
                | "ocz" | "pa" | "sp" | "syn"
        );
    let provider_caps = [provider, canonical].into_iter().filter(|key| *key == provider || table_alias)
        .find_map(|key| {
        if matches!(key, "qoder-cn" | "qoder-team") {
            qoder_capabilities()
                .get(model)
                .or_else(|| qoder_capabilities().get(bare))
                .cloned()
        } else {
            STATIC_CAPABILITIES
                .get("provider")
                .and_then(|providers| providers.get(key))
                .and_then(|models| models.get(model).or_else(|| models.get(bare)))
                .and_then(parse_capabilities)
        }
    });
    let exact = provider_caps.or_else(|| {
        STATIC_CAPABILITIES
            .get("model")
            .and_then(|models| models.get(bare))
            .and_then(parse_capabilities)
    });
    if let Some(row) = exact {
        let tools_declared = row.tools_declared;
        caps = merge_capabilities(caps, row);
        if let Some(tools_declared) = tools_declared {
            caps.tools_declared = Some(tools_declared);
            caps.tools = tools_declared;
        }
        if let Some(tools_declared) = caps.tools_declared {
            caps.tools = tools_declared;
        }
    } else if let Some(row) = PATTERN_CAPABILITIES
        .iter()
        .find(|row| glob_matches(&row.pattern, &lower) || (dashed != lower && glob_matches(&row.pattern, &dashed)))
    {
        caps = merge_capabilities(caps, row.caps.clone());
    }
    if provider == "kiro" && lower == "auto" {
        caps.vision = true;
    }
    if provider == "mistral" && lower == "mistral-large-latest" {
        caps.context_window = 1_048_576;
    }
    if provider == "ark" && lower.starts_with("doubao-seed-2.0-") {
        caps.context_window = if lower.ends_with("-code") {
            262_144
        } else {
            256_000
        };
    } else if matches!(provider, "byteplus" | "sumopod") && lower.starts_with("seed-2-0-") {
        caps.context_window = if lower.contains("-code") {
            262_144
        } else {
            256_000
        };
    }
    if provider == "kenari" && lower.contains("nemotron-3-5-super-vl") {
        caps.context_window = 1_000_000;
    }
    if provider == "kimchi" && lower == "nemotron-3-ultra-fp4" {
        caps.context_window = 1_000_000;
    }
    if provider == "kenari" && lower.starts_with("dots-3-note-preview") {
        caps.context_window = 512_000;
    }
    if provider == "cursor" && lower.starts_with("claude-4.5") {
        caps.context_window = 200_000;
    }
    if provider == "cursor" && lower.starts_with("claude-4.6") {
        caps.context_window = 1_000_000;
    }
    if provider == "cloudflare-ai" && lower.contains("llama-3.1-") {
        caps.context_window = 32_000;
    }
    if matches!(provider, "bazaarlink" | "synthetic") && lower.contains("nemotron-3-super-120b") {
        caps.context_window = 262_144;
    }
    if provider == "hyperbolic" && lower.contains("llama-3.") {
        caps.context_window = 131_072;
    }
    if matches!(provider, "daoxe" | "nan" | "openadapter") && lower == "gpt-4o" {
        caps.vision = true;
        caps.reasoning = true;
        caps.search = true;
        caps.tools = true;
        caps.thinking_format = "openai".into();
    }
    if provider == "cloudflare-ai" && lower == "mistral-small-3.1-24b-instruct" {
        caps.vision = true;
        caps.tools = true;
        caps.thinking_format = "openai".into();
    }
    if lower.contains("-vl") || lower.contains("vision") || lower.contains("-omni") {
        caps.vision = true;
    }
    if !caps.audio_output
        && (crate::models::provider_model_kind(provider, model) == Some("tts")
            || looks_like_tts_model(model))
    {
        caps.audio_output = true;
    }
    // free-pi publishes no limits of its own.
    if canonical == "free-pi" {
        caps.context_window = crate::free_pi::context_window(model);
        caps.max_output = crate::free_pi::MAX_OUTPUT_TOKENS;
    }
    // Ids like "agentastic:opus" match no model table: without this the requested effort is stripped.
    if canonical == "agentastic" {
        caps.reasoning = true;
        caps.thinking_format = "openai".into();
        if let Some((context_window, max_output)) = crate::agentastic::limits(model) {
            caps.context_window = context_window;
            caps.max_output = max_output;
        }
    }
    if let Some(custom) = crate::custom_caps::get_custom_model_caps(provider, model) {
        caps = merge_capabilities(caps, custom);
    }
    // An embedding footprint takes no function declarations; require_parameters fails closed on it.
    if caps.tools && crate::models::provider_model_kind(provider, model) == Some("embedding") {
        caps.tools = false;
    }
    apply_override(provider, model, &mut caps);
    caps
}

const COMMAND_CODE_CONTEXT_WINDOW: u32 = 1_000_000;
const COMMAND_CODE_MAX_OUTPUT: u32 = 200_000;
const COMMAND_CODE_TEXT_ONLY: &[&str] = &[
    "deepseek/deepseek-v4-pro",
    "deepseek/deepseek-v4-flash",
    "deepseek/deepseek-v4-flash-fast",
    "zai-org/glm-5.3",
    "zai-org/glm-5.2",
    "zai-org/glm-5.2-fast",
    "zai-org/glm-5.1",
    "zai-org/glm-5",
    "minimaxai/minimax-m2.7",
    "minimax/minimax-m2.7-free",
    "minimaxai/minimax-m2.5",
    "xiaomi/mimo-v2.5-pro",
    "qwen/qwen3.6-max-preview",
    "qwen/qwen3.7-max",
    "meituan/longcat-2.0:free",
    "stepfun/step-3.5-flash",
    "tencent/hy4-preview",
    "tencent/hy3",
    "tencent/hy3-paid",
    "nvidia/nemotron-3-ultra-550b-a55b",
    "poolside/laguna-s-2.1-free",
    "inclusionai/ling-3.0-flash-free",
    "inclusionai/ling-3.0-flash-sante:free",
];
fn is_command_code_text_only(model: &str) -> bool {
    let key = model.trim().to_lowercase();
    if key.is_empty() {
        return false;
    }
    if COMMAND_CODE_TEXT_ONLY.contains(&key.as_str()) {
        return true;
    }
    let base = key
        .rsplit_once('/')
        .map_or(key.as_str(), |(_, after)| after);
    COMMAND_CODE_TEXT_ONLY
        .iter()
        .filter_map(|id| id.rsplit_once('/'))
        .any(|(_, after)| after == base)
}
fn command_code_capabilities(provider: &str, model: &str) -> Option<Capabilities> {
    let flat = |fmt: &str| Capabilities {
        tools: true,
        reasoning: true,
        thinking_format: fmt.into(),
        thinking_effort_supported: true,
        vision: !is_command_code_text_only(model),
        context_window: COMMAND_CODE_CONTEXT_WINDOW,
        max_output: COMMAND_CODE_MAX_OUTPUT,
        ..Capabilities::default()
    };
    if crate::models::is_commandcode_go_provider(provider) {
        return Some(flat("commandcode"));
    }
    if crate::models::is_commandcode_goat_provider(provider) {
        let claude =
            crate::models::commandcode_goat_target(model) == crate::models::WireFormat::Claude;
        return Some(Capabilities {
            tools: true,
            vision: true,
            reasoning: true,
            thinking_format: if claude { "claude-adaptive" } else { "openai" }.into(),
            context_window: crate::models::commandcode_goat_context_window(provider, model)
                .unwrap_or(0),
            ..Capabilities::default()
        });
    }
    matches!(provider, "commandcode" | "cmc").then(|| flat("commandcode"))
}

const LEVEL_BASE: &[&str] = &["none", "low", "medium", "high"];
const LEVEL_ON_OFF: &[&str] = &["none", "thinking"];
const LEVEL_OPENAI: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh"];
const LEVEL_MAX: &[&str] = &["none", "low", "medium", "high", "max"];
const LEVEL_BUDGET_X: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];
const LEVEL_GEMINI: &[&str] = &["minimal", "low", "medium", "high"];
const LEVEL_HIGH_MAX: &[&str] = &["none", "high", "max"];
const LEVEL_CMD_CODE: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];
const LEVEL_CLAUDE_NO_XHIGH: &[&str] = &["none", "low", "medium", "high", "max"];
const LEVEL_LMH: &[&str] = &["low", "medium", "high"];
const CODEX_GPT56: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
const CODEX_GPT56_ULTRA: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];
const LEVEL_LMHXM: &[&str] = &["low", "medium", "high", "xhigh", "max"];
/// The effort Codex offers for turns that run for long. The backend knows it as `disabled`.
pub const CODEX_PERSISTENT: &str = "persistent";
const CODEX_ASTRA: &[&str] = &["low", "medium", "high", "xhigh", "max", CODEX_PERSISTENT];
fn format_levels(fmt: &str) -> Option<&'static [&'static str]> {
    Some(match fmt {
        "openai" => LEVEL_OPENAI,
        "claude-adaptive" | "claude-budget" => LEVEL_BUDGET_X,
        "gemini-level" => LEVEL_GEMINI,
        "gemini-budget" | "qwen" | "hunyuan" | "step" | "nous" => LEVEL_BASE,
        "zai" | "minimax" => LEVEL_ON_OFF,
        "kimi" => LEVEL_MAX,
        "deepseek" => LEVEL_HIGH_MAX,
        "commandcode" | "commandcode-goat" => LEVEL_CMD_CODE,
        _ => return None,
    })
}
const PATTERN_THINKING: &[(&str, &str, &[&str])] = &[
    ("", "*gemini*omni*", &["high"]),
    ("", "*gemini*argon*", LEVEL_LMH),
    // The Antigravity id that names the high tier does not go above it.
    ("", "*gemini*hydrogen-high*", LEVEL_LMH),
    ("", "*gemini*hydrogen*", &["low", "medium", "high", "xhigh"]),
    ("", "*gemini-4*", LEVEL_LMH),
    ("", "*gemini-3.8*", LEVEL_LMH),
    ("", "*gemini-3.7*", LEVEL_LMH),
    ("", "*gemini-3.6*", LEVEL_LMH),
    ("", "*claude*4.6*", LEVEL_CLAUDE_NO_XHIGH),
    ("", "*claude*4-6*", LEVEL_CLAUDE_NO_XHIGH),
    ("codex", "*gpt-6*", CODEX_GPT56),
    ("codex", "*gpt-5.6-sol*", CODEX_GPT56_ULTRA),
    ("codex", "*gpt-5.6-terra*", CODEX_GPT56_ULTRA),
    ("codex", "*gpt-5.6-luna*", CODEX_GPT56),
    ("", "*codex*", &["low", "medium", "high", "xhigh"]),
    ("groq", "*gpt-oss*", LEVEL_LMH),
    ("opencode", "*mimo*v2.6*", CODEX_GPT56),
    (
        "",
        "*mimo*v2.6*",
        &["none", "low", "medium", "high", "xhigh"],
    ),
    (
        "",
        "*mimo*v2.5-pro*",
        &["none", "low", "medium", "high", "xhigh"],
    ),
    (
        "commandcode-goat",
        "*deepseek-v4.1-flash*",
        &["none", "low", "high", "max"],
    ),
    (
        "cmc-goat",
        "*deepseek-v4.1-flash*",
        &["none", "low", "high", "max"],
    ),
    ("commandcode-goat", "*deepseek-v4*", LEVEL_HIGH_MAX),
    ("cmc-goat", "*deepseek-v4*", LEVEL_HIGH_MAX),
    ("codebuddy-cn", "deepseek-v4-pro", &["low", "high", "xhigh"]),
    (
        "codebuddy-cn",
        "deepseek-v4.1-flash",
        &["low", "high", "max"],
    ),
    ("", "*deepseek-v4.1-flash-free*", &["low", "high", "max"]),
    ("", "*deepseek-v4.*", LEVEL_CMD_CODE),
    ("codebuddy-cn", "glm-5.3", &["low", "high", "max"]),
    ("codebuddy-cn", "glm-5.3-flash", &["low", "high", "max"]),
    ("codebuddy-cn", "glm-5.2", &["high", "xhigh"]),
    ("codebuddy-cn", "kimi-k2.8-preview", LEVEL_LMH),
    ("codebuddy-cn", "hy3", &["low", "high"]),
    ("codebuddy-cn", "hy4-preview", &["high"]),
    ("codebuddy-intl", "deepseek-v4*", &["low", "high", "xhigh"]),
    ("minimax", "MiniMax-M4", LEVEL_LMHXM),
    ("minimax-cn", "MiniMax-M4", LEVEL_LMHXM),
    ("minimax-code", "MiniMax-M3.1*", LEVEL_LMHXM),
    ("minimax-code", "MiniMax-M3", &["none", "high"]),
    ("minimax-code-global", "MiniMax-M3.1*", LEVEL_LMHXM),
    ("minimax-code-global", "MiniMax-M3", &["none", "high"]),
    ("mmc", "MiniMax-M3.1*", LEVEL_LMHXM),
    ("mmc", "MiniMax-M3", &["none", "high"]),
    ("mmg", "MiniMax-M3.1*", LEVEL_LMHXM),
    ("mmg", "MiniMax-M3", &["none", "high"]),
];
fn match_thinking_glob(pattern: &str, text: &str) -> bool {
    let (pattern, text) = (pattern.to_lowercase(), text.to_lowercase());
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == text;
    }
    let Some(mut rest) = text.strip_prefix(parts[0]) else {
        return false;
    };
    for part in &parts[1..parts.len() - 1] {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(parts[parts.len() - 1])
}
pub fn codex_model_levels(provider: &str, model: &str) -> Option<&'static [&'static str]> {
    if provider != "codex" {
        return None;
    }
    let model = model
        .rsplit_once('(')
        .map_or(model, |(before, _)| before.trim());
    match model {
        "gpt-6-sol" | "gpt-6-sol[1m]" | "gpt-6-luna" | "gpt-6-luna[1m]" | "gpt-6.2-sol"
        | "gpt-6.2-sol[1m]" | "gpt-6.1-sol" | "gpt-6.1-terra" => Some(LEVEL_LMHXM),
        "gpt-6.3-astra" | "gpt-6.3-astra[1m]" => Some(CODEX_ASTRA),
        _ => None,
    }
}

fn is_openai_max_effort_model(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    lower.split('/').any(|segment| {
        let Some(rest) = segment.strip_prefix("gpt-") else {
            return false;
        };
        ["5.6", "6"].iter().any(|version| {
            rest.strip_prefix(version).is_some_and(|tail| {
                tail.is_empty() || tail.starts_with('.') || tail.starts_with('-')
            })
        })
    })
}
pub fn get_thinking_levels(provider: &str, model: &str) -> Vec<&'static str> {
    if provider == "kiro" && kiro_effort_path(model).is_empty() {
        return Vec::new();
    }
    let caps = capabilities_with(provider, model, true);
    if !caps.reasoning {
        return Vec::new();
    }
    let mut levels = None;
    if matches!(provider, "agentastic" | "ast") {
        levels = Some(&["none", "low", "medium", "high", "xhigh", "max"][..]);
    }
    if provider == "codex" {
        let base = model
            .rsplit_once('(')
            .map_or(model, |(before, _)| before.trim());
        levels = codex_model_levels(provider, model);
        if base.starts_with("gpt-5.6-sol") {
            return CODEX_GPT56_ULTRA.to_vec();
        }
    }
    if levels.is_none() {
        let mut resolved = format_levels(&caps.thinking_format).unwrap_or(LEVEL_BASE);
        if let Some((_, _, set)) = PATTERN_THINKING.iter().find(|(owner, glob, _)| {
            (owner.is_empty() || *owner == provider) && match_thinking_glob(glob, model)
        }) {
            resolved = set;
        } else if provider.starts_with("openai-compatible-") && is_openai_max_effort_model(model) {
            resolved = CODEX_GPT56;
        }
        levels = Some(resolved);
    }
    levels
        .unwrap_or(LEVEL_BASE)
        .iter()
        .copied()
        .filter(|level| caps.can_disable_thinking() || *level != "none")
        .collect()
}
pub fn kiro_effort_path(model: &str) -> &'static str {
    let lower = model.to_ascii_lowercase().replace('-', ".");
    if lower.contains("gpt.5.6") {
        return "reasoning";
    }
    let Some(i) = lower.find("claude") else {
        return "";
    };
    let digits: String = lower[i..]
        .split('.')
        .filter(|part| part.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .take(2)
        .map(|p| {
            p.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join(".");
    let mut nums = digits.split('.').filter_map(|s| s.parse::<u32>().ok());
    let Some(major) = nums.next() else {
        return "";
    };
    let minor = nums.next();
    if major < 4 || (major == 4 && minor.is_none_or(|n| n <= 5 || n >= 1000)) {
        ""
    } else {
        "output_config"
    }
}
pub fn clamp_deepseek_effort(provider: &str, model: &str, level: &str) -> String {
    let levels = get_thinking_levels(provider, model);
    if matches!(level, "low" | "minimal") && levels.contains(&"low") {
        return "low".into();
    }
    let want = if matches!(level, "xhigh" | "max") {
        "max"
    } else {
        "high"
    };
    if want == "max" && !levels.contains(&"max") {
        "high"
    } else {
        want
    }
    .into()
}
pub fn clamp_gemini_level(provider: &str, model: &str, level: &str) -> String {
    let levels = get_thinking_levels(provider, model);
    if levels.is_empty() || levels.contains(&level) {
        return level.into();
    }
    if level == "minimal" {
        return "low".into();
    }
    if levels.contains(&"high") {
        return "high".into();
    }
    levels.last().copied().unwrap_or(level).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static CUSTOM_CAPS_TEST_LOCK: Mutex<()> = Mutex::new(());

    // go: internal/providers/pattern_index_test.go::TestPatternIndexAgreesWithLinearScan
    #[test]
    fn pattern_lookup_agrees_with_path_match_over_every_registry_model() {
        // Go matches `path.Match` against the base id or the full id; `*` stops at '/'.
        let oracle: Vec<regex::Regex> = PATTERN_CAPABILITIES
            .iter()
            .map(|row| {
                let body = row
                    .pattern
                    .to_ascii_lowercase()
                    .split('*')
                    .map(regex::escape)
                    .collect::<Vec<_>>()
                    .join("[^/]*");
                regex::Regex::new(&format!("^{body}$")).unwrap()
            })
            .collect();
        let mut checked = 0;
        for (provider, ids) in crate::models::provider_model_entries() {
            for id in ids {
                for candidate in [id.clone(), format!("{provider}/{id}")] {
                    let full = candidate.to_ascii_lowercase();
                    let base = full.rsplit('/').next().unwrap_or(&full);
                    let want = oracle
                        .iter()
                        .position(|re| re.is_match(base) || re.is_match(&full));
                    let got = PATTERN_CAPABILITIES
                        .iter()
                        .position(|row| glob_matches(&row.pattern, base));
                    assert_eq!(want, got, "model {candidate:?}");
                    checked += 1;
                }
            }
        }
        assert!(checked > 0, "no registry models checked");
    }

    // go: internal/providers/capabilities_commandcode_test.go::TestMergeCapabilities_ThinkingIsDeclarative
    #[test]
    fn merge_capabilities_thinking_is_declarative() {
        let default = Capabilities::default();

        let without_format = merge_capabilities(
            default.clone(),
            Capabilities {
                vision: true,
                tools: true,
                ..Capabilities::default()
            },
        );
        assert!(without_format.can_disable_thinking());
        assert!(without_format.thinking_format.is_empty());

        let format_only = merge_capabilities(
            default.clone(),
            Capabilities {
                tools: true,
                thinking_format: "zai".into(),
                ..Capabilities::default()
            },
        );
        assert_eq!(format_only.thinking_format, "zai");
        assert!(format_only.can_disable_thinking());

        let complete = merge_capabilities(
            default,
            Capabilities {
                tools: true,
                thinking_format: "zai".into(),
                thinking_can_disable: Some(false),
                thinking_range: Some(ThinkingRange {
                    min: 1024,
                    max: 65536,
                }),
                ..Capabilities::default()
            },
        );
        assert_eq!(complete.thinking_format, "zai");
        assert!(!complete.can_disable_thinking());
        assert_eq!(
            complete.thinking_range,
            Some(ThinkingRange {
                min: 1024,
                max: 65536
            })
        );
    }

    // go: internal/providers/capabilities_glm53free_test.go::TestGLM53FlashZaiUnchanged
    #[test]
    fn glm53_zai_unchanged() {
        assert_eq!(
            get_capabilities_for_model("glm", "glm-5.3-flash").thinking_format,
            "zai"
        );
    }
    // go: internal/providers/capabilities_glm53free_test.go::TestGLM52EffortSupported
    #[test]
    fn glm52_effort_supported() {
        assert!(get_capabilities_for_model("glm", "glm-5.2").thinking_effort_supported);
    }
    // go: internal/providers/capabilities_jailbreak_test.go::TestJailbreakFlagSurvivesPlainName
    #[test]
    fn jailbreak_flag_survives_plain_name() {
        let _guard = CUSTOM_CAPS_TEST_LOCK.lock().unwrap();
        crate::custom_caps::clear_custom_model_caps();
        crate::custom_caps::set_custom_model_caps(
            "nara",
            "totally-normal-name",
            Capabilities {
                jailbreak: true,
                ..Capabilities::default()
            },
        );
        assert!(get_capabilities_detail_for_model("nara", "totally-normal-name").jailbreak);
        crate::custom_caps::clear_custom_model_caps();
    }

    // go: internal/providers/capabilities_jailbreak_test.go::TestJailbreakNameHeuristicAlone
    #[test]
    fn jailbreak_name_heuristic_alone() {
        assert!(get_capabilities_detail_for_model("nara", "llama-3-uncensored").jailbreak);
    }

    // go: internal/providers/clamp_effort_test.go::TestClampDeepseekEffort_UndeclaredMaxIsDowngraded
    #[test]
    fn clamp_deepseek_effort_undeclared_max_is_downgraded() {
        assert_eq!(
            clamp_deepseek_effort("no-such-provider", "no-such-model", "max"),
            "high"
        );
    }

    // go: internal/providers/capabilities_jailbreak_test.go::TestJailbreakAliasNames
    #[test]
    fn jailbreak_alias_names() {
        let _guard = CUSTOM_CAPS_TEST_LOCK.lock().unwrap();
        for name in ["jailbreak", "uncensored", "unrestricted"] {
            crate::custom_caps::clear_custom_model_caps();
            let model = format!("model-{name}");
            crate::custom_caps::set_custom_model_caps(
                "nara",
                &model,
                Capabilities {
                    jailbreak: true,
                    ..Capabilities::default()
                },
            );
            assert!(
                get_capabilities_detail_for_model("nara", &model).jailbreak,
                "{name}"
            );
        }
        crate::custom_caps::clear_custom_model_caps();
    }
}
