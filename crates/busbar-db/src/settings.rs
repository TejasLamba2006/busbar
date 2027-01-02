//! Settings JSON row, scoped key/value data and cross-process upstream leases.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use busbar_core::{Error, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::{CachedSql, Db, SqlExt};

const SETTINGS_SELECT: &str = "SELECT data FROM settings WHERE id = 1";
static SETTINGS_WRITE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

/// Strategy values stored for one combo.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComboStrategy {
    pub strategy: String,
    pub sticky_limit: i64,
    pub judge_model: String,
    pub intent_model: String,
    pub intent_vocabulary: String,
    pub intent_members: String,
    pub weights: BTreeMap<String, i64>,
    pub first_token_timeout_ms: i64,
    pub first_token_grace_ms: Option<i64>,
    pub smart_policy: String,
    pub session_sticky: Option<bool>,
    pub confidence_threshold: Option<f64>,
    pub router_model: String,
    pub respect_stored_order: bool,
    pub fallback_combos: Vec<String>,
    pub budget_calls: i64,
    pub budget_window_ms: i64,
    pub context_window_mode: String,
    pub context_window: i64,
}

/// Default first-token grace in milliseconds.
pub const DEFAULT_FIRST_TOKEN_GRACE_MS: i64 = 300_000;
pub const BUDGET_CALLS_MAX: i64 = 1_000_000;
pub const TOTAL_REQUEST_TIMEOUT_SETTING: &str = "totalRequestTimeoutMs";
pub const DEFAULT_RATE_LIMIT_SECONDS: i64 = 60;
pub const RTK_DEFAULT_MAX_LINES: i64 = 250;
pub const RTK_DEFAULT_MAX_CHARS: i64 = 10 * 1024 * 1024;
pub const DEFAULT_SEMANTIC_CACHE_TTL: i64 = 1440;
pub const DEFAULT_SEMANTIC_CACHE_MAX_ENTRIES: i64 = 1000;
pub const DEFAULT_HEADROOM_TIMEOUT_MS: i64 = 3000;
pub const MAX_PROVIDER_RETRY_ATTEMPTS: i64 = 10;
pub const MAX_PROVIDER_RETRY_DELAY_MS: i64 = 60_000;
pub const MAX_PROVIDER_RETRY_BACKOFF: f64 = 10.0;

/// Operator's fallback limits for keys without an explicit limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimitDefaults {
    pub enabled: bool,
    pub rpm: i64,
    pub tpm: i64,
    pub concurrency: i64,
    pub per_ip_minute: i64,
    pub per_ip_hour: i64,
    pub per_ip_day: i64,
    pub per_ip_concurrency: i64,
    pub window_seconds: i64,
}

impl Default for RateLimitDefaults {
    fn default() -> Self {
        Self {
            enabled: false,
            rpm: 0,
            tpm: 0,
            concurrency: 0,
            per_ip_minute: 0,
            per_ip_hour: 0,
            per_ip_day: 0,
            per_ip_concurrency: 0,
            window_seconds: DEFAULT_RATE_LIMIT_SECONDS,
        }
    }
}

/// Effective values for one tag/model budget window.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetConfig {
    pub limit_micros: i64,
    pub period: String,
}

impl ComboStrategy {
    /// Resolve absent grace to upstream's five-minute default.
    pub fn first_token_grace(&self) -> i64 {
        self.first_token_grace_ms
            .unwrap_or(DEFAULT_FIRST_TOKEN_GRACE_MS)
    }
}

/// Busbar `parseRouterModels`: the stored `routerModel` is one id, a comma-separated list or an
/// array (read here as the joined string); blanks and duplicates are dropped.
pub fn parse_router_models(stored: &str) -> Vec<&str> {
    let mut models: Vec<&str> = Vec::new();
    for model in stored.split(',').map(str::trim) {
        if !model.is_empty() && !models.contains(&model) {
            models.push(model);
        }
    }
    models
}

/// Provider routing and proxy rotation settings.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderStrategy {
    pub proxy_pool_id: String,
    pub rotate_strategy: String,
    pub sticky_limit: i64,
    pub strict_model_assignment: bool,
    pub proxy_rotate_strategy: String,
    pub conn_rotate_strategy: String,
}

/// Input-modality adapter configuration.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapacityAdapterEntry {
    pub enabled: bool,
    pub round_robin: bool,
    pub models: Vec<String>,
}

/// Per-model request cap configuration.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerModelRateLimitSettings {
    pub enabled: Option<bool>,
    pub limit: i64,
    pub window_ms: i64,
    pub overrides: BTreeMap<String, PerModelRateLimitOverride>,
}

/// Provider- or model-specific request cap override.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PerModelRateLimitOverride {
    pub enabled: Option<bool>,
    pub limit: i64,
    pub window_ms: i64,
}

/// Operator-configured HTTP hook.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookConfig {
    pub url: String,
    pub timeout_ms: i64,
    pub blocking: bool,
}

/// Per-provider reasoning mode.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProviderThinking {
    pub mode: String,
}

/// User pricing overlay, rates per million tokens.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ModelPricing {
    pub input: f64,
    pub output: f64,
    pub cached: f64,
    pub reasoning: f64,
    pub cache_creation: f64,
}

/// Maximum permitted custom headers in a provider override.
pub const MAX_OVERRIDE_HEADERS: usize = 20;
/// Maximum permitted custom header value size in bytes.
pub const MAX_OVERRIDE_HEADER_VALUE_SIZE: usize = 8192;

/// One provider's optional request header overrides and retry policy.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderOverrides {
    pub headers: BTreeMap<String, String>,
    pub seat_budget_ms: i64,
    pub combo_member_attempt_cap: Option<i64>,
    pub retry_policy: Option<ProviderRetryPolicy>,
}

/// Transient upstream retry tuning.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRetryPolicy {
    pub attempts: i64,
    pub delay_ms: i64,
    pub backoff: f64,
    pub jitter: f64,
}

/// Tag or model spend ceiling.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagBudgetConfig {
    pub limit_micros: i64,
    pub period: String,
}

/// Named custom system prompt set.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemPromptPresetConfig {
    pub active: String,
    pub presets: Vec<SystemPromptPreset>,
}

/// One named system prompt.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SystemPromptPreset {
    pub name: String,
    pub system: String,
    pub pairs: Vec<SystemPromptPair>,
}

/// Example user/assistant messages for a prompt preset.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SystemPromptPair {
    pub user: String,
    pub assistant: String,
}

/// Scoped prompt style override.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CavemanScope {
    pub enabled: Option<bool>,
    pub level: String,
}

/// Webhook event selection. Missing credential masking means enabled.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookEventsConfig {
    pub usage: bool,
    pub quota: bool,
    pub error: bool,
    pub mask_credentials: Option<bool>,
}

impl WebhookEventsConfig {
    /// Check credential-masking setting using secure default-on semantics.
    pub fn masking_enabled(&self) -> bool {
        self.mask_credentials.unwrap_or(true)
    }
}

/// Additional routing and observability defaults used by the Go gateway.
impl SettingsData {
    /// Resolve effective Caveman configuration using model, key, then global precedence.
    pub fn caveman_scoped(&self, key_id: &str, model: &str) -> (bool, &str) {
        let (mut enabled, mut level) = (self.caveman_enabled, self.caveman_level.as_str());
        for scope in [
            self.model_scope(model),
            self.caveman_scopes.get(&format!("key:{key_id}")),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(value) = scope.enabled {
                enabled = value;
            }
            if !scope.level.is_empty() {
                level = &scope.level;
            }
        }
        (enabled, level)
    }

    fn model_scope(&self, model: &str) -> Option<&CavemanScope> {
        self.caveman_scopes.get(model).or_else(|| {
            self.caveman_scopes.iter().find_map(|(pattern, scope)| {
                pattern
                    .strip_suffix('*')
                    .filter(|prefix| !prefix.is_empty() && model.starts_with(prefix))
                    .map(|_| scope)
            })
        })
    }
}

/// Return parsed settings when JSON contains an object, false for invalid data.
pub fn parse_settings(raw_data: &str) -> Option<SettingsData> {
    let Value::Object(raw) = serde_json::from_str(raw_data).ok()? else {
        return None;
    };
    let mut settings = SettingsData::default();
    settings.apply(&raw);
    settings.raw = raw;
    Some(settings)
}

/// Typed settings fields consumed by request handling; unknown settings remain preserved in `raw`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsData {
    #[serde(skip_serializing, skip_deserializing)]
    pub raw: Map<String, Value>,
    pub rtk_enabled: bool,
    pub rtk_mode: String,
    pub rtk_intensity: String,
    pub rtk_max_lines: i64,
    pub rtk_max_chars: i64,
    pub rtk_deduplicate: bool,
    pub rtk_categories: BTreeMap<String, bool>,
    pub rtk_filters: BTreeMap<String, bool>,
    pub rtk_raw_retention: String,
    pub tag_budgets: BTreeMap<String, TagBudgetConfig>,
    pub model_budgets: BTreeMap<String, TagBudgetConfig>,
    pub caveman_enabled: bool,
    pub caveman_mode: String,
    pub caveman_level: String,
    pub caveman_auto_clarity: bool,
    pub caveman_language: String,
    pub caveman_input_mode: bool,
    pub caveman_preserve_keywords: String,
    pub caveman_scopes: BTreeMap<String, CavemanScope>,
    pub ponytail_enabled: bool,
    pub ponytail_level: String,
    pub adhd_enabled: bool,
    pub adhd_level: String,
    pub system_prompt_enabled: bool,
    pub system_prompt_prefix: String,
    pub system_prompt_suffix: String,
    pub system_prompt_presets: Option<SystemPromptPresetConfig>,
    pub headroom_url: String,
    pub headroom_enabled: bool,
    pub headroom_autostart: bool,
    pub headroom_engine: String,
    pub headroom_code_aware: bool,
    pub headroom_kompress: bool,
    pub rea_allow_enabled: bool,
    pub tool_dedup_enabled: bool,
    pub compact_enabled: bool,
    pub safe_cleanup_enabled: bool,
    pub headroom_timeout_ms: i64,
    pub prompt_cache_enabled: bool,
    pub prompt_templates_enabled: bool,
    pub semantic_cache_enabled: bool,
    pub semantic_cache_ttl: i64,
    pub semantic_cache_max_entries: i64,
    pub idempotency_window_ms: i64,
    pub claude_cache_ttl: String,
    pub auto_update: bool,
    pub fallback_strategy: String,
    pub sticky_round_robin_limit: i64,
    pub combo_strategy: String,
    pub combo_sticky_round_robin_limit: i64,
    pub force_fallback: bool,
    pub seat_attempt_budget_ms: i64,
    pub combo_member_attempt_cap: i64,
    pub total_request_timeout_ms: i64,
    pub combo_strategies: BTreeMap<String, ComboStrategy>,
    pub provider_strategies: BTreeMap<String, ProviderStrategy>,
    pub capacity_adapter: BTreeMap<String, CapacityAdapterEntry>,
    pub provider_overrides: BTreeMap<String, ProviderOverrides>,
    pub provider_thinking: BTreeMap<String, ProviderThinking>,
    pub per_model_rate_limit: Option<PerModelRateLimitSettings>,
    pub user_model_pricing: BTreeMap<String, BTreeMap<String, ModelPricing>>,
    pub enable_observability: bool,
    pub observability_mode: String,
    pub trace_tail_sampling_enabled: bool,
    pub trace_tail_sample_rate: Option<f64>,
    pub trace_tail_slow_ms: i64,
    pub retention_days: i64,
    pub max_request_records: i64,
    pub usage_history_retention_days: i64,
    pub uptime_kuma_enabled: bool,
    pub uptime_kuma_push_url: String,
    pub uptime_kuma_interval: i64,
    pub webhook_enabled: bool,
    pub webhook_url: String,
    pub webhook_secret: String,
    pub webhook_events: WebhookEventsConfig,
    pub app_name: String,
    pub app_logo_url: String,
    pub app_description: String,
    pub app_tagline: String,
    pub login_logo: String,
    pub tray_app_name: String,
    pub tray_icon: String,
    pub codex_plan_order_enabled: bool,
    pub codex_plan_order_tiers: Vec<String>,
    pub pre_call_hooks: Vec<HookConfig>,
    pub post_call_hooks: Vec<HookConfig>,
    pub stream_recovery_enabled: bool,
    pub stream_length_continuation_enabled: bool,
    pub budget_reservation_disabled: bool,
    pub auto_backup_enabled: bool,
    pub auto_backup_keep: i64,
    pub require_login: bool,
    pub session_timeout: String,
    /// Busbar's settings below; names and defaults are its `DEFAULT_SETTINGS`.
    pub observability_max_records: i64,
    pub observability_batch_size: i64,
    pub observability_flush_interval_ms: i64,
    /// KiB per stored JSON payload field.
    pub observability_max_json_size: i64,
    pub custom_prompt_enabled: bool,
    pub custom_prompt: String,
    pub headroom_compress_user_messages: bool,
    /// `off`, `auto` or `always`.
    pub claude_classifier_compat: String,
    pub web_search_route_model: String,
    pub web_search_fallback_provider: String,
    pub web_fetch_fallback_provider: String,
    pub server_port: i64,
    pub dns_tool_enabled: BTreeMap<String, bool>,
}

impl Default for SettingsData {
    fn default() -> Self {
        Self {
            raw: Map::new(),
            rtk_enabled: true,
            rtk_mode: "simple".into(),
            rtk_intensity: "standard".into(),
            rtk_max_lines: RTK_DEFAULT_MAX_LINES,
            rtk_max_chars: RTK_DEFAULT_MAX_CHARS,
            rtk_deduplicate: true,
            rtk_categories: ["git", "build", "test", "package", "docker", "system"]
                .into_iter()
                .map(|k| (k.into(), true))
                .collect(),
            rtk_filters: BTreeMap::new(),
            rtk_raw_retention: "never".into(),
            tag_budgets: BTreeMap::new(),
            model_budgets: BTreeMap::new(),
            caveman_enabled: false,
            caveman_mode: "simple".into(),
            caveman_level: "full".into(),
            caveman_auto_clarity: true,
            caveman_language: "en".into(),
            caveman_input_mode: false,
            caveman_preserve_keywords: String::new(),
            caveman_scopes: BTreeMap::new(),
            ponytail_enabled: false,
            ponytail_level: "full".into(),
            adhd_enabled: false,
            adhd_level: "full".into(),
            system_prompt_enabled: false,
            system_prompt_prefix: String::new(),
            system_prompt_suffix: String::new(),
            system_prompt_presets: None,
            headroom_url: "http://localhost:8787".into(),
            headroom_enabled: false,
            headroom_autostart: false,
            headroom_engine: "builtin".into(),
            headroom_code_aware: false,
            headroom_kompress: true,
            rea_allow_enabled: false,
            tool_dedup_enabled: false,
            compact_enabled: false,
            safe_cleanup_enabled: false,
            headroom_timeout_ms: DEFAULT_HEADROOM_TIMEOUT_MS,
            prompt_cache_enabled: false,
            prompt_templates_enabled: false,
            semantic_cache_enabled: false,
            semantic_cache_ttl: DEFAULT_SEMANTIC_CACHE_TTL,
            semantic_cache_max_entries: DEFAULT_SEMANTIC_CACHE_MAX_ENTRIES,
            idempotency_window_ms: 0,
            claude_cache_ttl: String::new(),
            auto_update: false,
            fallback_strategy: String::new(),
            sticky_round_robin_limit: 0,
            combo_strategy: String::new(),
            combo_sticky_round_robin_limit: 0,
            force_fallback: false,
            seat_attempt_budget_ms: 0,
            combo_member_attempt_cap: 0,
            total_request_timeout_ms: 0,
            combo_strategies: BTreeMap::new(),
            provider_strategies: BTreeMap::new(),
            capacity_adapter: [
                ("vision", true),
                ("pdf", false),
                ("audioInput", true),
                ("videoInput", false),
            ]
            .into_iter()
            .map(|(name, enabled)| {
                (
                    name.into(),
                    CapacityAdapterEntry {
                        enabled,
                        round_robin: false,
                        models: Vec::new(),
                    },
                )
            })
            .collect(),
            provider_overrides: BTreeMap::new(),
            provider_thinking: BTreeMap::new(),
            per_model_rate_limit: None,
            user_model_pricing: BTreeMap::new(),
            enable_observability: false,
            observability_mode: String::new(),
            trace_tail_sampling_enabled: false,
            trace_tail_sample_rate: None,
            trace_tail_slow_ms: 0,
            retention_days: 0,
            max_request_records: 0,
            usage_history_retention_days: 0,
            uptime_kuma_enabled: false,
            uptime_kuma_push_url: String::new(),
            uptime_kuma_interval: 0,
            webhook_enabled: false,
            webhook_url: String::new(),
            webhook_secret: String::new(),
            webhook_events: WebhookEventsConfig {
                mask_credentials: Some(true),
                ..WebhookEventsConfig::default()
            },
            app_name: String::new(),
            app_logo_url: String::new(),
            app_description: String::new(),
            app_tagline: String::new(),
            login_logo: String::new(),
            tray_app_name: String::new(),
            tray_icon: String::new(),
            codex_plan_order_enabled: false,
            codex_plan_order_tiers: Vec::new(),
            pre_call_hooks: Vec::new(),
            post_call_hooks: Vec::new(),
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            budget_reservation_disabled: false,
            auto_backup_enabled: true,
            auto_backup_keep: 7,
            require_login: true,
            session_timeout: "24h".into(),
            observability_max_records: 1000,
            observability_batch_size: 20,
            observability_flush_interval_ms: 5000,
            observability_max_json_size: 5,
            custom_prompt_enabled: false,
            custom_prompt: String::new(),
            headroom_compress_user_messages: false,
            claude_classifier_compat: "off".into(),
            web_search_route_model: String::new(),
            web_search_fallback_provider: String::new(),
            web_fetch_fallback_provider: String::new(),
            server_port: 20128,
            dns_tool_enabled: BTreeMap::new(),
        }
    }
}

/// Return Go-compatible default values for settings.
pub fn default_settings() -> SettingsData {
    SettingsData::default()
}

/// Validate and canonicalize provider header overrides using the Go trust-boundary rules.
pub fn normalize_provider_overrides(
    headers: &BTreeMap<String, String>,
) -> Result<Option<ProviderOverrides>> {
    if headers.is_empty() {
        return Ok(None);
    }
    if headers.len() > MAX_OVERRIDE_HEADERS {
        return Err(Error::BadRequest(format!(
            "too many headers (max {MAX_OVERRIDE_HEADERS})"
        )));
    }
    const BLOCKED: [&str; 7] = [
        "host",
        "content-length",
        "content-type",
        "connection",
        "transfer-encoding",
        "authorization",
        "cookie",
    ];
    let mut normalized = BTreeMap::new();
    let mut variants = BTreeMap::new();
    for (name, value) in headers {
        if name.is_empty() || !name.bytes().all(is_header_token_byte) {
            return Err(Error::BadRequest(format!("invalid header name: {name}")));
        }
        if BLOCKED.contains(&name.trim().to_ascii_lowercase().as_str()) {
            return Err(Error::BadRequest(format!("header not allowed: {name}")));
        }
        if value.len() > MAX_OVERRIDE_HEADER_VALUE_SIZE {
            return Err(Error::BadRequest(format!("header value too long: {name}")));
        }
        if value
            .bytes()
            .any(|byte| (byte < 0x20 && byte != b'\t') || byte == 0x7f)
        {
            return Err(Error::BadRequest(format!("invalid header value: {name}")));
        }
        let lower = name.to_ascii_lowercase();
        if variants.get(&lower).is_some_and(|prior| *prior != value) {
            return Err(Error::BadRequest(format!(
                "conflicting case-variant headers for {name}"
            )));
        }
        variants.insert(lower, value);
        let canonical_name = name
            .split('-')
            .map(|part| {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => {
                        first.to_ascii_uppercase().to_string()
                            + &chars.as_str().to_ascii_lowercase()
                    }
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join("-");
        normalized.insert(canonical_name, value.clone());
    }
    Ok(Some(ProviderOverrides {
        headers: normalized,
        ..ProviderOverrides::default()
    }))
}

fn is_header_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

/// Read settings row, using defaults when row is absent and preserving unknown JSON members.
pub fn get_settings(db: &Db) -> Result<SettingsData> {
    Ok(settings_from_raw(get_settings_raw(db)?))
}

/// The typed view of an already-read settings object.
pub fn settings_from_raw(raw: Map<String, Value>) -> SettingsData {
    let mut settings = SettingsData::default();
    settings.apply(&raw);
    settings.raw = raw;
    settings
}

impl SettingsData {
    fn apply(&mut self, raw: &Map<String, Value>) {
        macro_rules! bool_field {
            ($field:ident, $key:literal) => {
                if let Some(v) = raw.get($key).and_then(Value::as_bool) {
                    self.$field = v;
                }
            };
        }
        macro_rules! string_field {
            ($field:ident, $key:literal) => {
                if let Some(v) = raw
                    .get($key)
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                {
                    self.$field = v.to_owned();
                }
            };
        }
        macro_rules! positive_int {
            ($field:ident, $key:literal) => {
                if let Some(v) = settings_int(raw.get($key)).filter(|value| *value > 0) {
                    self.$field = v;
                }
            };
        }
        bool_field!(rtk_enabled, "rtkEnabled");
        string_field!(rtk_mode, "rtkMode");
        string_field!(rtk_intensity, "rtkIntensity");
        positive_int!(rtk_max_lines, "rtkMaxLines");
        positive_int!(rtk_max_chars, "rtkMaxChars");
        bool_field!(rtk_deduplicate, "rtkDeduplicate");
        string_field!(rtk_raw_retention, "rtkRawRetention");
        if let Some(values) = raw.get("rtkFilters").and_then(Value::as_object) {
            self.rtk_filters = values
                .iter()
                .filter_map(|(key, value)| value.as_bool().map(|flag| (key.clone(), flag)))
                .collect();
        }
        self.tag_budgets = parse_budgets(raw.get("tagBudgets"), true);
        self.model_budgets = parse_budgets(raw.get("modelBudgets"), false);
        if let Some(values) = raw.get("rtkCategories").and_then(Value::as_object) {
            self.rtk_categories = values
                .iter()
                .filter_map(|(k, v)| v.as_bool().map(|b| (k.clone(), b)))
                .collect();
        }
        bool_field!(caveman_enabled, "cavemanEnabled");
        string_field!(caveman_mode, "cavemanMode");
        string_field!(caveman_level, "cavemanLevel");
        bool_field!(caveman_auto_clarity, "cavemanAutoClarity");
        string_field!(caveman_language, "cavemanLanguage");
        bool_field!(caveman_input_mode, "cavemanInputMode");
        string_field!(caveman_preserve_keywords, "cavemanPreserveKeywords");
        self.caveman_scopes = parse_caveman_scopes(raw.get("cavemanScopes"));
        bool_field!(ponytail_enabled, "ponytailEnabled");
        string_field!(ponytail_level, "ponytailLevel");
        bool_field!(adhd_enabled, "adhdEnabled");
        string_field!(adhd_level, "adhdLevel");
        bool_field!(system_prompt_enabled, "systemPromptEnabled");
        bool_field!(rea_allow_enabled, "reaAllowEnabled");
        bool_field!(tool_dedup_enabled, "toolDedupEnabled");
        bool_field!(compact_enabled, "compactEnabled");
        bool_field!(safe_cleanup_enabled, "safeCleanupEnabled");
        string_field!(system_prompt_prefix, "systemPromptPrefix");
        string_field!(system_prompt_suffix, "systemPromptSuffix");
        self.system_prompt_presets = parse_system_prompt_presets(raw);
        if let Some(presets) = &self.system_prompt_presets
            && let Some(preset) = presets
                .presets
                .iter()
                .find(|preset| preset.name == presets.active)
        {
            self.system_prompt_prefix = preset.system.clone();
        }
        string_field!(headroom_url, "headroomUrl");
        bool_field!(headroom_enabled, "headroomEnabled");
        bool_field!(headroom_autostart, "headroomAutostart");
        bool_field!(headroom_code_aware, "headroomCodeAware");
        string_field!(headroom_engine, "headroomEngine");
        bool_field!(headroom_kompress, "headroomKompress");
        bool_field!(rea_allow_enabled, "reaAllowEnabled");
        bool_field!(tool_dedup_enabled, "toolDedupEnabled");
        bool_field!(compact_enabled, "compactEnabled");
        bool_field!(safe_cleanup_enabled, "safeCleanupEnabled");
        positive_int!(headroom_timeout_ms, "headroomTimeoutMs");
        bool_field!(prompt_cache_enabled, "promptCacheEnabled");
        bool_field!(prompt_templates_enabled, "promptTemplatesEnabled");
        bool_field!(semantic_cache_enabled, "semanticCacheEnabled");
        positive_int!(semantic_cache_ttl, "semanticCacheTTL");
        positive_int!(semantic_cache_max_entries, "semanticCacheMaxEntries");
        positive_int!(idempotency_window_ms, "idempotencyWindowMs");
        if let Some(value) = raw
            .get("claudeCacheTtl")
            .and_then(Value::as_str)
            .filter(|value| matches!(*value, "5m" | "1h"))
        {
            self.claude_cache_ttl = value.to_owned();
        }
        bool_field!(auto_update, "autoUpdate");
        string_field!(fallback_strategy, "fallbackStrategy");
        positive_int!(sticky_round_robin_limit, "stickyRoundRobinLimit");
        string_field!(combo_strategy, "comboStrategy");
        bool_field!(force_fallback, "forceFallback");
        positive_int!(combo_sticky_round_robin_limit, "comboStickyRoundRobinLimit");
        if let Some(v) = nonnegative_int(raw.get("seatAttemptBudgetMs")) {
            self.seat_attempt_budget_ms = v;
        }
        if let Some(v) = nonnegative_int(raw.get("comboMemberAttemptCap")) {
            self.combo_member_attempt_cap = v;
        }
        if let Some(v) = nonnegative_int(raw.get("totalRequestTimeoutMs")) {
            self.total_request_timeout_ms = v;
        }
        self.combo_strategies = parse_combo_strategies(raw.get("comboStrategies"));
        self.provider_strategies = parse_provider_strategies(raw.get("providerStrategies"));
        self.capacity_adapter = parse_capacity_adapters(raw.get("capacityAdapter"));
        self.provider_overrides = parse_provider_overrides(raw.get("providerOverrides"));
        self.provider_thinking = parse_provider_thinking(raw.get("providerThinking"));
        self.per_model_rate_limit = parse_per_model_rate_limit(raw.get("perModelRateLimit"));
        self.user_model_pricing = parse_user_model_pricing(raw.get("userModelPricing"));
        bool_field!(enable_observability, "enableObservability");
        if let Some(value) = raw.get("traceTailSamplingEnabled").and_then(Value::as_bool) {
            self.trace_tail_sampling_enabled = value;
        }
        self.trace_tail_sample_rate = raw
            .get("traceTailSampleRate")
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite());
        positive_int!(trace_tail_slow_ms, "traceTailSlowMs");
        string_field!(observability_mode, "observabilityMode");
        if let Some(v) = nonnegative_int(raw.get("retentionDays")) {
            self.retention_days = v;
        }
        positive_int!(max_request_records, "maxRequestRecords");
        if raw.contains_key("usageHistoryRetentionDays") {
            self.usage_history_retention_days =
                nonnegative_int(raw.get("usageHistoryRetentionDays")).unwrap_or_default();
        }
        bool_field!(stream_recovery_enabled, "streamRecoveryEnabled");
        bool_field!(uptime_kuma_enabled, "uptimeKumaEnabled");
        string_field!(uptime_kuma_push_url, "uptimeKumaPushUrl");
        positive_int!(uptime_kuma_interval, "uptimeKumaInterval");
        bool_field!(webhook_enabled, "webhookEnabled");
        if let Some(value) = raw.get("webhookUrl").and_then(Value::as_str) {
            self.webhook_url = value.to_owned();
        }
        if let Some(value) = raw.get("webhookSecret").and_then(Value::as_str) {
            self.webhook_secret = value.to_owned();
        }
        if let Some(events) = raw.get("webhookEvents").and_then(Value::as_object) {
            if let Some(value) = events.get("usage").and_then(Value::as_bool) {
                self.webhook_events.usage = value;
            }
            if let Some(value) = events.get("quota").and_then(Value::as_bool) {
                self.webhook_events.quota = value;
            }
            if let Some(value) = events.get("error").and_then(Value::as_bool) {
                self.webhook_events.error = value;
            }
            if let Some(value) = events.get("maskCredentials").and_then(Value::as_bool) {
                self.webhook_events.mask_credentials = Some(value);
            }
        }
        string_field!(app_name, "appName");
        string_field!(app_logo_url, "appLogoUrl");
        string_field!(app_description, "appDescription");
        string_field!(app_tagline, "appTagline");
        string_field!(login_logo, "loginLogo");
        string_field!(tray_app_name, "trayAppName");
        string_field!(tray_icon, "trayIcon");
        bool_field!(codex_plan_order_enabled, "codexPlanOrderEnabled");
        self.codex_plan_order_tiers = parse_plan_order(raw.get("codexPlanOrderTiers"));
        self.pre_call_hooks = parse_hooks(raw.get("preCallHooks"));
        self.post_call_hooks = parse_hooks(raw.get("postCallHooks"));
        bool_field!(
            stream_length_continuation_enabled,
            "streamLengthContinuationEnabled"
        );
        bool_field!(budget_reservation_disabled, "budgetReservationDisabled");
        bool_field!(auto_backup_enabled, "autoBackupEnabled");
        if let Some(value) = settings_int(raw.get("autoBackupKeep")).filter(|value| *value > 0) {
            self.auto_backup_keep = value;
        }
        if let Some(v) = raw.get("requireLogin").and_then(Value::as_bool) {
            self.require_login = v;
        }
        if let Some(value) = raw
            .get("sessionTimeout")
            .and_then(Value::as_str)
            .filter(|value| matches!(*value, "15m" | "1h" | "24h" | "7d" | "never"))
        {
            self.session_timeout = value.to_owned();
        }
        positive_int!(observability_max_records, "observabilityMaxRecords");
        positive_int!(observability_batch_size, "observabilityBatchSize");
        positive_int!(observability_flush_interval_ms, "observabilityFlushIntervalMs");
        positive_int!(observability_max_json_size, "observabilityMaxJsonSize");
        bool_field!(custom_prompt_enabled, "customPromptEnabled");
        string_field!(custom_prompt, "customPrompt");
        bool_field!(headroom_compress_user_messages, "headroomCompressUserMessages");
        string_field!(claude_classifier_compat, "claudeClassifierCompat");
        string_field!(web_search_route_model, "webSearchRouteModel");
        string_field!(web_search_fallback_provider, "webSearchFallbackProvider");
        string_field!(web_fetch_fallback_provider, "webFetchFallbackProvider");
        positive_int!(server_port, "serverPort");
        if let Some(values) = raw.get("dnsToolEnabled").and_then(Value::as_object) {
            self.dns_tool_enabled = values
                .iter()
                .filter_map(|(tool, on)| on.as_bool().map(|on| (tool.clone(), on)))
                .collect();
        }
    }

    /// Whether and how request details are stored.
    pub fn request_details(&self) -> RequestDetailPolicy {
        let env = std::env::var("ENABLE_REQUEST_LOGS").ok();
        let flag = self.raw.get("enableObservability").and_then(Value::as_bool);
        RequestDetailPolicy {
            enabled: env.map_or_else(|| flag.unwrap_or(false), |env| env.eq_ignore_ascii_case("true")),
            max_records: Some(self.observability_max_records),
            max_json_bytes: Some(usize::try_from(self.observability_max_json_size.saturating_mul(1024)).unwrap_or(usize::MAX)),
            batch: Some((
                usize::try_from(self.observability_batch_size).unwrap_or(1),
                Duration::from_millis(self.observability_flush_interval_ms.unsigned_abs()),
            )),
        }
    }
}

/// How request details are stored; `None` means no limit (or no delay for `batch`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RequestDetailPolicy {
    pub enabled: bool,
    pub max_records: Option<i64>,
    pub max_json_bytes: Option<usize>,
    pub batch: Option<(usize, Duration)>,
}

fn number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|n| n.is_finite())
}

fn int(value: Option<&Value>) -> Option<i64> {
    let value = number(value)?;
    (value >= i64::MIN as f64 && value < i64::MAX as f64).then_some(value as i64)
}

fn positive(value: Option<&Value>) -> Option<i64> {
    let number = number(value)?;
    (number > 0.0 && number < i64::MAX as f64 && number.fract() == 0.0).then_some(number as i64)
}

fn map_values(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

fn parse_budgets(value: Option<&Value>, normalize_key: bool) -> BTreeMap<String, TagBudgetConfig> {
    let mut result = BTreeMap::new();
    let Some(values) = map_values(value) else {
        return result;
    };
    for (key, value) in values {
        let normalized = if normalize_key {
            key.trim().to_lowercase()
        } else {
            key.trim().to_owned()
        };
        let Some(entry) = value.as_object() else {
            continue;
        };
        let Some(limit_micros) = positive(entry.get("limitMicros")) else {
            continue;
        };
        let period = entry
            .get("period")
            .and_then(Value::as_str)
            .map(|v| v.trim().to_lowercase())
            .unwrap_or_default();
        if !normalized.is_empty() {
            result.insert(
                normalized,
                TagBudgetConfig {
                    limit_micros,
                    period,
                },
            );
        }
    }
    result
}

fn parse_caveman_scopes(value: Option<&Value>) -> BTreeMap<String, CavemanScope> {
    let mut result = BTreeMap::new();
    let Some(values) = map_values(value) else {
        return result;
    };
    for (key, value) in values {
        let Some(entry) = value.as_object() else {
            continue;
        };
        let scope = CavemanScope {
            enabled: entry.get("enabled").and_then(Value::as_bool),
            level: entry
                .get("level")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        };
        if scope.enabled.is_some() || !scope.level.is_empty() {
            result.insert(key.clone(), scope);
        }
    }
    result
}

fn parse_system_prompt_presets(raw: &Map<String, Value>) -> Option<SystemPromptPresetConfig> {
    let cfg = raw.get("systemPromptPresets")?.as_object()?;
    let active = cfg
        .get("active")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let mut presets = Vec::new();
    for item in cfg
        .get("presets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(entry) = item.as_object() else {
            continue;
        };
        let name = entry
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        if name.is_empty() {
            continue;
        }
        let mut pairs = Vec::new();
        let mut valid = true;
        for pair in entry
            .get("pairs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(pair) = pair.as_object() else {
                valid = false;
                break;
            };
            let user = pair
                .get("user")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            let assistant = pair
                .get("assistant")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            if user.is_empty() || assistant.is_empty() {
                valid = false;
                break;
            }
            pairs.push(SystemPromptPair {
                user: user.into(),
                assistant: assistant.into(),
            });
        }
        if !valid {
            continue;
        }
        presets.push(SystemPromptPreset {
            name,
            system: entry
                .get("system")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
            pairs,
        });
    }
    if presets.is_empty() {
        return None;
    }
    if let Some(legacy) = raw
        .get("systemPromptPrefix")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        for preset in &mut presets {
            if preset.name == active {
                preset.system = legacy.to_owned();
            }
        }
    }
    Some(SystemPromptPresetConfig { active, presets })
}

fn parse_combo_strategies(value: Option<&Value>) -> BTreeMap<String, ComboStrategy> {
    let mut result = BTreeMap::new();
    let Some(values) = map_values(value) else {
        return result;
    };
    for (key, value) in values {
        let Some(entry) = value.as_object() else {
            continue;
        };
        let get_string = |name: &str| {
            entry
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let strategy = if get_string("strategy").is_empty() {
            get_string("fallbackStrategy")
        } else {
            get_string("strategy")
        };
        let sticky = positive(entry.get("stickyLimit"))
            .or_else(|| positive(entry.get("stickyRoundRobinLimit")))
            .unwrap_or_default();
        let weights = entry
            .get("weights")
            .and_then(Value::as_object)
            .map(|weights| {
                weights
                    .iter()
                    .filter_map(|(key, value)| {
                        int(Some(value))
                            .filter(|v| (0..=1000).contains(v))
                            .map(|v| (key.clone(), v))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let timeout = positive(entry.get("firstTokenTimeoutMs"))
            .filter(|v| *v <= i64::MAX / 1_000_000)
            .unwrap_or_default();
        let grace = number(entry.get("firstTokenGraceMs"))
            .filter(|value| {
                value.fract() == 0.0 && *value >= 0.0 && *value <= (i64::MAX / 1_000_000) as f64
            })
            .map(|value| value as i64);
        let confidence = number(entry.get("confidenceThreshold")).filter(|v| *v > 0.0);
        let fallbacks = entry
            .get("fallbackCombos")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
            .collect();
        let calls = positive(entry.get("budgetCalls"))
            .filter(|v| *v <= BUDGET_CALLS_MAX)
            .unwrap_or_default();
        let window = positive(entry.get("budgetWindowMs"))
            .filter(|v| *v <= i64::MAX / 1_000_000)
            .unwrap_or_default();
        let mode = get_string("contextWindowMode");
        let mode = if matches!(mode.as_str(), "min" | "max" | "custom") {
            mode
        } else {
            String::new()
        };
        let context_window = positive(entry.get("contextWindow")).unwrap_or_default();
        result.insert(
            key.clone(),
            ComboStrategy {
                strategy,
                sticky_limit: sticky,
                judge_model: get_string("judgeModel"),
                intent_model: get_string("intentModel"),
                intent_vocabulary: get_string("intentVocabulary"),
                intent_members: get_string("intentMembers"),
                weights,
                first_token_timeout_ms: timeout,
                first_token_grace_ms: grace,
                smart_policy: get_string("smartPolicy"),
                session_sticky: entry.get("sessionSticky").and_then(Value::as_bool),
                confidence_threshold: confidence,
                router_model: entry
                    .get("routerModel")
                    .and_then(Value::as_array)
                    .map_or_else(
                        || get_string("routerModel"),
                        |list| list.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(","),
                    ),
                respect_stored_order: entry
                    .get("respectStoredOrder")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                fallback_combos: fallbacks,
                budget_calls: calls,
                budget_window_ms: window,
                context_window_mode: mode,
                context_window,
            },
        );
    }
    result
}

fn parse_provider_strategies(value: Option<&Value>) -> BTreeMap<String, ProviderStrategy> {
    let mut result = BTreeMap::new();
    let Some(values) = map_values(value) else {
        return result;
    };
    for (key, value) in values {
        let Some(entry) = value.as_object() else {
            continue;
        };
        let get_string = |name: &str| {
            entry
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let proxy_rotation = get_string("rotateStrategy");
        let fallback_rotation = get_string("fallbackStrategy");
        let rotate = if proxy_rotation.is_empty() {
            fallback_rotation.clone()
        } else {
            proxy_rotation.clone()
        };
        let sticky = positive(entry.get("stickyLimit"))
            .or_else(|| positive(entry.get("stickyRoundRobinLimit")))
            .unwrap_or_default();
        result.insert(
            key.clone(),
            ProviderStrategy {
                proxy_pool_id: get_string("proxyPoolId"),
                rotate_strategy: rotate,
                sticky_limit: sticky,
                strict_model_assignment: entry
                    .get("strictModelAssignment")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                proxy_rotate_strategy: proxy_rotation,
                conn_rotate_strategy: fallback_rotation,
            },
        );
    }
    result
}

fn parse_provider_thinking(value: Option<&Value>) -> BTreeMap<String, ProviderThinking> {
    let mut result = BTreeMap::new();
    let Some(values) = map_values(value) else {
        return result;
    };
    for (key, value) in values {
        let Some(mode) = value.get("mode").and_then(Value::as_str) else {
            continue;
        };
        let mode = mode.trim().to_lowercase();
        if matches!(
            mode.as_str(),
            "auto"
                | "on"
                | "off"
                | "none"
                | "minimal"
                | "low"
                | "medium"
                | "high"
                | "xhigh"
                | "max"
        ) {
            result.insert(key.clone(), ProviderThinking { mode });
        }
    }
    result
}

fn parse_capacity_adapters(value: Option<&Value>) -> BTreeMap<String, CapacityAdapterEntry> {
    let mut result = BTreeMap::new();
    let Some(values) = map_values(value) else {
        return result;
    };
    for (key, value) in values {
        let Some(entry) = value.as_object() else {
            continue;
        };
        let models = entry
            .get("models")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| match s {
                "oc/mimo-v2.5-free" => "oc/mimo-v2.6-flash-free".into(),
                _ => s.into(),
            })
            .collect();
        result.insert(
            key.clone(),
            CapacityAdapterEntry {
                enabled: entry
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                round_robin: entry
                    .get("roundRobin")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                models,
            },
        );
    }
    result
}

fn parse_provider_overrides(value: Option<&Value>) -> BTreeMap<String, ProviderOverrides> {
    let mut result = BTreeMap::new();
    let Some(values) = map_values(value) else {
        return result;
    };
    for (key, value) in values {
        let Some(entry) = value.as_object() else {
            continue;
        };
        let headers = entry
            .get("headers")
            .and_then(Value::as_object)
            .map(|values| {
                values
                    .iter()
                    .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        let seat_budget_ms = int(entry.get("seatBudgetMs"))
            .filter(|v| *v >= 0)
            .unwrap_or_default();
        let cap = int(entry.get("comboMemberAttemptCap")).map(|value| value.max(0));
        let retry_policy = parse_retry_policy(entry.get("retryPolicy"));
        result.insert(
            key.clone(),
            ProviderOverrides {
                headers,
                seat_budget_ms,
                combo_member_attempt_cap: cap,
                retry_policy,
            },
        );
    }
    result
}

fn parse_retry_policy(value: Option<&Value>) -> Option<ProviderRetryPolicy> {
    let entry = value?.as_object()?;
    let policy = ProviderRetryPolicy {
        attempts: number(entry.get("attempts"))
            .map(|v| v.clamp(0.0, MAX_PROVIDER_RETRY_ATTEMPTS as f64) as i64)
            .unwrap_or_default(),
        delay_ms: number(entry.get("delayMs"))
            .map(|v| v.clamp(0.0, MAX_PROVIDER_RETRY_DELAY_MS as f64) as i64)
            .unwrap_or_default(),
        backoff: number(entry.get("backoff"))
            .map(|v| v.clamp(0.0, MAX_PROVIDER_RETRY_BACKOFF))
            .unwrap_or_default(),
        jitter: number(entry.get("jitter"))
            .map(|v| v.clamp(0.0, 1.0))
            .unwrap_or_default(),
    };
    (policy != ProviderRetryPolicy::default()).then_some(policy)
}

fn parse_per_model_rate_limit(value: Option<&Value>) -> Option<PerModelRateLimitSettings> {
    let entry = value?.as_object()?;
    let overrides = entry
        .get("overrides")
        .and_then(Value::as_object)
        .map(|values| {
            values
                .iter()
                .filter_map(|(key, value)| {
                    let entry = value.as_object()?;
                    Some((
                        key.clone(),
                        PerModelRateLimitOverride {
                            enabled: entry.get("enabled").and_then(Value::as_bool),
                            limit: int(entry.get("limit"))
                                .filter(|v| *v >= 0)
                                .unwrap_or_default(),
                            window_ms: int(entry.get("windowMs"))
                                .filter(|v| *v >= 0)
                                .unwrap_or_default(),
                        },
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    Some(PerModelRateLimitSettings {
        enabled: entry.get("enabled").and_then(Value::as_bool),
        limit: int(entry.get("limit")).unwrap_or_default(),
        window_ms: int(entry.get("windowMs")).unwrap_or_default(),
        overrides,
    })
}

fn parse_user_model_pricing(
    value: Option<&Value>,
) -> BTreeMap<String, BTreeMap<String, ModelPricing>> {
    let mut result = BTreeMap::new();
    let Some(providers) = map_values(value) else {
        return result;
    };
    for (provider, models) in providers {
        let Some(models) = models.as_object() else {
            continue;
        };
        let mut parsed = BTreeMap::new();
        for (model, value) in models {
            let Some(entry) = value.as_object() else {
                continue;
            };
            let pricing = ModelPricing {
                input: number(entry.get("input")).unwrap_or_default(),
                output: number(entry.get("output")).unwrap_or_default(),
                cached: number(entry.get("cached")).unwrap_or_default(),
                cache_creation: number(entry.get("cache_creation")).unwrap_or_default(),
                reasoning: 0.0,
            };
            if [
                entry.get("input"),
                entry.get("output"),
                entry.get("cached"),
                entry.get("cache_creation"),
            ]
            .iter()
            .any(|value| value.and_then(Value::as_f64).is_some())
            {
                parsed.insert(model.clone(), pricing);
            }
        }
        if !parsed.is_empty() {
            result.insert(provider.clone(), parsed);
        }
    }
    result
}

fn parse_hooks(value: Option<&Value>) -> Vec<HookConfig> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|value| {
            let entry = value.as_object()?;
            let url = entry.get("url").and_then(Value::as_str)?.to_owned();
            if url.is_empty() {
                return None;
            }
            Some(HookConfig {
                url,
                timeout_ms: positive(entry.get("timeoutMs")).unwrap_or_default(),
                blocking: entry
                    .get("blocking")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })
        })
        .collect()
}

fn parse_plan_order(value: Option<&Value>) -> Vec<String> {
    let mut values = BTreeSet::new();
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|value| {
            let value = value.trim().to_lowercase();
            (matches!(
                value.as_str(),
                "free" | "plus" | "pro" | "team" | "enterprise" | "edu" | "go"
            ) && values.insert(value.clone()))
            .then_some(value)
        })
        .collect()
}

fn settings_int(value: Option<&Value>) -> Option<i64> {
    let n = value?.as_f64()?;
    if !n.is_finite() {
        return None;
    }
    Some(if n > 0.0 && n < i64::MAX as f64 {
        n as i64
    } else {
        0
    })
}

fn nonnegative_int(value: Option<&Value>) -> Option<i64> {
    let n = value?.as_f64()?;
    if n.is_finite() && n >= 0.0 && n < i64::MAX as f64 {
        Some(n as i64)
    } else {
        None
    }
}

/// Read raw settings object; absent rows and empty strings read as empty object.
fn decode_settings_object(raw: &str) -> Result<Map<String, Value>> {
    serde_json::from_str::<Value>(raw)
        .map_err(|error| Error::Db(format!("unmarshal settings data: {error}")))?
        .as_object()
        .cloned()
        .ok_or_else(|| Error::BadRequest("settings data is not a JSON object".into()))
}

pub fn get_settings_raw(db: &Db) -> Result<Map<String, Value>> {
    db.note_read(crate::ReadKind::SettingsRow);
    db.with(|conn| {
        let raw = conn
            .query_row_cached(SETTINGS_SELECT, [], |row| row.get::<_, String>(0))
            .optional()
            .db()?;
        match raw {
            None => Ok(Map::new()),
            Some(data) if data.is_empty() => Ok(Map::new()),
            Some(data) => decode_settings_object(&data),
        }
    })
}

/// Merge top-level settings members, preserving every key not explicitly patched.
pub fn patch_settings(db: &Db, updates: &Map<String, Value>) -> Result<()> {
    update_settings(db, |existing| {
        for (key, value) in updates {
            existing.insert(key.clone(), value.clone());
        }
        Ok(())
    })
}

fn update_settings(
    db: &Db,
    merge: impl FnOnce(&mut Map<String, Value>) -> Result<()>,
) -> Result<()> {
    update_settings_with(db, |_, existing| merge(existing))
}

/// [`update_settings`] for a change that writes other rows in the same transaction.
pub(crate) fn update_settings_with(
    db: &Db,
    merge: impl FnOnce(&Connection, &mut Map<String, Value>) -> Result<()>,
) -> Result<()> {
    let _guard = SETTINGS_WRITE_LOCK
        .lock()
        .map_err(|_| Error::Internal("settings write lock poisoned".into()))?;
    db.with(|conn| {
        let tx = conn.unchecked_transaction().db()?;
        let data = tx.query_row(SETTINGS_SELECT, [], |row| row.get::<_, String>(0)).optional().db()?;
        let mut existing = match data {
            Some(raw) if !raw.is_empty() => decode_settings_object(&raw)?,
            _ => Map::new(),
        };
        merge(&tx, &mut existing)?;
        let encoded = serde_json::to_string(&existing).map_err(|e| Error::Db(e.to_string()))?;
        tx.execute("INSERT INTO settings (id, data) VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET data = excluded.data", [&encoded]).db()?;
        tx.commit().db()?;
        busbar_core::outbound_proxy::apply_settings(&existing);
        Ok(())
    })
}

/// Get one provider override including retry tuning.
pub fn get_provider_override(db: &Db, provider: &str) -> Result<Option<ProviderOverrides>> {
    Ok(get_settings(db)?.provider_overrides.remove(provider))
}

/// Set or clear only one provider's request headers, preserving adjacent settings.
pub fn set_provider_override(
    db: &Db,
    provider: &str,
    override_value: Option<&ProviderOverrides>,
) -> Result<()> {
    update_settings(db, |root| {
        let all = root
            .entry("providerOverrides")
            .or_insert_with(|| Value::Object(Map::new()));
        if !all.is_object() {
            *all = Value::Object(Map::new());
        }
        let providers = all
            .as_object_mut()
            .ok_or_else(|| Error::BadRequest("providerOverrides is not an object".into()))?;
        let existing = providers
            .entry(provider.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !existing.is_object() {
            *existing = Value::Object(Map::new());
        }
        let entry = existing
            .as_object_mut()
            .ok_or_else(|| Error::BadRequest("provider override is not an object".into()))?;
        match override_value {
            Some(value) if !value.headers.is_empty() => {
                let headers = serde_json::to_value(&value.headers).map_err(Error::Json)?;
                entry.insert("headers".into(), headers);
            }
            _ => {
                entry.remove("headers");
            }
        }
        if entry.is_empty() {
            providers.remove(provider);
        }
        if providers.is_empty() {
            root.insert("providerOverrides".into(), Value::Null);
        }
        Ok(())
    })
}

/// Update provider rotation while retaining unknown members and sibling settings.
pub fn set_provider_strategy(db: &Db, provider: &str, strategy: &ProviderStrategy) -> Result<()> {
    patch_nested_entry(db, "providerStrategies", provider, |entry| {
        if !strategy.proxy_pool_id.is_empty() {
            entry.insert(
                "proxyPoolId".into(),
                Value::String(strategy.proxy_pool_id.clone()),
            );
        }
        if !strategy.rotate_strategy.is_empty() {
            entry.insert(
                "rotateStrategy".into(),
                Value::String(strategy.rotate_strategy.clone()),
            );
            entry.insert(
                "fallbackStrategy".into(),
                Value::String(strategy.rotate_strategy.clone()),
            );
        }
        if strategy.sticky_limit > 0 {
            entry.insert("stickyLimit".into(), Value::from(strategy.sticky_limit));
            entry.insert(
                "stickyRoundRobinLimit".into(),
                Value::from(strategy.sticky_limit),
            );
        }
        entry.insert(
            "strictModelAssignment".into(),
            Value::Bool(strategy.strict_model_assignment),
        );
    })
}

/// Sets a combo's strategy where the dashboard keeps it; `None` goes back to the global one.
pub fn choose_combo_strategy(db: &Db, combo: &str, strategy: Option<&str>) -> Result<()> {
    patch_nested_entry(db, "comboStrategies", combo, |entry| {
        // An older `strategy` key would win over the one the dashboard writes.
        entry.remove("strategy");
        match strategy {
            Some(strategy) => entry.insert("fallbackStrategy".into(), strategy.into()),
            None => entry.remove("fallbackStrategy"),
        };
    })
}

/// Update combo strategy without replacing unrelated stored settings.
pub fn set_combo_strategy(db: &Db, combo: &str, strategy: &ComboStrategy) -> Result<()> {
    update_settings(db, |root| {
        let all = root
            .entry("comboStrategies")
            .or_insert_with(|| Value::Object(Map::new()));
        if !all.is_object() {
            *all = Value::Object(Map::new());
        }
        let combos = all
            .as_object_mut()
            .ok_or_else(|| Error::BadRequest("comboStrategies is not an object".into()))?;
        let value = combos
            .entry(combo.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !value.is_object() {
            *value = Value::Object(Map::new());
        }
        let entry = value
            .as_object_mut()
            .ok_or_else(|| Error::BadRequest("combo strategy is not an object".into()))?;
        if !strategy.strategy.is_empty() {
            entry.insert("strategy".into(), Value::String(strategy.strategy.clone()));
            entry.insert(
                "fallbackStrategy".into(),
                Value::String(strategy.strategy.clone()),
            );
        }
        if strategy.sticky_limit > 0 {
            entry.insert("stickyLimit".into(), Value::from(strategy.sticky_limit));
            entry.insert(
                "stickyRoundRobinLimit".into(),
                Value::from(strategy.sticky_limit),
            );
        }
        if !strategy.judge_model.is_empty() {
            entry.insert(
                "judgeModel".into(),
                Value::String(strategy.judge_model.clone()),
            );
        }
        if strategy.first_token_timeout_ms > 0 {
            entry.insert(
                "firstTokenTimeoutMs".into(),
                Value::from(strategy.first_token_timeout_ms),
            );
        }
        if !strategy.fallback_combos.is_empty() {
            entry.insert(
                "fallbackCombos".into(),
                serde_json::to_value(&strategy.fallback_combos)?,
            );
        }
        if !strategy.intent_model.is_empty() {
            entry.insert(
                "intentModel".into(),
                Value::String(strategy.intent_model.clone()),
            );
        }
        if !strategy.intent_vocabulary.is_empty() {
            entry.insert(
                "intentVocabulary".into(),
                Value::String(strategy.intent_vocabulary.clone()),
            );
        }
        if !strategy.intent_members.is_empty() {
            entry.insert(
                "intentMembers".into(),
                Value::String(strategy.intent_members.clone()),
            );
        }
        if !strategy.context_window_mode.is_empty() {
            entry.insert(
                "contextWindowMode".into(),
                Value::String(strategy.context_window_mode.clone()),
            );
        }
        if strategy.context_window > 0 {
            entry.insert("contextWindow".into(), Value::from(strategy.context_window));
        }
        if strategy.strategy == "fallback"
            && strategy.judge_model.is_empty()
            && strategy.fallback_combos.is_empty()
            && entry.len() <= 2
        {
            combos.remove(combo);
        }
        Ok(())
    })
}

fn patch_nested_entry(
    db: &Db,
    section: &str,
    key: &str,
    merge: impl FnOnce(&mut Map<String, Value>),
) -> Result<()> {
    update_settings(db, |root| {
        let section_value = root
            .entry(section.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !section_value.is_object() {
            *section_value = Value::Object(Map::new());
        }
        let values = section_value
            .as_object_mut()
            .ok_or_else(|| Error::BadRequest("settings section is not an object".into()))?;
        let entry = values
            .entry(key.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        let entry = entry
            .as_object_mut()
            .ok_or_else(|| Error::BadRequest("settings entry is not an object".into()))?;
        merge(entry);
        Ok(())
    })
}

/// Read global request rate-limit defaults; database errors leave limits disabled.
pub fn get_rate_limit_defaults(db: &Db) -> RateLimitDefaults {
    let Ok(raw) = get_settings_raw(db) else {
        return RateLimitDefaults::default();
    };
    RateLimitDefaults {
        enabled: raw
            .get("rateLimitEnabled")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        rpm: settings_int(raw.get("defaultRpm")).unwrap_or_default(),
        tpm: settings_int(raw.get("defaultTpm")).unwrap_or_default(),
        concurrency: settings_int(raw.get("defaultConcurrency")).unwrap_or_default(),
        per_ip_minute: settings_int(raw.get("perIpRpm")).unwrap_or_default(),
        per_ip_hour: settings_int(raw.get("perIpRph")).unwrap_or_default(),
        per_ip_day: settings_int(raw.get("perIpRpd")).unwrap_or_default(),
        per_ip_concurrency: settings_int(raw.get("perIpConcurrency")).unwrap_or_default(),
        window_seconds: settings_int(raw.get("rateWindowSeconds"))
            .filter(|v| *v > 0)
            .unwrap_or(DEFAULT_RATE_LIMIT_SECONDS),
    }
}

/// Persist global request rate-limit defaults while retaining other settings.
pub fn set_rate_limit_defaults(db: &Db, defaults: RateLimitDefaults) -> Result<()> {
    let updates = serde_json::to_value(defaults).map_err(Error::Json)?;
    let updates = updates.as_object().cloned().ok_or_else(|| {
        Error::Internal("rate-limit defaults did not serialize to an object".into())
    })?;
    let mut keys = Map::new();
    for (source, target) in [
        ("enabled", "rateLimitEnabled"),
        ("rpm", "defaultRpm"),
        ("tpm", "defaultTpm"),
        ("concurrency", "defaultConcurrency"),
        ("perIpMinute", "perIpRpm"),
        ("perIpHour", "perIpRph"),
        ("perIpDay", "perIpRpd"),
        ("perIpConcurrency", "perIpConcurrency"),
        ("windowSeconds", "rateWindowSeconds"),
    ] {
        if let Some(value) = updates.get(source) {
            keys.insert(target.into(), value.clone());
        }
    }
    patch_settings(db, &keys)
}

impl SettingsData {
    /// Whether request guardrails are enabled; absent and unrecognised values default on, so a
    /// configured policy is never ignored because the switch was never written.
    pub fn guardrails_enabled(&self) -> bool {
        match self.raw.get("guardrailsEnabled") {
            Some(Value::Bool(value)) => *value,
            Some(Value::String(value)) => !matches!(value.as_str(), "false" | "0"),
            _ => true,
        }
    }
}

/// Update raw top-level settings using Go-compatible merge semantics.
pub fn update_settings_raw(db: &Db, updates: &Map<String, Value>) -> Result<()> {
    patch_settings(db, updates)
}

/// Replace the settings row with provided JSON object.
pub fn write_settings(db: &Db, settings: &Map<String, Value>) -> Result<()> {
    let _guard = SETTINGS_WRITE_LOCK
        .lock()
        .map_err(|_| Error::Internal("settings write lock poisoned".into()))?;
    db.with(|conn| {
        let encoded = serde_json::to_string(settings).map_err(|e| Error::Db(e.to_string()))?;
        conn.execute("INSERT INTO settings (id, data) VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET data = excluded.data", [&encoded]).db()?;
        busbar_core::outbound_proxy::apply_settings(settings);
        Ok(())
    })
}

/// Scopes whose keys are provider ids, which Busbar may have stored under its own spelling
/// (see `repo::provider_ids`).
fn provider_keyed(scope: &str) -> bool {
    scope == "disabledModels" || scope.starts_with("disabledModels:")
}

/// Whether two keys of a [`provider_keyed`] scope name one provider: `brx` and `bedrock-xai`.
fn same_provider(a: &str, b: &str) -> bool {
    let id = |key| busbar_providers::registry::resolve_alias(crate::repo::canonical_provider(key));
    a == b || id(a) == id(b)
}

/// The rows of one provider, whichever of its names they were written under.
fn provider_rows(conn: &Connection, scope: &str, provider: &str) -> Result<Vec<(String, String)>> {
    let mut statement = conn
        .prepare_cached("SELECT key,value FROM kv WHERE scope=?1 ORDER BY key")
        .db()?;
    let rows = statement
        .query_map([scope], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .db()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .db()?;
    Ok(rows.into_iter().filter(|(key, _)| same_provider(key, provider)).collect())
}

/// The model lists of one provider as one list; a single row is returned as stored.
fn merge_model_lists<'a>(values: impl IntoIterator<Item = &'a str>) -> String {
    let values: Vec<_> = values.into_iter().collect();
    if let [] | [_] = values[..] {
        return values.concat();
    }
    let mut merged = Vec::<String>::new();
    for value in values {
        for model in serde_json::from_str::<Vec<String>>(value).unwrap_or_default() {
            if !merged.contains(&model) {
                merged.push(model);
            }
        }
    }
    serde_json::json!(merged).to_string()
}

/// Get one scoped KV value; missing keys return empty string.
pub fn get_kv(db: &Db, scope: &str, key: &str) -> Result<String> {
    db.with(|conn| {
        if provider_keyed(scope) {
            let rows = provider_rows(conn, scope, key)?;
            return Ok(merge_model_lists(rows.iter().map(|(_, value)| value.as_str())));
        }
        conn.query_row(
            "SELECT value FROM kv WHERE scope=?1 AND key=?2",
            params![scope, key],
            |row| row.get(0),
        )
        .optional()
        .db()
        .map(|v: Option<String>| v.unwrap_or_default())
    })
}

/// Insert or replace one scoped KV value. A provider row Busbar stored under its own id stays there,
/// and rows under the provider's other names go: they would keep a model off that was switched on.
pub fn set_kv(db: &Db, scope: &str, key: &str, value: &str) -> Result<()> {
    const UPSERT: &str = "INSERT INTO kv(scope,key,value) VALUES(?1,?2,?3) ON CONFLICT(scope,key) DO UPDATE SET value=excluded.value";
    db.with(|conn| {
        if !provider_keyed(scope) {
            return conn.execute(UPSERT, params![scope, key, value]).db().map(|_| ());
        }
        let tx = conn.unchecked_transaction().db()?;
        let stored = provider_rows(&tx, scope, key)?;
        let [ours, busbar] = crate::repo::stored_provider_ids(key);
        let has = |name: &str| stored.iter().any(|(key, _)| key == name);
        let key = if has(busbar) && !has(ours) { busbar } else { ours };
        for (other, _) in stored.iter().filter(|(stored, _)| stored != key) {
            tx.execute("DELETE FROM kv WHERE scope=?1 AND key=?2", params![scope, other]).db()?;
        }
        tx.execute(UPSERT, params![scope, key, value]).db()?;
        tx.commit().db()
    })
}

/// Remove one scoped KV value.
pub fn delete_kv(db: &Db, scope: &str, key: &str) -> Result<()> {
    db.with(|conn| {
        let delete = |key: &str| {
            conn.execute("DELETE FROM kv WHERE scope=?1 AND key=?2", params![scope, key]).db().map(|_| ())
        };
        if !provider_keyed(scope) {
            return delete(key);
        }
        provider_rows(conn, scope, key)?.iter().try_for_each(|(key, _)| delete(key))
    })
}

/// List every key/value pair in one scope. Rows of one provider under several names all carry the
/// whole list, so a reader that knows one name misses nothing.
pub fn list_kv(db: &Db, scope: &str) -> Result<BTreeMap<String, String>> {
    let rows = db.with(|conn| {
        let mut statement = conn
            .prepare_cached("SELECT key,value FROM kv WHERE scope=?1 ORDER BY key")
            .db()?;
        let rows = statement
            .query_map([scope], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .db()?;
        rows.collect::<rusqlite::Result<BTreeMap<_, _>>>().db()
    })?;
    if !provider_keyed(scope) {
        return Ok(rows);
    }
    Ok(rows
        .keys()
        .map(|key| {
            let same = rows.iter().filter(|(other, _)| same_provider(key, other));
            (
                crate::repo::canonical_provider(key).to_owned(),
                merge_model_lists(same.map(|(_, value)| value.as_str())),
            )
        })
        .collect())
}

/// One cross-process upstream lease; expired records are treated as absent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    pub scope: String,
    pub key: String,
    pub value: String,
    pub expires_at: DateTime<Utc>,
}

/// Read a non-expired lease.
pub fn read_lease(db: &Db, scope: &str, key: &str) -> Result<Option<Lease>> {
    db.with(|conn| {
        let row = conn
            .query_row(
                "SELECT value, expires_at FROM upstream_leases WHERE scope=?1 AND key=?2",
                params![scope, key],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .db()?;
        let Some((value, expires)) = row else {
            return Ok(None);
        };
        let expires_at = DateTime::parse_from_rfc3339(&expires)
            .map_err(|e| Error::Db(format!("read lease {scope}/{key}: bad expires_at: {e}")))?
            .with_timezone(&Utc);
        if expires_at <= Utc::now() {
            return Ok(None);
        }
        Ok(Some(Lease {
            scope: scope.into(),
            key: key.into(),
            value,
            expires_at,
        }))
    })
}

/// Atomically claim absent/expired lease for TTL; return false when live holder exists.
pub fn acquire_lease(db: &Db, scope: &str, key: &str, value: &str, ttl: Duration) -> Result<bool> {
    db.with(|conn| {
        let now = Utc::now();
        let expires = now + chrono::Duration::from_std(ttl).map_err(|e| Error::BadRequest(e.to_string()))?;
        let now_str = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let expires_str = expires.to_rfc3339_opts(SecondsFormat::Secs, true);
        let tx = conn.unchecked_transaction().db()?;
        // Lapsed leases go first: the refresher leaves one behind per spent token.
        tx.execute("DELETE FROM upstream_leases WHERE scope=?1 AND expires_at<=?2", params![scope,now_str]).db()?;
        let changed = tx.execute("INSERT INTO upstream_leases(scope,key,value,expires_at,updated_at) SELECT ?1,?2,?3,?4,?5 WHERE NOT EXISTS (SELECT 1 FROM upstream_leases WHERE scope=?1 AND key=?2)", params![scope,key,value,expires_str,now_str]).db()?;
        tx.commit().db()?;
        Ok(changed > 0)
    })
}

/// Extend a live lease only when its current holder value matches.
pub fn refresh_lease(db: &Db, scope: &str, key: &str, value: &str, ttl: Duration) -> Result<bool> {
    db.with(|conn| {
        let now = Utc::now();
        let expires = now + chrono::Duration::from_std(ttl).map_err(|e| Error::BadRequest(e.to_string()))?;
        let now_str = now.to_rfc3339_opts(SecondsFormat::Secs, true);
        let expires_str = expires.to_rfc3339_opts(SecondsFormat::Secs, true);
        let changed = conn.execute(
            "UPDATE upstream_leases SET expires_at=?1, updated_at=?2 WHERE scope=?3 AND key=?4 AND value=?5 AND expires_at>?2",
            params![expires_str, now_str, scope, key, value],
        ).db()?;
        Ok(changed > 0)
    })
}

/// Release lease only if stored owner value matches.
pub fn release_lease(db: &Db, scope: &str, key: &str, value: &str) -> Result<()> {
    db.with(|conn| {
        conn.execute(
            "DELETE FROM upstream_leases WHERE scope=?1 AND key=?2 AND value=?3",
            params![scope, key, value],
        )
        .db()
        .map(|_| ())
    })
}

/// Hash lease key parts exactly as Go's sha256(strings.Join(parts, "::")).
pub fn lease_key(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            hasher.update(b"::");
        }
        hasher.update(part.as_bytes());
    }
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("settings.sqlite")).unwrap();
        crate::schema::ensure_core_schema(&db).unwrap();
        (dir, db)
    }

    #[test]
    fn defaults_and_settings_patch_round_trip() {
        let (_dir, db) = db();
        let defaults = get_settings(&db).unwrap();
        assert!(defaults.rtk_enabled);
        assert_eq!(defaults.headroom_timeout_ms, 3000);
        assert!(defaults.require_login);
        let mut patch = Map::new();
        patch.insert("totalRequestTimeoutMs".into(), Value::from(-1));
        patch.insert("password".into(), Value::String("bcrypt-hash".into()));
        patch_settings(&db, &patch).unwrap();
        let settings = get_settings(&db).unwrap();
        assert_eq!(settings.total_request_timeout_ms, 0);
        assert_eq!(
            settings.raw.get("password").and_then(Value::as_str),
            Some("bcrypt-hash")
        );
        assert_eq!(
            get_settings_raw(&db).unwrap().get("totalRequestTimeoutMs"),
            Some(&Value::from(-1))
        );
    }

    #[test]
    fn strategy_writes_round_trip_and_keep_neighbor_fields() {
        let (_dir, db) = db();
        let mut patch = Map::new();
        patch.insert("password".into(), Value::String("hash".into()));
        patch_settings(&db, &patch).unwrap();
        set_provider_strategy(
            &db,
            "provider",
            &ProviderStrategy {
                rotate_strategy: "round-robin".into(),
                sticky_limit: 2,
                proxy_pool_id: "pool".into(),
                ..ProviderStrategy::default()
            },
        )
        .unwrap();
        set_combo_strategy(
            &db,
            "combo",
            &ComboStrategy {
                strategy: "fallback".into(),
                context_window_mode: "max".into(),
                context_window: 1_000_000,
                ..ComboStrategy::default()
            },
        )
        .unwrap();
        let settings = get_settings(&db).unwrap();
        assert_eq!(
            settings.provider_strategies["provider"].rotate_strategy,
            "round-robin"
        );
        assert_eq!(settings.provider_strategies["provider"].sticky_limit, 2);
        assert_eq!(
            settings.combo_strategies["combo"].context_window_mode,
            "max"
        );
        assert_eq!(settings.combo_strategies["combo"].context_window, 1_000_000);
        assert_eq!(
            settings.raw.get("password"),
            Some(&Value::String("hash".into()))
        );
        set_combo_strategy(
            &db,
            "combo",
            &ComboStrategy {
                strategy: "round-robin".into(),
                ..ComboStrategy::default()
            },
        )
        .unwrap();
        let settings = get_settings(&db).unwrap();
        assert_eq!(
            settings.combo_strategies["combo"].context_window_mode,
            "max"
        );
    }

    #[test]
    fn concurrent_settings_patches_do_not_lose_keys() {
        let (_dir, db) = db();
        std::thread::scope(|scope| {
            for index in 0..8 {
                let db = db.clone();
                scope.spawn(move || {
                    let mut patch = Map::new();
                    patch.insert(format!("key{index}"), Value::from(index));
                    patch_settings(&db, &patch).unwrap();
                });
            }
        });
        let raw = get_settings_raw(&db).unwrap();
        for index in 0..8 {
            assert_eq!(raw.get(&format!("key{index}")), Some(&Value::from(index)));
        }
    }

    #[test]
    fn settings_parser_covers_strategy_defaults_and_bounds() {
        let raw: Value = serde_json::from_str(r#"{
            "providerStrategies":{"p":{"fallbackStrategy":"random","stickyRoundRobinLimit":3}},
            "comboStrategies":{"c":{"fallbackStrategy":"round-robin","firstTokenTimeoutMs":100,"firstTokenGraceMs":0,"budgetCalls":1000001,"contextWindowMode":"bogus","respectStoredOrder":true}},
            "rtkFilters":{"git":true,"other":"x"},
            "tagBudgets":{" A ":{"limitMicros":20,"period":" WEEKLY "}},
            "modelBudgets":{" Vendor/M ":{"limitMicros":25,"period":"TOTAL"}},
            "providerThinking":{"p":{"mode":" HIGH "},"bad":{"mode":"banana"}},
            "capacityAdapter":{"vision":{"models":["oc/mimo-v2.5-free"]}},
            "preCallHooks":[{"url":"https://example.test","timeoutMs":5,"blocking":true},{"url":""}],
            "systemPromptPresets":{"active":"primary","presets":[{"name":"primary","system":"system","pairs":[{"user":"u","assistant":"a"}]}]},
            "webhookEvents":{"usage":true},
            "codexPlanOrderTiers":[" PRO ","go","invalid","pro"],
            "userModelPricing":{"vendor":{"model":{"input":1.5,"cache_creation":2.0}}},
            "traceTailSampleRate":0
        }"#).unwrap();
        let Value::Object(raw) = raw else {
            panic!("object expected")
        };
        let mut settings = SettingsData::default();
        settings.apply(&raw);
        assert_eq!(settings.provider_strategies["p"].rotate_strategy, "random");
        assert_eq!(
            settings.provider_strategies["p"].conn_rotate_strategy,
            "random"
        );
        assert_eq!(settings.combo_strategies["c"].first_token_grace_ms, Some(0));
        assert_eq!(settings.combo_strategies["c"].budget_calls, 0);
        assert_eq!(settings.combo_strategies["c"].context_window_mode, "");
        assert!(settings.combo_strategies["c"].respect_stored_order);
        assert_eq!(settings.rtk_filters.get("git"), Some(&true));
        assert_eq!(settings.tag_budgets["a"].period, "weekly");
        assert_eq!(settings.model_budgets["Vendor/M"].period, "total");
        assert_eq!(settings.provider_thinking["p"].mode, "high");
        assert!(!settings.provider_thinking.contains_key("bad"));
        assert_eq!(
            settings.capacity_adapter["vision"].models[0],
            "oc/mimo-v2.6-flash-free"
        );
        assert_eq!(settings.pre_call_hooks.len(), 1);
        assert_eq!(settings.pre_call_hooks[0].timeout_ms, 5);
        assert_eq!(settings.system_prompt_prefix, "system");
        assert!(settings.webhook_events.usage);
        assert_eq!(settings.webhook_events.mask_credentials, Some(true));
        assert_eq!(settings.codex_plan_order_tiers, ["pro", "go"]);
        assert_eq!(
            settings.user_model_pricing["vendor"]["model"].cache_creation,
            2.0
        );
        assert_eq!(settings.trace_tail_sample_rate, Some(0.0));
    }

    #[test]
    fn test_get_settings_strict_model_assignment() {
        let settings = parse_settings(r#"{"providerStrategies":{"openai":{"proxyPoolId":"pool-1","rotateStrategy":"round-robin","strictModelAssignment":true},"anthropic":{"strictModelAssignment":false},"gemini":{"proxyPoolId":"pool-3"}}}"#).expect("settings parse");
        assert!(settings.provider_strategies["openai"].strict_model_assignment);
        assert_eq!(
            settings.provider_strategies["openai"].proxy_pool_id,
            "pool-1"
        );
        assert!(!settings.provider_strategies["anthropic"].strict_model_assignment);
        assert!(!settings.provider_strategies["gemini"].strict_model_assignment);
    }

    #[test]
    fn test_get_settings_dashboard_parity_keys() {
        let settings = parse_settings(r#"{"fallbackStrategy":"round-robin","stickyRoundRobinLimit":3,"comboStrategy":"round-robin","comboStickyRoundRobinLimit":2,"comboStrategies":{"smart-combo":{"fallbackStrategy":"round-robin","stickyRoundRobinLimit":1,"judgeModel":"openai/gpt-4o"},"fusion-combo":{"strategy":"fusion","judgeModel":"anthropic/claude-3-opus"}},"providerStrategies":{"deepseek":{"fallbackStrategy":"round-robin","stickyRoundRobinLimit":5,"proxyPoolId":"pool-ds"},"openai":{"rotateStrategy":"round-robin","stickyLimit":3}}}"#).expect("settings parse");
        assert_eq!(settings.fallback_strategy, "round-robin");
        assert_eq!(settings.sticky_round_robin_limit, 3);
        assert_eq!(settings.combo_strategy, "round-robin");
        assert_eq!(settings.combo_sticky_round_robin_limit, 2);
        assert_eq!(
            settings.combo_strategies["smart-combo"].strategy,
            "round-robin"
        );
        assert_eq!(settings.combo_strategies["smart-combo"].sticky_limit, 1);
        assert_eq!(
            settings.combo_strategies["smart-combo"].judge_model,
            "openai/gpt-4o"
        );
        assert_eq!(settings.combo_strategies["fusion-combo"].strategy, "fusion");
        assert_eq!(
            settings.combo_strategies["fusion-combo"].judge_model,
            "anthropic/claude-3-opus"
        );
        assert_eq!(
            settings.provider_strategies["deepseek"].rotate_strategy,
            "round-robin"
        );
        assert_eq!(settings.provider_strategies["deepseek"].sticky_limit, 5);
        assert_eq!(
            settings.provider_strategies["deepseek"].proxy_pool_id,
            "pool-ds"
        );
        assert_eq!(
            settings.provider_strategies["openai"].rotate_strategy,
            "round-robin"
        );
        assert_eq!(settings.provider_strategies["openai"].sticky_limit, 3);
    }

    #[test]
    fn test_get_settings_provider_thinking_mode_vocabulary() {
        let settings = parse_settings(r#"{"providerThinking":{"cline":{"mode":"HIGH"},"openai":{"mode":"banana"},"gemini":{"mode":"off"}}}"#).expect("settings parse");
        assert_eq!(settings.provider_thinking["cline"].mode, "high");
        assert_eq!(settings.provider_thinking["gemini"].mode, "off");
        assert!(!settings.provider_thinking.contains_key("openai"));
    }

    #[test]
    fn test_parse_settings_per_model_rate_limit() {
        let settings = parse_settings(r#"{"perModelRateLimit":{"enabled":true,"limit":30,"windowMs":60000,"overrides":{"openai-compatible-a":{"limit":10},"openai-compatible-a/gpt-4o-mini":{"limit":2,"windowMs":5000}}}}"#).expect("settings parse");
        let config = settings.per_model_rate_limit.expect("rate-limit config");
        assert_eq!(config.enabled, Some(true));
        assert_eq!(config.limit, 30);
        assert_eq!(config.window_ms, 60000);
        assert_eq!(config.overrides["openai-compatible-a"].limit, 10);
        assert_eq!(config.overrides["openai-compatible-a/gpt-4o-mini"].limit, 2);
        assert_eq!(
            config.overrides["openai-compatible-a/gpt-4o-mini"].window_ms,
            5000
        );
    }

    #[test]
    fn test_parse_settings_without_per_model_rate_limit() {
        assert!(
            parse_settings("{}")
                .expect("settings parse")
                .per_model_rate_limit
                .is_none()
        );
    }

    #[test]
    fn test_apply_system_prompt_presets() {
        let cases = [
            (
                r#"{"systemPromptEnabled":true,"systemPromptPresets":{"active":"Default","presets":[{"name":"Default","system":"SYS","pairs":[{"user":"u","assistant":"a"}]}]}}"#,
                Some(("Default", "SYS", 1isize)),
            ),
            (
                r#"{"systemPromptPresets":{"active":"P","presets":[{"name":"P","system":"","pairs":[{"user":"u","assistant":"a"}]}]}}"#,
                Some(("P", "", 1isize)),
            ),
            (
                r#"{"systemPromptPrefix":"EDITED","systemPromptPresets":{"active":"Default","presets":[{"name":"Default","system":"SYS"}]}}"#,
                Some(("Default", "EDITED", 0isize)),
            ),
            (
                r#"{"systemPromptPrefix":"LEGACY","systemPromptPresets":{"active":"Nope","presets":[{"name":"Other","system":"SYS"}]}}"#,
                Some(("Nope", "LEGACY", -1isize)),
            ),
            (
                r#"{"systemPromptPresets":{"active":"Bad","presets":[{"name":"Bad","system":"SYS","pairs":[{"user":"u"}]}]}}"#,
                None,
            ),
            (r#"{"systemPromptPrefix":"LEGACY"}"#, None),
        ];
        for (raw, want) in cases {
            let settings = parse_settings(raw).expect("settings parse");
            match (settings.system_prompt_presets.as_ref(), want) {
                (Some(config), Some((active, prefix, pairs))) => {
                    assert_eq!(config.active, active);
                    let preset = config.presets.iter().find(|preset| preset.name == active);
                    assert_eq!(
                        preset.map(|preset| preset.system.as_str()),
                        (pairs >= 0).then_some(prefix)
                    );
                    assert_eq!(
                        preset.map_or(-1, |preset| preset.pairs.len() as isize),
                        pairs
                    );
                    assert_eq!(settings.system_prompt_prefix, prefix);
                }
                (None, None) => assert!(settings.system_prompt_presets.is_none()),
                (actual, expected) => {
                    panic!("preset parse mismatch: got {actual:?}, expected {expected:?}")
                }
            }
        }
    }

    #[test]
    fn settings_parser_rejects_invalid_root_json() {
        assert!(parse_settings("not-json").is_none());
        assert!(parse_settings("[1,2]").is_none());
    }

    #[test]
    fn settings_values_reject_wrong_types_and_keep_go_defaults() {
        let parsed = parse_settings(r#"{
            "rtkMaxLines":0,
            "headroomTimeoutMs":-1,
            "semanticCacheTTL":"invalid",
            "claudeCacheTtl":"unsupported",
            "sessionTimeout":"2h",
            "autoBackupKeep":-2,
            "traceTailSampleRate":"0.5",
            "requireLogin":"false",
            "webhookEvents":{"maskCredentials":"no"},
            "providerThinking":{"provider":{"mode":"invalid"}},
            "comboStrategies":{"c":{"firstTokenTimeoutMs":10.5,"firstTokenGraceMs":1.5,"budgetCalls":10.5}}
        }"#).unwrap();
        assert_eq!(parsed.rtk_max_lines, RTK_DEFAULT_MAX_LINES);
        assert_eq!(parsed.headroom_timeout_ms, DEFAULT_HEADROOM_TIMEOUT_MS);
        assert_eq!(parsed.semantic_cache_ttl, DEFAULT_SEMANTIC_CACHE_TTL);
        assert_eq!(parsed.claude_cache_ttl, "");
        assert_eq!(parsed.session_timeout, "24h");
        assert_eq!(parsed.auto_backup_keep, 7);
        assert_eq!(parsed.trace_tail_sample_rate, None);
        assert!(parsed.require_login);
        assert!(parsed.webhook_events.masking_enabled());
        assert!(parsed.provider_thinking.is_empty());
        assert_eq!(parsed.combo_strategies["c"].budget_calls, 0);
    }

    #[test]
    fn invalid_timeout_and_login_values_keep_go_defaults() {
        let mut raw = Map::new();
        raw.insert("totalRequestTimeoutMs".into(), Value::from(-5));
        raw.insert("requireLogin".into(), Value::String("false".into()));
        raw.insert("sessionTimeout".into(), Value::String("2h".into()));
        let mut settings = SettingsData::default();
        settings.apply(&raw);
        assert_eq!(settings.total_request_timeout_ms, 0);
        assert!(settings.require_login);
        assert_eq!(settings.session_timeout, "24h");
    }

    #[test]
    fn provider_header_normalization_blocks_sensitive_and_malformed_headers() {
        let clean = [("x-!#$%&'*+.^_`|~".to_owned(), "ok\\tvalue".to_owned())].into();
        assert!(normalize_provider_overrides(&clean).is_ok());
        for name in ["Host", "Authorization", "bad name", "bad:name"] {
            let headers = [(name.to_owned(), "value".to_owned())].into();
            assert!(normalize_provider_overrides(&headers).is_err(), "{name}");
        }
        let conflict = [
            ("X-Test".to_owned(), "one".to_owned()),
            ("x-test".to_owned(), "two".to_owned()),
        ]
        .into();
        assert!(normalize_provider_overrides(&conflict).is_err());
    }

    #[test]
    fn specialized_settings_writes_preserve_other_fields() {
        let (_dir, db) = db();
        let mut initial = Map::new();
        initial.insert("password".into(), Value::String("hash".into()));
        initial.insert("guardrailsEnabled".into(), Value::Bool(false));
        write_settings(&db, &initial).unwrap();
        assert!(!get_settings(&db).unwrap().guardrails_enabled());
        let mut patch = Map::new();
        patch.insert("guardrailsEnabled".into(), Value::Bool(true));
        patch_settings(&db, &patch).unwrap();
        let defaults = RateLimitDefaults {
            enabled: true,
            rpm: 100,
            window_seconds: 30,
            ..RateLimitDefaults::default()
        };
        set_rate_limit_defaults(&db, defaults).unwrap();
        assert_eq!(get_rate_limit_defaults(&db), defaults);
        let raw = get_settings_raw(&db).unwrap();
        assert_eq!(raw.get("password"), Some(&Value::String("hash".into())));
        assert_eq!(raw.get("guardrailsEnabled"), Some(&Value::Bool(true)));
    }

    #[test]
    fn scoped_kv_upserts_lists_and_deletes_without_cross_scope_leaks() {
        let (_dir, db) = db();
        set_kv(&db, "alpha", "k", "one").unwrap();
        set_kv(&db, "alpha", "k", "two").unwrap();
        set_kv(&db, "beta", "k", "other").unwrap();
        assert_eq!(get_kv(&db, "alpha", "k").unwrap(), "two");
        assert_eq!(
            list_kv(&db, "alpha").unwrap().get("k").map(String::as_str),
            Some("two")
        );
        delete_kv(&db, "alpha", "k").unwrap();
        assert_eq!(get_kv(&db, "alpha", "k").unwrap(), "");
        assert_eq!(get_kv(&db, "beta", "k").unwrap(), "other");
    }

    #[test]
    fn expired_lease_can_be_taken_over() {
        let (_dir, db) = db();
        assert!(acquire_lease(&db, "scope", "expired", "first", Duration::ZERO).unwrap());
        assert!(acquire_lease(&db, "scope", "expired", "second", Duration::from_secs(30)).unwrap());
        assert_eq!(
            read_lease(&db, "scope", "expired").unwrap().unwrap().value,
            "second"
        );
    }

    #[test]
    fn lease_key_matches_sha256_join_format() {
        assert_eq!(
            lease_key(&["a", "b", "c"]),
            "3effba6c6950f0858cf3e681b3386445c3bc3cd76bff479a7d802657f8bfa665"
        );
    }

    #[test]
    fn lease_acquisition_contends_and_owner_releases() {
        let (_dir, db) = db();
        let ttl = Duration::from_secs(60);
        assert!(acquire_lease(&db, "scope", "key", "owner-a", ttl).unwrap());
        assert!(!acquire_lease(&db, "scope", "key", "owner-b", ttl).unwrap());
        assert!(!refresh_lease(&db, "scope", "key", "owner-b", Duration::from_secs(120)).unwrap());
        assert!(refresh_lease(&db, "scope", "key", "owner-a", Duration::from_secs(120)).unwrap());
        release_lease(&db, "scope", "key", "owner-b").unwrap();
        assert!(read_lease(&db, "scope", "key").unwrap().is_some());
        release_lease(&db, "scope", "key", "owner-a").unwrap();
        assert!(read_lease(&db, "scope", "key").unwrap().is_none());
    }
}
