//! Go `image_prefetch_wiring.go`: a target whose wire cannot fetch a remote image itself gets the
//! picture inline, so an `http(s)` image reference never reaches the model as a dead string.

use std::sync::{
    LazyLock,
    atomic::{AtomicBool, Ordering},
};

use busbar_providers::{
    models::{self, WireFormat},
    registry::ProviderConfig,
};
use busbar_resilience::prefetch::GuardedImageFetcher;
use busbar_translator::shared::image_prefetch::{PrefetchOptions, prefetch_inline_images};
use serde_json::Value;

/// Go `inlineImageTargets`, keyed by provider id because the registry carries no wire format for
/// kiro and commandcode.
const INLINE_TARGETS: &[&str] = &[
    "gemini",
    "gemini-cli",
    "vertex",
    "antigravity",
    "ollama",
    "kiro",
    "commandcode",
];

/// Go `imagePrefetchOpts`: tests point the prefetch at a loopback image server; production keeps
/// the https-only, SSRF-guarded default.
static LOOPBACK: AtomicBool = AtomicBool::new(false);

/// Lets the prefetch reach loopback hosts (a local image server in a test).
pub fn trust_loopback_image_hosts() {
    LOOPBACK.store(true, Ordering::Relaxed);
}

/// Go `wantsInlineImages`: the question is about the wire the request is translated into, so a
/// model that rides the Gemini lane needs the rewrite whichever provider serves it.
pub(crate) fn wants_inline_images(
    provider: &str,
    model: &str,
    config: Option<&ProviderConfig>,
) -> bool {
    INLINE_TARGETS.contains(&provider)
        || config.is_some_and(ProviderConfig::is_gemini_native)
        || models::get_model_formats(provider, model)
            .is_some_and(|formats| formats.target_format == WireFormat::Gemini)
}

/// Go `prefetchImagesForTarget`: fail-open, every refusal leaves the body as it was.
pub(crate) async fn inline_remote_images(body: &mut Value) {
    static GUARDED: LazyLock<GuardedImageFetcher> =
        LazyLock::new(|| GuardedImageFetcher::new(false));
    static LOOPBACK_OK: LazyLock<GuardedImageFetcher> =
        LazyLock::new(|| GuardedImageFetcher::new(true));
    let loopback = LOOPBACK.load(Ordering::Relaxed);
    let options = PrefetchOptions {
        allow_loopback: loopback,
        ..PrefetchOptions::default()
    };
    let Ok(bytes) = serde_json::to_vec(body) else {
        return;
    };
    let rewritten = if loopback {
        prefetch_inline_images(&bytes, &options, &*LOOPBACK_OK).await
    } else {
        prefetch_inline_images(&bytes, &options, &*GUARDED).await
    };
    if rewritten != bytes
        && let Ok(value) = serde_json::from_slice(&rewritten)
    {
        *body = value;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use busbar_providers::registry::{ProviderFormat, get};

    // go: internal/handlers/chat/image_prefetch_wiring_test.go::TestWantsInlineImages_FollowsTheTargetFormat
    #[test]
    fn inline_image_policy_follows_target_wire_format() {
        assert!(wants_inline_images("opencode-go", "gemini-4-argon-contributor", None));
        assert!(wants_inline_images("opencode-go", "gemini-9-preview", None));
        assert!(!wants_inline_images("opencode-go", "step-5-preview", None));
        assert!(!wants_inline_images("openrouter", "some/model", None));

        // `gemini` itself is the OpenAI-compatible lane; a registry entry on the native wire is not.
        let gemini_native = get("google-ai-plan").expect("native Gemini provider configuration");
        assert!(wants_inline_images("custom-gemini", "m", Some(gemini_native)));
        assert!(!wants_inline_images("openai", "gpt-4o", Some(&ProviderConfig::EMPTY)));
        assert!(wants_inline_images(
            "custom-gemini-native",
            "m",
            Some(&ProviderConfig { format: Some(ProviderFormat::GeminiNative), ..ProviderConfig::EMPTY })
        ));
    }

    #[test]
    fn only_targets_that_cannot_fetch_a_url_want_the_rewrite() {
        for provider in ["gemini", "antigravity", "kiro", "ollama"] {
            assert!(wants_inline_images(provider, "m", None), "{provider}");
        }
        assert!(!wants_inline_images("openai", "gpt-4o", None));
        assert!(wants_inline_images(
            "gemini-custom",
            "m",
            busbar_providers::registry::get("google-ai-plan")
        ));
    }
}
