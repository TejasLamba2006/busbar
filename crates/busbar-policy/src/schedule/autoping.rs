//! Production wiring of the auto-ping scheduler: the settings blob becomes the
//! scheduler's config source, and a ping is a one-token chat request pinned to
//! one connection (upstream's quota auto-ping sends "hi" so the 5h window starts
//! on time instead of at the first real request).

use super::config::{Config, parse_config, settings_key};
use serde_json::{Value, json};
use std::time::Duration;

/// Lightweight model each provider's ping uses (upstream `QUOTA_AUTOPING_CONFIG`).
pub const CLAUDE_PING_MODEL: &str = "claude-haiku-4-5-20251001";
pub const CODEX_PING_MODEL: &str = "gpt-5.6-terra";
/// The cheapest model the Command Code Provider API serves on its OpenAI lane.
pub const COMMANDCODE_GOAT_PING_MODEL: &str = "deepseek/deepseek-v4.1-flash";
/// The prompt every ping sends.
pub const PING_TEXT: &str = "hi";
/// The Responses `instructions` value for a Codex ping, so the model answers
/// "OK" rather than treating the bare prompt as an open question.
pub const CODEX_INSTRUCTIONS: &str = "Reply with OK.";
/// Caps the answer to one token.
pub const PING_MAX_TOKENS: u32 = 1;
/// Bounds one ping: a provider that never answers must not hold the shared tick open.
pub const PING_TIMEOUT: Duration = Duration::from_secs(30);

/// The chat-completions body a Codex ping sends. `reasoning.effort: "none"`
/// suppresses reasoning tokens (max_tokens is stripped before the request
/// leaves, so without it the ping's output is unbounded and 10-50x pricier), and
/// `stream: true` is deliberate: Codex only starts the 5h window once the
/// streaming response completes.
pub fn codex_ping_body(model: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "model": model,
        "provider": "codex",
        "instructions": CODEX_INSTRUCTIONS,
        "max_tokens": PING_MAX_TOKENS,
        "stream": true,
        "reasoning": {"effort": "none", "summary": "auto"},
        "messages": [{"role": "user", "content": PING_TEXT}],
    }))
    .unwrap_or_default()
}

/// The body shape for a provider: Claude and Command Code take the plain
/// one-token request, Codex needs the cheap-reasoning fields.
pub fn build_ping_body(provider: &str, model: &str) -> Vec<u8> {
    if provider == "codex" {
        return codex_ping_body(model);
    }
    serde_json::to_vec(&json!({
        "model": model,
        "max_tokens": PING_MAX_TOKENS,
        "stream": false,
        "messages": [{"role": "user", "content": PING_TEXT}],
    }))
    .unwrap_or_default()
}

/// The lightweight model one provider's ping uses.
pub fn ping_model(provider: &str) -> &'static str {
    match provider {
        "codex" => CODEX_PING_MODEL,
        "commandcode-goat" => COMMANDCODE_GOAT_PING_MODEL,
        _ => CLAUDE_PING_MODEL,
    }
}

/// Read one provider's auto-ping configuration out of the raw settings blob.
///
/// Read on every tick rather than cached, so a schedule saved in the dashboard
/// takes effect on the next tick without a restart. A missing or malformed blob
/// yields an empty configuration, which makes the scheduler do nothing: an
/// unreadable settings row must not make it ping accounts whose schedule the
/// operator removed.
pub fn config_from_settings(
    read: &dyn Fn() -> Result<serde_json::Map<String, Value>, String>,
    provider: &str,
) -> Config {
    match read() {
        Ok(raw) => raw
            .get(&settings_key(provider))
            .map(parse_config)
            .unwrap_or_default(),
        Err(_) => Config::default(),
    }
}
