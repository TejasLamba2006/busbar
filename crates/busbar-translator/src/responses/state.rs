//! Stateful IDs and completed output item collection for Responses streams.
use serde_json::Value;
use std::collections::BTreeMap;

/// Responses API item type discriminator constants.
/// Output message item discriminator.
pub const ITEM_MESSAGE: &str = "message";
/// Output reasoning item discriminator.
pub const ITEM_REASONING: &str = "reasoning";
/// Output function-call item discriminator.
pub const ITEM_FUNCTION_CALL: &str = "function_call";
/// Output custom-tool item discriminator.
pub const ITEM_CUSTOM_TOOL_CALL: &str = "custom_tool_call";

/// Collect completed output items, replacing repeated closes by output index.
#[derive(Debug, Clone, Default)]
pub struct CompletedItems(BTreeMap<usize, Value>);
impl CompletedItems {
    /// Record or replace one output item.
    pub fn insert(&mut self, index: usize, item: Value) {
        self.0.insert(index, item);
    }
    /// Return items in output-index order.
    pub fn into_values(self) -> Vec<Value> {
        self.0.into_values().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn output_order_and_repeated_close_match_stream_indices() {
        let mut items = CompletedItems::default();
        items.insert(2, serde_json::json!({"x":2}));
        items.insert(0, serde_json::json!({"x":0}));
        items.insert(0, serde_json::json!({"x":1}));
        let got = items.into_values();
        assert_eq!(
            got,
            [serde_json::json!({"x":1}), serde_json::json!({"x":2})]
        );
    }
}
