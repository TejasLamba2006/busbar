//! Provider-agnostic upstream error taxonomy: a [`Kind`] (what failed) and a
//! [`Scope`] (the narrowest routing resource it implicates). Every function is
//! pure string/JSON matching, so the same status and body always land in the
//! same bucket. Cooldown durations belong to the connection-rotation layer.

mod body;
mod classify;
#[cfg(test)]
mod tests;

pub use body::{
    MAX_RETRY_AFTER_HEADER, body_error_code, cap_retry_after, looks_like_credit_error_code,
    looks_like_credit_error_code_string, looks_like_credits_exhausted,
    looks_like_rate_limit_wrapped,
};
pub use classify::{classify_body, classify_detail, stream_error_frame};

use serde::{Deserialize, Serialize};

/// What kind of upstream failure occurred; each kind maps to one routing decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Credential rejected or expired; advance to the next account.
    Auth,
    /// Account asked to slow down; cool it down briefly.
    RateLimit,
    /// Balance spent; park the account for a long horizon.
    QuotaExhausted,
    /// 5xx or transient provider fault; retry once, then fall back.
    Upstream,
    /// Stream stalled or the request ran past its deadline.
    Timeout,
    /// 4xx caused by the request itself; surface it.
    BadRequest,
    /// Prompt does not fit the model window; advance without cooling anything.
    ContextWindow,
    /// Safety system rejected the request; another provider may accept it.
    ContentFilter,
    /// Model or endpoint is gone; skip the model, keep the credential.
    ModelUnavailable,
}

impl Kind {
    /// Stable snake_case name, suitable as a metric label.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Auth => "auth",
            Kind::RateLimit => "rate_limit",
            Kind::QuotaExhausted => "quota_exhausted",
            Kind::Upstream => "upstream",
            Kind::Timeout => "timeout",
            Kind::BadRequest => "bad_request",
            Kind::ContextWindow => "context_window",
            Kind::ContentFilter => "content_filter",
            Kind::ModelUnavailable => "model_unavailable",
        }
    }

    /// Conservative scope for a hand-built classification; `Request` cools nothing.
    pub fn default_scope(self) -> Scope {
        match self {
            Kind::ModelUnavailable | Kind::ContextWindow => Scope::Model,
            Kind::Auth | Kind::RateLimit | Kind::QuotaExhausted => Scope::Account,
            Kind::Upstream | Kind::Timeout => Scope::Provider,
            Kind::BadRequest | Kind::ContentFilter => Scope::Request,
        }
    }
}

/// The narrowest resource a failure implicates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// This specific request only; nothing downstream is cooled down.
    Request,
    /// The model (size or availability).
    Model,
    /// The credential or its quota.
    Account,
    /// The provider as a whole.
    Provider,
}

impl Scope {
    /// Stable snake_case name.
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Request => "request",
            Scope::Model => "model",
            Scope::Account => "account",
            Scope::Provider => "provider",
        }
    }
}

/// Retry and account/model cooldown outcome for a classified failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cooldown {
    /// Whether request may be retried against the same target.
    pub retryable: bool,
    /// Account or model cooldown duration.
    pub duration: std::time::Duration,
}

/// Maps error class to retryability and a cooldown hint.
pub fn cooldown_for(classification: &Classification) -> Cooldown {
    use std::time::Duration;
    match classification.kind {
        Kind::RateLimit => Cooldown {
            retryable: true,
            duration: Duration::from_secs(30),
        },
        Kind::QuotaExhausted => Cooldown {
            retryable: false,
            duration: Duration::from_secs(86_400),
        },
        Kind::Upstream | Kind::Timeout => Cooldown {
            retryable: true,
            duration: Duration::from_secs(1),
        },
        Kind::Auth
        | Kind::BadRequest
        | Kind::ContextWindow
        | Kind::ContentFilter
        | Kind::ModelUnavailable => Cooldown {
            retryable: false,
            duration: Duration::ZERO,
        },
    }
}

/// Outcome of classifying one upstream error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classification {
    pub kind: Kind,
    pub scope: Scope,
    /// Upstream HTTP status; `0` when the source carried no usable status.
    pub status_code: u16,
    /// The provider's own summary, kept for diagnosis.
    pub message: String,
}

fn contains_any(lower: &str, phrases: &[&str]) -> bool {
    phrases.iter().any(|p| lower.contains(p))
}

const CONTEXT_WINDOW_PHRASES: &[&str] = &[
    "context_length_exceeded",
    "context length exceeded",
    "exceed context limit",
    "exceeds the context window",
    "exceeds context window",
    "this model's maximum context length is",
    "model's maximum context limit",
    "maximum context length",
    "is longer than the model's context length",
    "input tokens exceed the configured limit",
    "`inputs` tokens + `max_new_tokens` must be",
    "exceeds the available context size",
    "exceeds the maximum number of tokens allowed",
    "prompt is too long",
    "prompt: length",
    "input is too long",
    "too many input tokens",
    "too many tokens",
    "request payload size exceeds",
    "string too long. expected a string with maximum length",
    "input length and `max_tokens` exceed context limit",
];

/// Unrelated "too long" validation errors (e.g. an oversized `user` field).
const CONTEXT_WINDOW_EXCLUSIONS: &[&str] = &["string_above_max_length"];

/// Throttling messages that mention token counts; a rate limit is never an overflow.
const RATE_LIMIT_NOT_CONTEXT_PHRASES: &[&str] = &[
    "rate limit",
    "rate_limit",
    "per min",
    "per minute",
    "per second",
    "per hour",
];

/// Whether an error body says the prompt does not fit the model's context window.
pub fn looks_like_context_window(body: &str) -> bool {
    if body.is_empty() {
        return false;
    }
    let s = body.to_lowercase();
    if contains_any(&s, CONTEXT_WINDOW_EXCLUSIONS)
        || (s.contains("invalid 'user'") && s.contains("string too long"))
        || contains_any(&s, RATE_LIMIT_NOT_CONTEXT_PHRASES)
    {
        return false;
    }
    contains_any(&s, CONTEXT_WINDOW_PHRASES)
        // Cerebras / HuggingFace positional wording; both halves must be present.
        || (s.contains("current length is") && s.contains("while limit is"))
        || (s.contains("maximum input length is") && s.contains("tokens"))
}

/// Credential failures providers report under a status other than 401/403.
const AUTH_PHRASES: &[&str] = &[
    "authentication failed",
    "authentication error",
    "invalid api key",
    "invalid api token",
    "invalid token",
    "incorrect api key",
    "unauthorized",
    "invalid x-api-key",
    "api key not valid",
    "invalid authentication",
];

/// Whether a body describes rejected credentials regardless of HTTP status.
pub fn looks_like_auth_error(body: &str) -> bool {
    !body.is_empty() && contains_any(&body.to_lowercase(), AUTH_PHRASES)
}

const CONTENT_FILTER_PHRASES: &[&str] = &[
    "content_policy_violation",
    "content_filter_policy",
    "responsibleaipolicyviolation",
    "content management policy",
    "your task failed as a result of our safety system",
    "your request was rejected as a result of our safety system",
    "request was rejected as a result of the safety system",
    "violating our usage policy",
    "content filtering policy",
    "the response was blocked",
    "output blocked by content filtering policy",
    "blocked by content filter",
    "prohibited_content",
];

/// Whether a body describes a content-policy rejection.
pub fn looks_like_content_filter(body: &str) -> bool {
    !body.is_empty() && contains_any(&body.to_lowercase(), CONTENT_FILTER_PHRASES)
}
