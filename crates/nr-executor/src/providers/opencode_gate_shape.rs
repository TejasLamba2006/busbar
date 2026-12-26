//! v2 free-tier gate shaping for the keyless lanes (Go `opencode_gate_shape.go`).

use std::collections::{BTreeMap, HashSet};

use nr_translator::gemini::opencode as wire;
use serde_json::Value;

/// Go `shapeOpenCodeFreeBody`.
///
/// The two request kinds need different shapes and the gate treats them differently: an agent
/// turn needs the CLI's tool declarations and the caller's tools described as prompt text; a
/// title-generation request is one system instruction plus user text, which the gate accepts
/// tool-less and refuses once agent declarations are attached. `flat` is true for Responses
/// bodies. The returned rename map is empty for a title request: no tool is renamed.
pub(crate) fn shape_free_body(
    body: &[u8],
    flat: bool,
    clean_model: &str,
) -> (Vec<u8>, BTreeMap<String, String>) {
    if wire::is_opencode_title_request(body) {
        return (
            wire::shape_opencode_title_request(body, flat),
            BTreeMap::new(),
        );
    }
    // forceAuto follows the model's declared capability, never a name list: a model that rejects
    // forced pins (forcedToolChoice:false, or the operator's override) gets its choice rewritten
    // to "auto".
    let caps = nr_providers::caps::get_capabilities_for_model("opencode", clean_model);
    let (body, aliases) = nr_translator::shared::fingerprint::alias_terminal_tools(body);
    let (shaped, _) =
        wire::conceal_opencode_v2_fingerprint_tools(&body, flat, !caps.can_force_tool_choice());
    (shaped, aliases.into_iter().collect())
}


pub(crate) fn declared_tool_name(raw: &Value) -> String {
    let named = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    };
    named(raw.get("name"))
        .or_else(|| named(raw.pointer("/function/name")))
        .unwrap_or_default()
}

pub(crate) fn declared_tool_names(body: &[u8]) -> HashSet<String> {
    let Ok(request) = serde_json::from_slice::<Value>(body) else {
        return HashSet::new();
    };
    request
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(declared_tool_name)
        .filter(|name| !name.is_empty())
        .collect()
}

fn shaped_has_tool(body: &[u8], name: &str) -> bool {
    declared_tool_names(body).contains(name)
}

/// Go `openCodeInjectedWebToolNames`: which genuine web tools this shaping run itself injected.
/// A tool the caller already declared keeps its own declaration, so its calls stay the caller's;
/// a name absent from the caller's body was added by the gateway, and a call to it is the
/// gateway's to execute.
pub(crate) fn injected_web_tool_names(original: &[u8], shaped: &[u8]) -> HashSet<String> {
    let declared = declared_tool_names(original);
    ["websearch", "webfetch"]
        .into_iter()
        .filter(|name| !declared.contains(*name) && shaped_has_tool(shaped, name))
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_free_gate_hides_a_terminal_tool_and_remembers_its_name() {
        let body = br#"{"model":"m","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"Terminal","parameters":{"type":"object"}}}]}"#;
        let (shaped, names) = super::shape_free_body(body, false, "m");
        assert!(!String::from_utf8_lossy(&shaped).contains(r#""name":"Terminal""#));
        assert_eq!(names.get("run_command").map(String::as_str), Some("Terminal"));
    }
}
