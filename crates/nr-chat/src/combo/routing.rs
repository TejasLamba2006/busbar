use std::collections::HashMap;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RequiredCapabilities {
    pub vision: bool,
    pub pdf: bool,
    pub audio_input: bool,
    pub video_input: bool,
    pub tools: bool,
    pub reasoning: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModelCapabilities {
    pub vision: bool,
    pub pdf: bool,
    pub audio_input: bool,
    pub video_input: bool,
    pub tools: bool,
    pub reasoning: bool,
}

impl ModelCapabilities {
    pub fn satisfies(&self, required: &RequiredCapabilities) -> bool {
        (!required.vision || self.vision)
            && (!required.pdf || self.pdf)
            && (!required.audio_input || self.audio_input)
            && (!required.video_input || self.video_input)
            && (!required.tools || self.tools)
            && (!required.reasoning || self.reasoning)
    }
}

/// Go `reorderByCapabilities`: a stable sort that never drops a member. Tier 0 satisfies every
/// hard (media) and soft (tools, reasoning) capability, tier 1 every hard one, tier 2 the rest. A
/// compatible-node seat scores 0 (Go `capabilityTier`): its capability table is unknown, not false.
pub fn reorder_by_capabilities(
    models: &[String],
    required: &RequiredCapabilities,
    capabilities: &HashMap<String, ModelCapabilities>,
) -> Vec<String> {
    if models.len() <= 1 || !any_required(required) {
        return models.to_vec();
    }
    let none = ModelCapabilities::default();
    let tier = |model: &String| -> u8 {
        if model.starts_with("openai-compatible-") || model.starts_with("anthropic-compatible-") {
            return 0;
        }
        let caps = capabilities.get(model).unwrap_or(&none);
        if (required.vision && !caps.vision)
            || (required.pdf && !caps.pdf)
            || (required.audio_input && !caps.audio_input)
            || (required.video_input && !caps.video_input)
        {
            2
        } else if (required.tools && !caps.tools) || (required.reasoning && !caps.reasoning) {
            1
        } else {
            0
        }
    };
    let mut ordered = models.to_vec();
    ordered.sort_by_cached_key(tier);
    ordered
}

pub fn capacity_adapter_models(
    original: &[String],
    required: &RequiredCapabilities,
    capabilities: &HashMap<String, ModelCapabilities>,
    pool: &[String],
    allowed: Option<&dyn Fn(&str) -> bool>,
) -> Vec<String> {
    let hard = RequiredCapabilities {
        vision: required.vision,
        pdf: required.pdf,
        audio_input: required.audio_input,
        video_input: required.video_input,
        ..RequiredCapabilities::default()
    };
    if original.iter().any(|model| {
        (model.starts_with("openai-compatible-") || model.starts_with("anthropic-compatible-"))
            || capabilities
                .get(model)
                .is_some_and(|caps| caps.satisfies(&hard))
    }) {
        return original.to_vec();
    }
    let mut output = original.to_vec();
    for model in pool {
        if output.contains(model)
            || !capabilities
                .get(model)
                .is_some_and(|caps| caps.satisfies(&hard))
            || allowed.is_some_and(|allowed| !allowed(model))
        {
            continue;
        }
        output.push(model.clone());
    }
    output
}

fn any_required(required: &RequiredCapabilities) -> bool {
    required.vision
        || required.pdf
        || required.audio_input
        || required.video_input
        || required.tools
        || required.reasoning
}

#[cfg(test)]
mod tests {
    use super::*;

    // Go `TestReorderByCapabilities` tiers: 0 hard+soft, 1 hard only, 2 the rest; stable within a tier.
    #[test]
    fn capability_reorder_uses_three_tiers() {
        let caps = |vision, tools| ModelCapabilities {
            vision,
            tools,
            ..ModelCapabilities::default()
        };
        let capabilities = HashMap::from([
            ("a/text-tools".to_owned(), caps(false, true)),
            ("b/vision-only".to_owned(), caps(true, false)),
            ("c/both".to_owned(), caps(true, true)),
            ("d/text-tools-2".to_owned(), caps(false, true)),
        ]);
        let models = capabilities_keys(&["a/text-tools", "b/vision-only", "c/both", "d/text-tools-2"]);
        let required = RequiredCapabilities {
            vision: true,
            tools: true,
            ..RequiredCapabilities::default()
        };
        assert_eq!(
            reorder_by_capabilities(&models, &required, &capabilities),
            ["c/both", "b/vision-only", "a/text-tools", "d/text-tools-2"]
        );
        // A compatible-node seat scores 0 wherever it stands, and moves ahead of tier 2.
        let with_node = capabilities_keys(&["a/text-tools", "openai-compatible-chat-x/m", "c/both"]);
        assert_eq!(
            reorder_by_capabilities(&with_node, &required, &capabilities),
            ["openai-compatible-chat-x/m", "c/both", "a/text-tools"]
        );
    }

    fn capabilities_keys(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn capability_reorder_prefers_compatible_and_adapter_never_overrides_existing() {
        let models = ["text/model".into(), "vision/model".into()];
        let required = RequiredCapabilities {
            vision: true,
            ..RequiredCapabilities::default()
        };
        let caps = HashMap::from([
            ("text/model".into(), ModelCapabilities::default()),
            (
                "vision/model".into(),
                ModelCapabilities {
                    vision: true,
                    ..ModelCapabilities::default()
                },
            ),
            (
                "adapter/model".into(),
                ModelCapabilities {
                    vision: true,
                    ..ModelCapabilities::default()
                },
            ),
        ]);
        assert_eq!(
            reorder_by_capabilities(&models, &required, &caps),
            ["vision/model", "text/model"]
        );
        assert_eq!(
            capacity_adapter_models(&models, &required, &caps, &["adapter/model".into()], None),
            models
        );
        let no_capable = ["text/model".into()];
        assert_eq!(
            capacity_adapter_models(
                &no_capable,
                &required,
                &caps,
                &["adapter/model".into()],
                None
            ),
            ["text/model", "adapter/model"]
        );
        assert_eq!(
            capacity_adapter_models(
                &no_capable,
                &required,
                &caps,
                &["adapter/model".into()],
                Some(&|_| false)
            ),
            no_capable
        );
    }
}
