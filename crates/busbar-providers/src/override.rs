//! Sparse, process-local model capability overrides.
use crate::caps::{Capabilities, CapabilitiesDetail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{LazyLock, RwLock};

pub const MODEL_CAPS_OVERRIDE_MAX_TOKENS: u32 = 10_000_000;
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCapsOverride {
    pub jailbreak: Option<bool>,
    pub vision: Option<bool>,
    pub pdf: Option<bool>,
    pub audio_input: Option<bool>,
    pub video_input: Option<bool>,
    pub image_output: Option<bool>,
    pub audio_output: Option<bool>,
    pub search: Option<bool>,
    pub tools: Option<bool>,
    pub reasoning: Option<bool>,
    pub forced_tool_choice: Option<bool>,
    pub context_window: Option<u32>,
    pub max_output: Option<u32>,
}
impl ModelCapsOverride {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
    pub fn apply_to_capabilities(&self, caps: &mut Capabilities) {
        macro_rules! pin { ($($f:ident),*) => { $(if let Some(value)=self.$f { caps.$f=value; })* } }
        pin!(
            jailbreak,
            vision,
            pdf,
            audio_input,
            video_input,
            image_output,
            audio_output,
            search,
            tools,
            reasoning
        );
        if let Some(value) = self.forced_tool_choice {
            caps.forced_tool_choice = Some(value);
        }
        if let Some(value) = self.context_window {
            caps.context_window = value;
        }
        if let Some(value) = self.max_output {
            caps.max_output = value;
        }
    }
    pub fn apply_to_detail(&self, detail: &mut CapabilitiesDetail) {
        macro_rules! pin { ($($f:ident),*) => { $(if let Some(value)=self.$f { detail.$f=value; })* } }
        pin!(
            jailbreak,
            vision,
            pdf,
            audio_input,
            video_input,
            image_output,
            audio_output,
            search,
            tools,
            reasoning
        );
        if let Some(value) = self.forced_tool_choice {
            detail.forced_tool_choice = Some(value);
        }
        if let Some(value) = self.context_window {
            detail.context_window = value;
        }
        if let Some(value) = self.max_output {
            detail.max_output = value;
        }
    }
}
/// Parses sparse override JSON; unknown or invalid field values are ignored.
pub fn decode_caps_override(raw: &[u8]) -> Result<ModelCapsOverride, serde_json::Error> {
    let value: serde_json::Value = serde_json::from_slice(raw)?;
    if !value.is_object() {
        return Err(serde::de::Error::custom(
            "capsOverride must be a JSON object",
        ));
    }
    let mut out = ModelCapsOverride::default();
    macro_rules! bool_field { ($($f:ident=>$key:literal),*) => { $(out.$f=value.get($key).and_then(serde_json::Value::as_bool);)* } }
    bool_field!(jailbreak=>"jailbreak",vision=>"vision",pdf=>"pdf",audio_input=>"audioInput",video_input=>"videoInput",image_output=>"imageOutput",audio_output=>"audioOutput",search=>"search",tools=>"tools",reasoning=>"reasoning",forced_tool_choice=>"forcedToolChoice");
    out.context_window = parse_number(value.get("contextWindow"));
    out.max_output = parse_number(value.get("maxOutput"));
    Ok(out)
}
fn parse_number(value: Option<&serde_json::Value>) -> Option<u32> {
    let n = value.and_then(|v| v.as_u64().or_else(|| v.as_str()?.trim().parse().ok()))?;
    (n > 0 && n <= u64::from(MODEL_CAPS_OVERRIDE_MAX_TOKENS)).then_some(n as u32)
}
/// Normalizes an override model to lowercase bare ID.
pub fn model_key(model: &str) -> String {
    model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}
static OVERRIDES: LazyLock<RwLock<BTreeMap<(String, String), ModelCapsOverride>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));
/// Atomically replaces all process-local overrides.
pub fn replace(rows: BTreeMap<(String, String), ModelCapsOverride>) {
    if let Ok(mut current) = OVERRIDES.write() {
        *current = rows
            .into_iter()
            .map(|((provider, model), value)| {
                (
                    (
                        crate::registry::resolve_alias(&provider.to_ascii_lowercase()).to_owned(),
                        model_key(&model),
                    ),
                    value,
                )
            })
            .collect()
    }
}
/// Looks up one sparse override by provider and normalized model ID.
pub fn lookup_model_caps_override(provider: &str, model: &str) -> Option<ModelCapsOverride> {
    OVERRIDES
        .read()
        .ok()?
        .get(&(
            crate::registry::resolve_alias(&provider.to_ascii_lowercase()).to_owned(),
            model_key(model),
        ))
        .cloned()
}

/// Applies matching sparse override after capability detection.
pub fn apply(provider: &str, model: &str, caps: &mut Capabilities) {
    if let Some(value) = lookup_model_caps_override(provider, model) {
        value.apply_to_capabilities(caps);
    }
}
/// Applies matching sparse override after capability detail limit resolution.
pub fn apply_detail(provider: &str, model: &str, detail: &mut CapabilitiesDetail) {
    if let Some(value) = lookup_model_caps_override(provider, model) {
        value.apply_to_detail(detail);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sparse_override_normalizes_and_pins_false() {
        let value =
            decode_caps_override(br#"{"vision":false,"contextWindow":"200000","ignored":1}"#)
                .expect("object");
        assert_eq!(value.vision, Some(false));
        assert_eq!(value.context_window, Some(200000));
        assert!(!value.is_empty());
        let mut caps = Capabilities {
            reasoning: true,
            ..Capabilities::default()
        };
        value.apply_to_capabilities(&mut caps);
        assert!(!caps.vision && caps.reasoning);
        assert_eq!(caps.context_window, 200000)
    }
    #[test]
    fn non_objects_fail() {
        assert!(decode_caps_override(b"null").is_err());
        assert!(decode_caps_override(b"[]").is_err());
    }

    // go: internal/providers/capsoverride_test.go::TestInstallAndInvalidateModelCapsOverride
    #[test]
    fn install_and_invalidate_model_caps_override() {
        replace(BTreeMap::from([(
            ("antigravity".into(), "claude-sonnet-4".into()),
            decode_caps_override(br#"{"vision":true,"contextWindow":200000}"#).unwrap(),
        )]));

        let got = lookup_model_caps_override("antigravity", "claude-sonnet-4").unwrap();
        assert_eq!(got.context_window, Some(200_000));
        let alias_hit = lookup_model_caps_override("ag", "claude-sonnet-4").unwrap();
        assert_eq!(alias_hit.context_window, Some(200_000));

        replace(BTreeMap::from([(
            ("antigravity".into(), "claude-sonnet-4".into()),
            decode_caps_override(br#"{"pdf":true}"#).unwrap(),
        )]));
        let got = lookup_model_caps_override("antigravity", "claude-sonnet-4").unwrap();
        assert_eq!(got.pdf, Some(true));
        assert_eq!(got.context_window, None);
        assert!(lookup_model_caps_override("antigravity", "unknown-model").is_none());
    }
}
