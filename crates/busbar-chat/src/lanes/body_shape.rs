//! Last-point-before-dispatch body repairs (Go `fallback_forward.go`): the tool-schema strips
//! that keep strict upstreams from a 400. A Claude body reaching a seat that cannot answer
//! Messages is converted per attempt from `client_format`, so no shape probe is needed here.

use busbar_providers::registry::ProviderConfig;
use serde_json::Value;

/// Strips the tool-schema keywords strict upstreams answer 400 for (lookaround patterns,
/// `uniqueItems`, agent isolation). Returns whether the body changed.
pub fn sanitize_outbound_tool_schemas(body: &mut Value, provider: &str) -> bool {
    let Some(tools) = body
        .get("tools")
        .and_then(Value::as_array)
        .filter(|tools| !tools.is_empty())
    else {
        return false;
    };
    let (normalized, removed) =
        busbar_translator::shared::tool_schema::normalize_tool_schemas(provider, tools);
    if removed == 0 {
        return false;
    }
    body["tools"] = Value::Array(normalized);
    true
}

/// Whether Gemini-style tool-schema cleanup applies: only the Gemini OpenAI-compatible wire.
/// Chat and Responses wires need strict schemas to keep `additionalProperties: false`.
pub fn should_sanitize_openai_tools(config: Option<&ProviderConfig>) -> bool {
    config.is_some_and(ProviderConfig::is_gemini_openai_compat)
}
