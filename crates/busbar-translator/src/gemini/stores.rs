//! Seams for the conversation-scoped stores and the thinking planner the
//! request/response translators consult.

use serde_json::{Map, Value};

/// Thought-signature and tool-call-name memory shared across turns.
///
/// A signature is only valid for the call it was issued for, so lookups are
/// namespaced by conversation (`session_id`) and, for bare-key clients, by API key.
pub trait GeminiStores: Send + Sync {
    /// Signature previously stored for a tool-call id, or empty.
    fn thought_signature(
        &self,
        tool_call_id: &str,
        session_id: &str,
        model: &str,
        api_key_id: &str,
    ) -> String;
    /// Remember the signature issued for a tool-call id.
    fn store_thought_signature(
        &self,
        tool_call_id: &str,
        signature: &str,
        session_id: &str,
        model: &str,
        api_key_id: &str,
    );
    /// Tool name a tool-call id was minted for, or empty.
    fn tool_call_name(&self, tool_call_id: &str, session_id: &str) -> String;
    /// Remember which tool a tool-call id belongs to.
    fn store_tool_call_name(&self, tool_call_id: &str, name: &str, session_id: &str);
}

/// Stores that remember nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoStores;

impl GeminiStores for NoStores {
    fn thought_signature(&self, _: &str, _: &str, _: &str, _: &str) -> String {
        String::new()
    }
    fn store_thought_signature(&self, _: &str, _: &str, _: &str, _: &str, _: &str) {}
    fn tool_call_name(&self, _: &str, _: &str) -> String {
        String::new()
    }
    fn store_tool_call_name(&self, _: &str, _: &str, _: &str) {}
}

/// Resolved `generationConfig.thinkingConfig` for a model and request.
#[derive(Debug, Clone, PartialEq)]
pub struct ThinkingPlan {
    /// The `thinkingConfig` object.
    pub config: Map<String, Value>,
    /// Minimum `maxOutputTokens` the thinking mode needs; 0 for none.
    pub output_floor: u64,
    /// The model's output-token ceiling; 0 when unknown.
    pub max_output: u64,
}

/// Maps the client's reasoning intent onto Gemini's thinking wire format.
pub trait ThinkingPlanner: Send + Sync {
    /// `body` is the OpenAI request; `include_thoughts` is the client's explicit opt in/out.
    fn plan(
        &self,
        model: &str,
        body: &Value,
        include_thoughts: Option<bool>,
    ) -> Option<ThinkingPlan>;
}

/// Planner for callers that never forward thinking settings.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoThinking;

impl ThinkingPlanner for NoThinking {
    fn plan(&self, _: &str, _: &Value, _: Option<bool>) -> Option<ThinkingPlan> {
        None
    }
}
