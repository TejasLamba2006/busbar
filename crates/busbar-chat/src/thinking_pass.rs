//! Reasoning-effort pass applied to every upstream attempt (Go `prepareInboundThinking` plus the
//! outbound `thinking.ApplyJSON` call in `fallback_forward.go`).
//!
//! Go runs the outbound half on the wire body after translation. Here the executors translate, so
//! the pass runs on the client-shaped body just before dispatch and writes the dialect the
//! translation to the upstream carries over: a Chat body gets the target's own field
//! (`reasoning_effort`, `reasoning.effort`, `thinking` + `output_config`, ...), while a Claude or
//! Responses body headed for another wire gets its intent written in its own dialect, which the
//! request translators already map.
//!
//! Intent precedence follows Go: request-level `(level)` suffix, then the member's own suffix, then
//! the body's reasoning fields; the operator's `providerThinking` mode only fills a gap.

use crate::{ChatRequest, ChatState};
use busbar_core::ClientFormat;
use busbar_providers::{caps::get_capabilities_for_model, models, registry::ProviderFormat};
use busbar_translator::thinking::{
    ProviderFamily, Suffix, apply_for_model_with, capture_thinking, carries_thinking,
    clamp_disable_to_minimal, inject_provider_mode, normalize_provider_mode,
    normalize_thinking_config, parse_suffix, strip, strip_suffix,
    suffix_intent_for,
};
use serde_json::{Value, json};

/// Per-request inputs of the pass that are not in the body.
#[derive(Debug, Clone, Default)]
pub struct ThinkingPass {
    /// What a request-level suffix carried (it outranks a combo member's own suffix).
    pub request_suffix: Suffix,
    /// `settings.providerThinking[provider].mode`; empty or `auto` is no override.
    pub provider_mode: String,
}

impl ThinkingPass {
    /// Inputs of one attempt: the request's carried intent and the operator's mode for `provider`.
    pub fn for_request(state: &ChatState, request: &ChatRequest, provider: &str) -> Self {
        let provider_mode = state
            .repo
            .settings_for_request(&request.request_memo)
            .and_then(|settings| {
                settings
                    .provider_thinking
                    .get(provider)
                    .map(|p| p.mode.clone())
            })
            .unwrap_or_default();
        Self {
            request_suffix: request.model_suffix.clone(),
            provider_mode,
        }
    }
    /// Normalises `body` for the upstream and returns the suffix-free wire model. A body that asks
    /// for no reasoning, carries no suffix and meets no operator override is left untouched.
    pub fn apply(
        &self,
        body: &mut Value,
        provider: &str,
        model: &str,
        client_format: ClientFormat,
        upstream: ProviderFormat,
    ) -> String {
        let (wire, suffix) = parse_suffix(model);
        // Content types the model rejects are removed before translation (Go `ModelStrip`).
        let stripped = model_strip(provider, &wire);
        if !stripped.is_empty() {
            busbar_translator::shared::content_strip::strip_content_types(body, stripped);
        }
        let override_mode =
            normalize_provider_mode(&self.provider_mode).is_some_and(|m| m != "auto");
        let body_model_suffixed = body
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|m| strip_suffix(m) != m);
        let own_intent = suffix_intent_for(self.request_suffix.intent.clone(), provider, &wire)
            .or_else(|| suffix_intent_for(suffix.and_then(|s| s.intent), provider, &wire));
        if own_intent.is_none()
            && !override_mode
            && wire == model
            && !body_model_suffixed
            && !carries_thinking(body)
        {
            return wire;
        }
        if body_model_suffixed {
            body["model"] = json!(wire);
        }
        let explicit = own_intent.is_some();
        let claude_client = client_format == ClientFormat::Claude;
        // The intent is captured before the conversation shape is normalised: the normalisation
        // drops a thinking block the shape invalidates, and the client still asked for it.
        let captured = match own_intent {
            Some(intent) => Some((intent, "")),
            None => capture_thinking(body).map(|c| (c.intent, c.display)),
        };
        normalize_thinking_config(body);
        // Injected after the normalisation so the block it writes is not the one it drops.
        inject_provider_mode(body, &self.provider_mode, claude_client, provider, &wire);
        if claude_client && upstream == ProviderFormat::Claude {
            // Claude-native clients author their own Claude thinking.
            return wire;
        }
        let target = target_wire(provider, &wire, client_format, upstream);
        let (intent, display) = match &captured {
            Some((intent, display)) => (Some(intent), *display),
            None => (None, ""),
        };
        let cross_wire = match client_format {
            ClientFormat::Chat => false,
            ClientFormat::Responses => target != "openai-responses",
            ClientFormat::Claude => true,
        };
        if !cross_wire {
            apply_for_model_with(body, target, provider, &wire, intent, display, None);
            return wire;
        }
        // The translation to the upstream wire follows, and it reads the client's own dialect: an
        // explicit override is written there, and a disable a model forbids is clamped there.
        let caps = get_capabilities_for_model(provider, &wire);
        if !caps.reasoning {
            strip(body);
        } else if explicit {
            let family = if claude_client {
                ProviderFamily::ClaudeBudget
            } else {
                ProviderFamily::OpenAiResponses
            };
            apply_for_model_with(body, target, provider, &wire, intent, display, Some(family));
        } else {
            clamp_disable_to_minimal(body, caps.can_disable_thinking());
        }
        wire
    }
}

/// Go `providers.ModelStrip`: the only two `strip:[...]` declarations of the registry. A vendor
/// prefix ("zai-org/...") is cut before the lookup.
// go: internal/providers/thinking_format_test.go::TestModelStrip
#[cfg(test)]
mod provider_model_strip_port {
    use super::model_strip;

    #[test]
    fn kiro_rejects_image_and_audio_for_registered_models_only() {
        for model in ["deepseek-3.2", "qwen3-coder-next", "vendor/deepseek-3.2"] {
            assert_eq!(model_strip("kiro", model), ["image", "audio"]);
        }
        for (provider, model) in [("kiro", "other-model"), ("openai", "deepseek-3.2"), ("kr", "deepseek-3.2"), ("", "")] {
            assert!(model_strip(provider, model).is_empty(), "{provider}/{model}");
        }
    }
}

fn model_strip(provider: &str, model: &str) -> &'static [&'static str] {
    match (provider, model.rsplit('/').next().unwrap_or(model)) {
        ("kiro", "deepseek-3.2" | "qwen3-coder-next") => &["image", "audio"],
        _ => &[],
    }
}

/// The wire the upstream speaks (Go's `target` in `fallback_forward.go`).
pub(crate) fn target_wire(
    provider: &str,
    model: &str,
    client_format: ClientFormat,
    upstream: ProviderFormat,
) -> &'static str {
    // Go `isAnthropic || upstreamClaude`: Anthropic's own ids carry no wire format in the registry.
    let anthropic = matches!(provider, "claude" | "anthropic")
        || busbar_providers::registry::get(provider).is_some_and(|c| c.upstream_is_anthropic);
    match upstream {
        _ if anthropic => "claude",
        ProviderFormat::Claude => "claude",
        ProviderFormat::OpenAiResponses => "openai-responses",
        _ if speaks_responses(provider, model, client_format) => "openai-responses",
        _ => "openai",
    }
}

/// Go `executor.UpstreamSpeaksResponses` for the providers whose lane is picked per model.
fn speaks_responses(provider: &str, model: &str, client_format: ClientFormat) -> bool {
    let supports = |provider: &str, model: &str| {
        models::get_model_formats(provider, model)
            .is_some_and(|f| f.supports_format(models::WireFormat::OpenAiResponses))
    };
    match provider {
        "github" | "ghe-copilot" => copilot_responses_model(model),
        "opencode" | "opencode-go" | "commandcode-goat" | "cmc-goat" => supports(provider, model),
        "opencode-zen" => models::get_model_formats(provider, model)
            .is_some_and(|f| f.target_format == models::WireFormat::OpenAiResponses),
        // Same lane test as the Muse executor.
        "muse" => {
            client_format == ClientFormat::Responses
                || models::get_model_formats("muse", model).is_none_or(|formats| {
                    !formats.supports_format(models::WireFormat::OpenAi)
                        && formats.target_format == models::WireFormat::OpenAiResponses
                })
        }
        _ => false,
    }
}

/// Go `IsCopilotResponsesModel`: gpt-6 and gpt-5.5+ ride the Responses lane.
fn copilot_responses_model(model: &str) -> bool {
    let slug = model.rsplit('/').next().unwrap_or(model);
    let lower = strip_suffix(slug).trim().to_ascii_lowercase();
    if lower.starts_with("gpt-6.") || lower.starts_with("gpt-6-") {
        return true;
    }
    lower.strip_prefix("gpt-5.").is_some_and(|rest| {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().is_ok_and(|minor| minor >= 5)
    })
}

#[cfg(test)]
mod copilot_responses_model_port {
    use super::copilot_responses_model;

    // go: internal/handlers/chat/resolution_test.go::TestIsCopilotResponsesModel
    #[test]
    fn gpt6_and_gpt55_up_ride_the_responses_lane() {
        for (model, want) in [
            ("gpt-6.1-terra", true),
            ("gpt-6-terra", true),
            ("gpt-5.5", true),
            ("gpt-5.6-sol", true),
            ("github/gpt-6.1-terra", true),
            ("gpt-6.1-terra(high)", true),
            ("gpt-5", false),
            ("gpt-6", false),
            ("gpt-5.4", false),
            ("gpt-4o", false),
            ("claude-sonnet-4-5", false),
            ("", false),
        ] {
            assert_eq!(copilot_responses_model(model), want, "{model:?}");
        }
    }
}

#[cfg(test)]
mod upstream_speaks_responses_port {
    use super::target_wire;
    use busbar_core::ClientFormat;
    use busbar_providers::registry::ProviderFormat;

    // go: internal/proxy/executor/responses_bridge_test.go::TestUpstreamSpeaksResponses
    #[test]
    fn both_native_responses_shapes_count_and_chat_endpoints_do_not() {
        // Go reads a `/responses` base URL off the provider config; the Rust registry carries
        // that as the provider's upstream wire format, so each row states which it is.
        // (name, provider, model, upstream is a /responses endpoint, want)
        let rows = [
            ("codex serves the responses endpoint", "codex", "gpt-5.1", true, true),
            ("grok-cli serves the responses endpoint", "grok-cli", "grok-4.5", true, true),
            ("perplexity-agent serves the responses endpoint", "perplexity-agent", "sonar", true, true),
            ("openai is a chat endpoint", "openai", "gpt-5.1", false, false),
            ("muse-spark leaves the chat endpoint for opencode", "opencode", "muse-spark-1.3-contributor", false, true),
            ("gpt-5.6-luna leaves the chat endpoint for opencode-go", "opencode-go", "gpt-5.6-luna", false, true),
            ("deepseek-v4.1-flash serves responses on the go lane", "opencode-go", "deepseek-v4.1-flash", false, true),
            ("deepseek-v4-pro serves responses on the go lane", "opencode-go", "deepseek-v4-pro", false, true),
            ("go chat-only models are translated in, not relayed", "opencode-go", "glm-5.2", false, false),
            ("gpt-5.4 answers the gpt family from responses upstream", "opencode", "gpt-5.4", false, true),
            ("a model name alone never implies responses", "openai", "muse-spark-1.3-contributor", false, false),
            ("missing config cannot be native", "codex", "gpt-5.1", false, false),
            ("muse spark is responses-native on zen", "opencode-zen", "muse-spark-1.3", false, true),
            ("gpt family is responses-native on zen", "opencode-zen", "gpt-5.4", false, true),
            ("zen chat-lane models are translated in, not relayed", "opencode-zen", "deepseek-v4-pro", false, false),
            ("zen messages-lane models are translated in, not relayed", "opencode-zen", "claude-sonnet-4-6", false, false),
        ];
        for (name, provider, model, responses_endpoint, want) in rows {
            let upstream = if responses_endpoint {
                ProviderFormat::OpenAiResponses
            } else {
                ProviderFormat::OpenAi
            };
            let wire = target_wire(provider, model, ClientFormat::Responses, upstream);
            assert_eq!(
                wire == "openai-responses",
                want,
                "{name}: UpstreamSpeaksResponses({provider:?}, {model:?}) landed on {wire}"
            );
        }
    }
}
