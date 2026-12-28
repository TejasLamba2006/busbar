use busbar_chat::combo::{conversation::conversation_fingerprint, strategy::ComboState};
use serde_json::json;
use std::collections::HashMap;

// go: internal/handlers/chat/combo_conversation_affinity_test.go::TestComboConversationSticksToItsAccount
#[test]
fn conversation_sticks_to_first_round_robin_seat() {
    let state = ComboState::default();
    let seats = ["free-pi/model-a", "free-pi/model-b", "free-pi/model-c"].map(str::to_owned);
    let weights = HashMap::new();
    let first = state.order(
        "round-robin",
        &seats,
        "rr-conv",
        1,
        true,
        "conv-alpha",
        &weights,
    );
    for _ in 0..3 {
        let turn = state.order(
            "round-robin",
            &seats,
            "rr-conv",
            1,
            true,
            "conv-alpha",
            &weights,
        );
        assert_eq!(turn[0], first[0]);
    }
    let other = state.order(
        "round-robin",
        &seats,
        "rr-conv",
        1,
        true,
        "conv-beta",
        &weights,
    );
    assert!(!other[0].is_empty());
    let open = ["deepseek/model-a", "deepseek/model-b"].map(str::to_owned);
    let first_open = state.order("round-robin", &open, "rr-open", 1, true, "", &weights);
    let next_open = state.order("round-robin", &open, "rr-open", 1, true, "", &weights);
    assert_ne!(first_open[0], next_open[0]);
}

// go: internal/handlers/chat/combo_conversation_affinity_test.go::TestConversationFingerprintStableForClaudeCodeTurns
#[test]
fn claude_turn_fingerprint_ignores_new_tool_results_and_reminders() {
    let first = json!({"messages":[{"role":"user","content":[{"type":"text","text":"research sql injection defenses"},{"type":"tool_result","tool_use_id":"t1","content":"first result"}]}],"metadata":{"user_id":"{\"device_id\":\"d\",\"account_uuid\":\"a\",\"session_id\":\"sess-1\"}"}});
    let second = json!({"messages":[{"role":"user","content":[{"type":"text","text":"<system-reminder>new reminder</system-reminder>"},{"type":"text","text":"research sql injection defenses"},{"type":"tool_result","tool_use_id":"t2","content":"second, different result"}]}],"metadata":{"user_id":"claude:sess-1"}});
    assert_eq!(
        conversation_fingerprint(&first),
        conversation_fingerprint(&second)
    );

    let a = json!({"messages":[{"role":"user","content":[{"type":"text","text":"compare postgres vs mysql"},{"type":"tool_result","tool_use_id":"t1","content":"r1"}]}]});
    let b = json!({"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"t2","content":"r2 changed"},{"type":"text","text":"compare postgres vs mysql"}]}]});
    assert_eq!(conversation_fingerprint(&a), conversation_fingerprint(&b));
    assert_ne!(
        conversation_fingerprint(&a),
        conversation_fingerprint(
            &json!({"messages":[{"role":"user","content":"summarize this repo"}]})
        )
    );
    assert!(
        !conversation_fingerprint(&json!({"messages":[{"role":"user","content":"hello"}]}))
            .is_empty()
    );
    assert!(!conversation_fingerprint(&json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"x"}}]}]})).is_empty());
    assert!(conversation_fingerprint(&json!({"messages":[]})).is_empty());
}
