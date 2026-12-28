//! Catalog-backed [`ModelCaps`] and [`ThinkingPlanner`] for the Gemini request translator.

use busbar_providers::caps::{get_capabilities_for_model, get_thinking_levels};
use serde_json::{Value, json};

use super::request::{ModelCaps, ThinkingPlan, ThinkingPlanner};
use crate::thinking::{extract, gemini_config_for};

/// Capability lookups answered by the `busbar-providers` catalog. The capability rows are model
/// patterns with no provider scope, so lookups are provider-agnostic by design: a vendor prefix on
/// the model id is stripped and the global row for the bare id decides.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProviderCaps;

impl ModelCaps for ProviderCaps {
    fn supports_thinking(&self, _provider: &str, model: &str) -> bool {
        get_capabilities_for_model("", model).reasoning
    }
    fn thinking_format(&self, _provider: &str, model: &str) -> Option<&str> {
        let format = get_capabilities_for_model("", model).thinking_format;
        // The catalog owns the format strings; only the fixed set below can occur.
        ["gemini-level", "gemini-budget"]
            .into_iter()
            .find(|candidate| *candidate == format)
    }
    fn max_output_tokens(&self, _provider: &str, model: &str) -> Option<u64> {
        Some(u64::from(get_capabilities_for_model("", model).max_output)).filter(|n| *n > 0)
    }
    /// Always empty: [`ProviderThinkingPlanner`] resolves the level set itself.
    fn supported_thinking_levels(&self, _provider: &str, _model: &str) -> &[String] {
        &[]
    }
}

/// Maps the client's reasoning request onto Gemini's `thinkingConfig` using catalog capabilities.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProviderThinkingPlanner;

impl ThinkingPlanner for ProviderThinkingPlanner {
    fn plan(&self, model: &str, body: &Value, _caps: &dyn ModelCaps) -> Option<ThinkingPlan> {
        // Same precedence as the unified pass: reasoning_effort, then the thinking object, then
        // thinking_budget.
        let mut probe = serde_json::Map::new();
        if let Some(effort) = body
            .get("reasoning_effort")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            probe.insert("reasoning_effort".into(), json!(effort));
        }
        if let Some(thinking) = body.get("thinking").filter(|v| v.is_object()) {
            probe.insert(
                "thinking".into(),
                json!({
                    "type": thinking.get("type").cloned().unwrap_or(Value::Null),
                    "budget_tokens": thinking.get("budget_tokens").cloned().unwrap_or(Value::Null),
                }),
            );
        }
        if let Some(budget) = body.get("thinking_budget").filter(|v| v.is_number()) {
            probe.insert("thinking_budget".into(), budget.clone());
            probe.insert("enable_thinking".into(), json!(true));
        }
        let intent = extract(&Value::Object(probe))?;
        // includeThoughts defaults to true while thinking is active on the wire; the client can
        // opt out with include_thoughts / includeThoughts.
        let include = ["include_thoughts", "includeThoughts"]
            .iter()
            .find_map(|key| body.get(*key).and_then(Value::as_bool));
        let caps = get_capabilities_for_model("", model);
        let supported: Vec<String> = get_thinking_levels("", model)
            .into_iter()
            .map(str::to_owned)
            .collect();
        let range = caps
            .thinking_range
            .map(|r| (i64::from(r.min), i64::from(r.max)));
        let (config, floor) = gemini_config_for(
            Some(&intent),
            &caps.thinking_format,
            caps.can_disable_thinking(),
            range,
            include,
            &supported,
        );
        Some(ThinkingPlan {
            config: config?,
            output_floor: floor.max(0) as u64,
        })
    }
}
