//! Request-body token savers: RTK, dedup, caveman input, compaction, cleanup,
//! persona prompts, headroom and the global system prompt, in Go's order.

use std::time::Duration;

use busbar_db::settings::SettingsData;
use busbar_tokensaver::{
    CompactContextOptions, CompressionAnalytics, Report, TokenSaverConfig, TokenSaverSettings,
    caveman, headroom_client, headroom_client::HeadroomClient, headroom_process, injection, prompts,
    prompts_presets, rea_allow,
};
use serde_json::Value;

/// Header that opts one request out of every token saver.
pub const BYPASS_HEADER: &str = "x-busbar-token-saver";

/// Whether an `X-Busbar-Token-Saver` value opts the request out (false, 0, off, bypass).
pub fn is_bypass_value(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "false" | "0" | "off" | "bypass"
    )
}

/// Go `ProvideTokenSaverConfig`: switches the operator pinned with CLI flags or env at boot. They
/// win over the stored settings until a settings write replaces the state (Go's
/// `TokenSaverConfig.UpdateFromSettings` on `PUT /api/settings`); the injection guard flag is
/// never replaced by a settings write.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BootFlags {
    pub rtk: Option<bool>,
    pub caveman: Option<bool>,
    pub ponytail: Option<bool>,
    pub adhd: Option<bool>,
    pub injection_guard: Option<bool>,
}

impl BootFlags {
    /// Re-asserts the pinned switches over a config just refreshed from settings.
    pub fn apply(&self, config: &TokenSaverConfig) {
        if let Some(on) = self.rtk {
            config.set_rtk(on);
        }
        if let Some(on) = self.caveman {
            config.set_caveman(on, None);
        }
        if let Some(on) = self.ponytail {
            config.set_ponytail(on, None);
        }
        if let Some(on) = self.adhd {
            config.set_adhd(on, None);
        }
        if let Some(on) = self.injection_guard {
            config.set_injection_guard(on);
        }
    }

    /// A settings write supersedes the boot-time pins except the injection guard.
    pub fn superseded_by_settings_write(&mut self) {
        *self = Self {
            injection_guard: self.injection_guard,
            ..Self::default()
        };
    }
}

/// Per-request inputs of the saver chain.
#[derive(Debug, Clone, Copy, Default)]
pub struct SaverRequest<'a> {
    pub claude_native: bool,
    pub bypass: bool,
    pub provider: &'a str,
    pub model: &'a str,
    pub key_id: &'a str,
    /// The conversation the external proxy keys its prefix cache on.
    pub session_id: &'a str,
    /// A combo's own custom prompt was injected, which replaces the global system prompt.
    pub combo_custom_prompt: bool,
}

/// Token totals describe the body the provider is about to be billed for.
#[derive(Debug, Clone, Default)]
pub struct SaverOutcome {
    pub orig_tokens: usize,
    pub saved_tokens: usize,
    pub saved_pct: usize,
    pub rtk: Option<Report>,
}

impl SaverOutcome {
    pub fn analytics(&self) -> Option<CompressionAnalytics> {
        self.rtk.as_ref().map(CompressionAnalytics::from_report)
    }

    fn stack(&mut self, before: usize, after: usize) {
        let saved = before.saturating_sub(after);
        if saved == 0 {
            return;
        }
        // Later stages stack on the earlier ones: totals are cumulative.
        self.orig_tokens = self.orig_tokens.max(before);
        self.saved_tokens += saved;
        self.saved_pct = self.saved_tokens * 100 / self.orig_tokens;
    }

    /// A persona prompt adds bytes: orig rises and saved falls by the prompt's size.
    pub fn persona(&mut self, before_len: usize, after_len: usize) {
        if after_len <= before_len {
            return;
        }
        let added = (after_len - before_len) / 4;
        if added == 0 {
            return;
        }
        self.orig_tokens += added;
        self.saved_tokens = self.saved_tokens.saturating_sub(added);
    }
}

/// Go `resolveCompressionMode`: which stage the analytics row is filed under, from the switches
/// alone. More than one distinct stage reads as "stacked".
pub fn resolve_compression_mode(config: &TokenSaverConfig) -> &'static str {
    let personas = [
        ("caveman", config.caveman_enabled()),
        ("adhd", config.adhd_enabled()),
        ("ponytail", config.ponytail_enabled()),
    ];
    let stages = [
        ("headroom", config.headroom_enabled()),
        ("rtk", config.rtk_enabled()),
        ("dedup", config.dedup_enabled()),
        ("compact", config.compact_enabled()),
        ("cleanup", config.safe_cleanup_enabled()),
    ];
    let count = |flags: &[(&str, bool)]| flags.iter().filter(|(_, on)| *on).count();
    if count(&personas) + count(&stages) > 1 {
        return "stacked";
    }
    stages
        .iter()
        .chain(&personas)
        .find_map(|(name, on)| on.then_some(*name))
        .unwrap_or("none")
}

fn size(body: &Value) -> usize {
    serde_json::to_vec(body).map_or(0, |bytes| bytes.len())
}

/// Maps stored settings onto the saver config. `update_from_settings` is a full-state refresh.
pub fn saver_settings(settings: &SettingsData) -> TokenSaverSettings {
    // Busbar 1's custom prompt goes where the system prompt suffix goes: the end of the system
    // message. The prefix and the presets stay off unless the system prompt itself is on.
    let own = settings.system_prompt_enabled;
    let custom = settings.custom_prompt.trim();
    let custom = if settings.custom_prompt_enabled { custom } else { "" };
    let suffix = if own { settings.system_prompt_suffix.as_str() } else { "" };
    let suffix = match (suffix.trim().is_empty(), custom.is_empty()) {
        (false, false) => format!("{suffix}\n\n{custom}"),
        (true, false) => custom.to_owned(),
        _ => suffix.to_owned(),
    };
    TokenSaverSettings {
        rtk_enabled: settings.rtk_enabled,
        rtk_mode: settings.rtk_mode.clone(),
        rtk_intensity: settings.rtk_intensity.clone(),
        rtk_max_lines: settings.rtk_max_lines,
        rtk_max_chars: settings.rtk_max_chars,
        rtk_deduplicate: settings.rtk_deduplicate,
        rtk_categories: settings.rtk_categories.clone(),
        rtk_filters: settings.rtk_filters.clone(),
        rtk_raw_retention: settings.rtk_raw_retention.clone(),
        caveman_enabled: settings.caveman_enabled,
        caveman_mode: settings.caveman_mode.clone(),
        caveman_level: settings.caveman_level.clone(),
        caveman_auto_clarity: settings.caveman_auto_clarity,
        caveman_language: settings.caveman_language.clone(),
        caveman_input_mode: settings.caveman_input_mode,
        caveman_preserve_keywords: settings.caveman_preserve_keywords.clone(),
        caveman_scopes: settings
            .caveman_scopes
            .iter()
            .map(|(key, scope)| {
                (
                    key.clone(),
                    busbar_tokensaver::CavemanScope {
                        enabled: scope.enabled,
                        level: scope.level.clone(),
                    },
                )
            })
            .collect(),
        ponytail_enabled: settings.ponytail_enabled,
        ponytail_level: settings.ponytail_level.clone(),
        adhd_enabled: settings.adhd_enabled,
        adhd_level: settings.adhd_level.clone(),
        system_prompt_enabled: own || !custom.is_empty(),
        system_prompt_prefix: if own { settings.system_prompt_prefix.clone() } else { String::new() },
        system_prompt_suffix: suffix,
        system_prompt_presets: settings.system_prompt_presets.as_ref().filter(|_| own).map(|config| {
            busbar_tokensaver::SystemPromptPresetConfig {
                active: config.active.clone(),
                presets: config
                    .presets
                    .iter()
                    .map(|preset| busbar_tokensaver::SystemPromptPreset {
                        name: preset.name.clone(),
                        system: preset.system.clone(),
                        pairs: preset
                            .pairs
                            .iter()
                            .map(|pair| prompts_presets::PromptPair {
                                user: pair.user.clone(),
                                assistant: pair.assistant.clone(),
                            })
                            .collect(),
                    })
                    .collect(),
            }
        }),
        injection_guard_enabled: settings
            .raw
            .get("injectionGuardEnabled")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        rea_allow_enabled: settings.rea_allow_enabled,
        tool_dedup_enabled: settings.tool_dedup_enabled,
        compact_enabled: settings.compact_enabled,
        safe_cleanup_enabled: settings.safe_cleanup_enabled,
        prompt_cache_enabled: settings.prompt_cache_enabled,
        semantic_cache_enabled: settings.semantic_cache_enabled,
        semantic_cache_ttl: settings.semantic_cache_ttl,
        semantic_cache_max_entries: settings.semantic_cache_max_entries,
        claude_cache_ttl: settings.claude_cache_ttl.clone(),
        headroom_enabled: settings.headroom_enabled,
        headroom_url: settings.headroom_url.clone(),
        headroom_engine: settings.headroom_engine.clone(),
        headroom_timeout_ms: settings.headroom_timeout_ms,
        headroom_compress_user_messages: settings.headroom_compress_user_messages,
    }
}

/// The token saver settings a client may read and write for its own key (Busbar
/// `CLIENT_TOKEN_SAVER_KEYS`). `headroomUrl` is left out: a client must not choose, or learn,
/// where the server sends prompts.
pub const CLIENT_SAVER_KEYS: [&str; 13] = [
    "rtkEnabled",
    "headroomEnabled",
    "headroomCompressUserMessages",
    "headroomTimeoutMs",
    "cavemanEnabled",
    "cavemanLevel",
    "ponytailEnabled",
    "ponytailLevel",
    "customPromptEnabled",
    "customPrompt",
    "pxpipeEnabled",
    "pxpipeMinChars",
    "pxpipeTimeoutMs",
];

/// The key's own entries of [`CLIENT_SAVER_KEYS`] (`apiKeys.tokenSaverSettings`).
pub fn key_saver_settings(key: &busbar_db::repo::ApiKey) -> serde_json::Map<String, Value> {
    let mut stored: serde_json::Map<String, Value> = key
        .extra
        .get("tokenSaverSettings")
        .and_then(Value::as_str)
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default();
    stored.retain(|name, value| CLIENT_SAVER_KEYS.contains(&name.as_str()) && !value.is_null());
    stored
}

/// The global settings with the key's own token saver entries over them; `None` when the key
/// has none.
pub fn key_settings(settings: &SettingsData, key: &busbar_db::repo::ApiKey) -> Option<SettingsData> {
    let own = key_saver_settings(key);
    if own.is_empty() {
        return None;
    }
    let mut raw = settings.raw.clone();
    raw.extend(own);
    Some(busbar_db::settings::settings_from_raw(raw))
}

fn rea_format(body: &Value, claude_native: bool) -> &'static str {
    if claude_native {
        return "claude";
    }
    if body.get("conversationState").is_some() {
        return "kiro";
    }
    if body.get("systemInstruction").is_some() || body.get("system_instruction").is_some() {
        return "gemini";
    }
    if body.get("instructions").is_some() && body.get("input").is_some() {
        return "openai-responses";
    }
    if body
        .get("input")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .is_some_and(|item| item.get("type").is_some())
    {
        return "openai-responses";
    }
    "openai"
}

/// Runs the saver chain over `body`, mutating it in place.
pub async fn apply_token_savers(
    config: &TokenSaverConfig,
    body: &mut Value,
    request: SaverRequest<'_>,
) -> SaverOutcome {
    let mut outcome = SaverOutcome::default();
    if request.bypass {
        return outcome;
    }
    if config.injection_guard_enabled() {
        let result = injection::detect(body);
        if result.flagged {
            tracing::warn!(reasons = ?result.reasons, message_id = ?result.message_id, "prompt injection flagged");
        }
    }
    if config.rea_allow_enabled() {
        rea_allow::apply(body, rea_format(body, request.claude_native));
    }
    if config.rtk_enabled() {
        let before = size(body);
        let report = busbar_tokensaver::apply(body, &config.rtk_config());
        if report.changed {
            outcome.orig_tokens = before / 4;
            outcome.saved_tokens = outcome.orig_tokens.saturating_sub(size(body) / 4);
            outcome.saved_pct = (outcome.saved_tokens * 100)
                .checked_div(outcome.orig_tokens)
                .unwrap_or(0);
            tracing::info!(
                tag = "token_saver",
                orig_est = outcome.orig_tokens,
                compressed_est = outcome.orig_tokens - outcome.saved_tokens,
                saved_est = outcome.saved_tokens,
                saved_pct = %format!("{}%", outcome.saved_pct),
                "RTK compressed tool output"
            );
            outcome.rtk = Some(report);
        }
    }
    if config.dedup_enabled() {
        let before = size(body);
        if busbar_tokensaver::deduplicate_tool_outputs(body) {
            outcome.stack(before / 4, size(body) / 4);
        }
    }
    let (caveman_enabled, caveman_level) = config.caveman_scoped(request.key_id, request.model);
    let clarity_bypass = config.caveman_auto_clarity() && caveman::should_bypass(body);
    if caveman_enabled && !clarity_bypass && config.caveman_input_mode() {
        caveman::compress_messages(body, &config.caveman_preserve_keywords());
    }
    if config.compact_enabled() {
        let window =
            busbar_providers::caps::get_capabilities_detail_for_model(request.provider, request.model)
                .context_window as usize;
        let result = busbar_tokensaver::compact_context_by_budget(
            body,
            CompactContextOptions {
                model_context_window: window,
                ..CompactContextOptions::default()
            },
        );
        if result.compacted {
            outcome.stack(result.estimated_before, result.estimated_after);
        }
    }
    if config.safe_cleanup_enabled() {
        let before = size(body);
        if busbar_tokensaver::apply_safe_cleanup(body) {
            outcome.stack(before / 4, size(body) / 4);
        }
    }
    let inject = if request.claude_native {
        prompts::inject_system_prompt_claude
    } else {
        prompts::inject_system_prompt
    };
    let mut before_len = size(body);
    if caveman_enabled && !clarity_bypass {
        let prompt = caveman::get_prompt(&caveman_level, &config.caveman_language());
        if inject(body, prompt) {
            let after = size(body);
            outcome.persona(before_len, after);
            before_len = after;
        }
    }
    if config.ponytail_enabled() {
        let prompt = prompts::get_ponytail_prompt(&config.ponytail_level());
        if inject(body, prompt) {
            let after = size(body);
            outcome.persona(before_len, after);
            before_len = after;
        }
    }
    if config.adhd_enabled() {
        let prompt = prompts::get_adhd_prompt(&config.adhd_level());
        if inject(body, prompt) {
            outcome.persona(before_len, size(body));
        }
    }
    if config.headroom_enabled() {
        let (url, timeout_ms) = config.headroom_endpoint();
        let engine = headroom_process::normalize_engine(config.headroom_engine_name());
        if !url.is_empty() || engine == "builtin" {
            let before = size(body);
            let user_messages = config.headroom_compress_user_messages();
            if compress_headroom(body, &url, engine, timeout_ms, user_messages, request.session_id).await {
                outcome.stack(before / 4, size(body) / 4);
            }
        }
    }
    if config.system_prompt_enabled() && !request.combo_custom_prompt {
        let pairs = config.active_system_prompt_pairs();
        if !pairs.is_empty() {
            prompts_presets::inject_prompt_pairs(body, &pairs, request.claude_native);
        }
        let prefix = config.system_prompt_prefix();
        if !prefix.is_empty() {
            prompts::inject_prefix(body, &prefix, request.claude_native);
        }
        let suffix = config.system_prompt_suffix();
        if !suffix.is_empty() {
            prompts::inject_suffix(body, &suffix, request.claude_native);
        }
    }
    outcome
}

/// Go `HeadroomClient.Compress` over the body; fails open on every refusal. The engine is
/// exclusive: built-in runs in process, external posts to `/v1/compress`.
async fn compress_headroom(
    body: &mut Value,
    url: &str,
    engine: &str,
    timeout_ms: usize,
    user_messages: bool,
    session_id: &str,
) -> bool {
    static IN_PROCESS: std::sync::LazyLock<reqwest::Client> =
        std::sync::LazyLock::new(reqwest::Client::new);
    let http = if engine == headroom_client::ENGINE_EXTERNAL {
        let endpoint = format!("{}/v1/compress", url.trim_end_matches('/'));
        match busbar_executor::shared_http_pool()
            .client(None, "", &endpoint, headroom_process::is_loopback_url(url))
            .await
        {
            Ok(client) => (*client).clone(),
            Err(_) => return false,
        }
    } else {
        IN_PROCESS.clone()
    };
    let client = HeadroomClient::with_http(url, "", engine, busbar_tokensaver::RTKConfig::default(), http)
        .compress_user_messages(user_messages);
    let Ok(raw) = serde_json::to_vec(body) else {
        return false;
    };
    let timeout = Duration::from_millis(timeout_ms as u64);
    let cancel = tokio_util::sync::CancellationToken::new();
    match client.compress(&raw, "", timeout, session_id, &cancel).await {
        Ok(outcome) if outcome.compressed => match serde_json::from_slice(&outcome.body) {
            Ok(next) => {
                *body = next;
                true
            }
            Err(_) => false,
        },
        _ => false,
    }
}
