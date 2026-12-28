use busbar_core::ClientFormat;
use serde_json::Value;

use crate::ModelTarget;

#[derive(Clone)]
pub struct ChatRequest {
    pub target: ModelTarget,
    pub body: Value,
    pub stream: bool,
    pub client_format: ClientFormat,
    pub stream_recovery_enabled: bool,
    pub stream_length_continuation_enabled: bool,
    pub lease: Option<std::sync::Arc<crate::lanes::lease::RequestLease>>,
    pub endpoint: String,
    pub api_key_id: String,
    /// The authenticated key itself, so a rule check never reads it from the database again.
    pub key: Option<std::sync::Arc<busbar_db::repo::ApiKey>>,
    /// The caller's key ceiling in tokens (0 when the key sets none): the window the context
    /// headers report.
    pub key_context_limit: usize,
    /// Go `handlerutil.GetSessionID`: the client's session header, else the Claude `metadata` id.
    pub session_id: String,
    pub request_id: String,
    pub compression: Option<busbar_db::usage::CompressionAnalyticsRecord>,
    /// The caller's own `anthropic-beta` header, merged into Anthropic Messages upstreams.
    pub client_anthropic_beta: String,
    /// The caller's own `anthropic-version` header; Anthropic's ids forward it over the default.
    pub client_anthropic_version: String,
    /// The caller headers Claude Code detection and the fingerprint headers read.
    pub client_fingerprint: crate::lanes::claude::ClientFingerprint,
    /// The `claudeCacheTTL` setting the Claude prompt-cache anchors use.
    pub claude_cache_ttl: String,
    /// Reasoning intent and service tier a `(level,fast)` suffix on the requested model (or a combo
    /// member) carried.
    pub model_suffix: busbar_translator::thinking::Suffix,
    pub provider_preferences: crate::provider_prefs::ProviderPreferences,
    /// Outbound policy, response schema and hooks, resolved once for every attempt.
    pub guardrails: crate::lanes::guardrails::RequestGuardrails,
    pub request_memo: busbar_db::repo::RequestMemo,
    /// Everything usage logging needs from the inbound request, shared by every attempt.
    pub log: crate::usage_log::LogContext,
}
