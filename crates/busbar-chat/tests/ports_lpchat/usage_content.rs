use busbar_chat::log_content::extract_content;
use busbar_chat::usage_log::MAX_MESSAGE_CONTENT_LEN;
use serde_json::json;

// go: internal/handlers/chat/usage_test.go::TestExtractContentKeepsClaudeToolBlocks
#[test]
fn claude_tool_and_thinking_blocks_keep_useful_previews() {
    let got = extract_content(Some(&json!([
        {"type":"tool_use","id":"t1","name":"Bash","input":{"command":"ls"}},
        {"type":"tool_result","tool_use_id":"t1","content":"NEEDLE-RESULT"},
        {"type":"thinking","thinking":"NEEDLE-THOUGHT"}
    ])));
    for want in ["tool_use Bash", "NEEDLE-RESULT", "NEEDLE-THOUGHT"] {
        assert!(got.contains(want), "missing {want:?}: {got:?}");
    }
}

// go: internal/handlers/chat/usage_test.go::TestExtractContentKeepsPlainText
#[test]
fn plain_text_blocks_stay_unchanged() {
    assert_eq!(extract_content(Some(&json!([{"type":"text","text":"hello"}]))), "hello");
    assert_eq!(extract_content(Some(&json!("already a string"))), "already a string");
}

// go: internal/handlers/chat/usage_test.go::TestExtractContentThinkingPayloadIsChecked
#[test]
fn thinking_blocks_with_missing_or_nontext_payload_are_logged_safely() {
    for block in [json!({"type":"thinking"}), json!({"type":"thinking","thinking":null}), json!({"type":"thinking","thinking":42}), json!({"type":"thinking","thinking":{"a":1}})] {
        assert!(!extract_content(Some(&json!([block]))).is_empty());
    }
}

// go: internal/handlers/chat/usage_test.go::TestExtractContentBudgetIsShared
#[test]
fn preview_budget_is_shared_across_blocks_and_bounds_one_large_block() {
    let blocks = (0..200).map(|_| json!({"type":"text","text":"x".repeat(500)})).collect::<Vec<_>>();
    // Go allows the " ..." marker and the truncation suffix on top of the budget.
    let got = extract_content(Some(&json!(blocks)));
    assert!(got.len() <= MAX_MESSAGE_CONTENT_LEN + 100, "preview grew with the block count: {} bytes", got.len());
    let one = extract_content(Some(&json!([{"type":"text","text":"x".repeat(100_000)}])));
    assert!(one.len() <= MAX_MESSAGE_CONTENT_LEN + 100, "single oversized block not bounded: {} bytes", one.len());
}

// go: internal/handlers/chat/usage_test.go::TestExtractContentDoesNotMarshalToolInput
#[test]
fn tool_preview_never_serializes_large_input() {
    let got = extract_content(Some(&json!([{"type":"tool_use","name":"Bash","input":{"command":"A".repeat(100_000)}}])));
    assert!(got.len() <= 200, "tool input leaked: {} bytes", got.len());
    assert!(got.contains("tool_use Bash"));
}

// go: internal/handlers/chat/usage_test.go::TestExtractContentDoesNotRecurseToolResult
#[test]
fn tool_result_preview_does_not_recurse_nested_blocks() {
    let nested = json!([{"type":"text","text":"A".repeat(200)},{"type":"text","text":"B".repeat(200)}]);
    let got = extract_content(Some(&json!([{"type":"tool_result","tool_use_id":"t","content":nested}])));
    assert!(got.len() <= 200, "nested result traversed: {} bytes", got.len());
    let plain = extract_content(Some(&json!([{"type":"tool_result","tool_use_id":"t","content":"NEEDLE-RESULT"}])));
    assert!(plain.contains("NEEDLE-RESULT"));
}

// go: internal/handlers/chat/usage_test.go::TestExtractContentBudgetHoldsForLastBlock
#[test]
fn final_block_and_tool_markers_stay_within_preview_budget() {
    let blocks = json!([
        {"type":"text","text":"A".repeat(MAX_MESSAGE_CONTENT_LEN - 10)},
        {"type":"text","text":"B".repeat(MAX_MESSAGE_CONTENT_LEN)}
    ]);
    assert!(extract_content(Some(&blocks)).len() <= MAX_MESSAGE_CONTENT_LEN);
    let tools = (0..100).map(|_| json!({"type":"tool_use","name":"n".repeat(90)})).collect::<Vec<_>>();
    assert!(extract_content(Some(&json!(tools))).len() <= MAX_MESSAGE_CONTENT_LEN + 4);
}
