use serde::Serialize;
use std::time::Duration;

/// Credential encoding used for a provider's configured auth header.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthScheme {
    Bearer,
    Raw,
}

/// Request wire format selected by provider configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderFormat {
    OpenAi,
    OpenAiResponses,
    Claude,
    GeminiNative,
    GeminiOpenAi,
    GeminiCli,
}

/// Executor protocol selected from provider wire format.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExecutorKind {
    OpenAi,
    Responses,
    Claude,
    Gemini,
}

/// Provider-specific reasoning field dialect.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThinkingFormat {
    OpenAi,
    ClaudeAdaptive,
    Kiro,
    TokenRouter,
}

impl ThinkingFormat {
    /// Wire name shared with capability rows and the thinking writers.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::ClaudeAdaptive => "claude-adaptive",
            Self::Kiro => "kiro",
            Self::TokenRouter => "tokenrouter",
        }
    }
}

/// HTTP method used by a provider's auxiliary endpoint.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum HttpMethod {
    Get,
    Post,
}

/// Dynamic header set computed by a provider executor.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub enum ComputedHeaders {
    GitHubCopilotChat,
}

/// Names of upstream response headers carrying one quota window.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HeaderQuotaNames {
    pub limit: Option<&'static str>,
    pub used: Option<&'static str>,
    pub remaining: Option<&'static str>,
    pub reset: Option<&'static str>,
}

/// Endpoints, authentication, and request-shaping defaults for one provider.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProviderConfig {
    pub base_url: Option<&'static str>,
    pub validate_url: Option<&'static str>,
    pub auth_header: Option<&'static str>,
    pub auth_scheme: Option<AuthScheme>,
    pub no_auth: bool,
    pub default_api_key: Option<&'static str>,
    pub static_headers: &'static [(&'static str, &'static str)],
    pub computed_headers: Option<ComputedHeaders>,
    pub format: Option<ProviderFormat>,
    pub executor_kind: ExecutorKind,
    pub image_url: Option<&'static str>,
    pub tts_url: Option<&'static str>,
    pub stt_url: Option<&'static str>,
    pub video_url: Option<&'static str>,
    pub voices_url: Option<&'static str>,
    pub systemone_url: Option<&'static str>,
    pub systemone_path: Option<&'static str>,
    pub fetch_url: Option<&'static str>,
    pub fetch_method: Option<HttpMethod>,
    pub search_url: Option<&'static str>,
    pub search_method: Option<HttpMethod>,
    pub usage_url: Option<&'static str>,
    pub quota_headers: HeaderQuotaNames,
    pub claude_messages_url: Option<&'static str>,
    pub claude_auth_header: Option<&'static str>,
    pub claude_auth_scheme: Option<AuthScheme>,
    pub responses_url: Option<&'static str>,
    pub thinking_format: Option<ThinkingFormat>,
    pub preserve_cache_control: bool,
    pub upstream_is_anthropic: bool,
    pub local_by_design: bool,
    pub binds_conversations: bool,
    pub hidden: bool,
    pub require_claude_tool_type: bool,
    pub stall_timeout_ms: u64,
}

impl ProviderConfig {
    pub const EMPTY: Self = Self {
        base_url: None,
        validate_url: None,
        auth_header: None,
        auth_scheme: None,
        no_auth: false,
        default_api_key: None,
        static_headers: &[],
        computed_headers: None,
        format: None,
        executor_kind: ExecutorKind::OpenAi,
        image_url: None,
        tts_url: None,
        stt_url: None,
        video_url: None,
        voices_url: None,
        systemone_url: None,
        systemone_path: None,
        fetch_url: None,
        fetch_method: None,
        search_url: None,
        search_method: None,
        usage_url: None,
        quota_headers: HeaderQuotaNames::NONE,
        claude_messages_url: None,
        claude_auth_header: None,
        claude_auth_scheme: None,
        responses_url: None,
        thinking_format: None,
        preserve_cache_control: false,
        upstream_is_anthropic: false,
        local_by_design: false,
        binds_conversations: false,
        hidden: false,
        require_claude_tool_type: false,
        stall_timeout_ms: 0,
    };

    /// Returns provider-specific timeout when positive, otherwise configured default.
    pub const fn resolve_stall_timeout(&self, default_timeout: Duration) -> Duration {
        if self.stall_timeout_ms > 0 {
            Duration::from_millis(self.stall_timeout_ms)
        } else {
            default_timeout
        }
    }

    /// Resolves executor kind from the selected wire format.
    /// Returns the executor kind implied by this provider's wire format.
    pub const fn executor_kind(&self) -> ExecutorKind {
        match self.format {
            Some(ProviderFormat::Claude) => ExecutorKind::Claude,
            Some(ProviderFormat::OpenAiResponses) => ExecutorKind::Responses,
            Some(
                ProviderFormat::GeminiNative
                | ProviderFormat::GeminiOpenAi
                | ProviderFormat::GeminiCli,
            ) => ExecutorKind::Gemini,
            Some(ProviderFormat::OpenAi) | None => ExecutorKind::OpenAi,
        }
    }
    /// Reports whether this provider uses a Gemini-native request envelope.
    pub const fn is_gemini_native(&self) -> bool {
        matches!(
            self.format,
            Some(ProviderFormat::GeminiNative | ProviderFormat::GeminiCli)
        )
    }

    /// Reports whether this provider uses Gemini through an OpenAI-compatible endpoint.
    pub const fn is_gemini_openai_compat(&self) -> bool {
        matches!(self.format, Some(ProviderFormat::GeminiOpenAi))
    }
}

impl HeaderQuotaNames {
    pub const NONE: Self = Self {
        limit: None,
        used: None,
        remaining: None,
        reset: None,
    };

    /// Reports whether any quota header is configured.
    pub fn enabled(self) -> bool {
        [self.limit, self.used, self.remaining, self.reset]
            .into_iter()
            .flatten()
            .any(|name| !name.trim().is_empty())
    }
}
