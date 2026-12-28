use busbar_chat::tool_history::{repair_tool_call_ids, tool_call_ids_need_repair};
use serde_json::{Value, json};

// go: internal/handlers/chat/tool_repair_gate_test.go::TestToolCallIDsNeedRepairAnswersBothWays
#[test]
fn repair_gate_identifies_broken_ids_and_ignores_clean_requests() {
    for (body, needs_repair) in [
        (r#"{"messages":[{"role":"assistant","content":"x","tool_calls":[{"id":"","type":"function","function":{"name":"bash"}}]}]}"#, true),
        (r#"{"messages":[{"role":"tool","content":"out"}]}"#, true),
        (r#"{"messages":[{"role":"assistant","tool_calls":[{"id":"call_1"}]},{"role":"tool","tool_call_id":"call_1"}]}"#, false),
        (r#"{"messages":[{"role":"user","content":"hi"}]}"#, false),
        (r#"{"model":"gpt-5","stream":true}"#, false),
        (r#"{"messages":[{"role":"assistant","content":"plain"}]}"#, false),
        (r#"{"messages":[{"role":"tool","tool_call_id":"call_9"}]}"#, false),
    ] {
        let mut value: Value = serde_json::from_str(body).expect("valid test JSON");
        assert_eq!(tool_call_ids_need_repair(&value), needs_repair, "body: {body}");
        let before = value.clone();
        repair_tool_call_ids(&mut value);
        if !needs_repair {
            assert_eq!(value, before, "clean body changed: {body}");
        }
    }
}

// go: internal/handlers/chat/tool_repair_gate_test.go::TestRepairToolCallIDsInJSONPassesACleanBodyThrough
#[test]
fn clean_tool_repair_leaves_body_unchanged() {
    let clean = json!({"messages":[{"role":"assistant","tool_calls":[{"id":"call_1"}]},{"role":"tool","tool_call_id":"call_1"}]});
    let mut got = clean.clone();
    repair_tool_call_ids(&mut got);
    assert_eq!(got, clean);
}

// go: internal/handlers/chat/tool_repair_gate_test.go::TestRepairToolCallIDsInJSONStillRepairs
#[test]
fn missing_tool_call_ids_are_repaired_before_upstream_dispatch() {
    let mut broken = json!({"messages":[{"role":"assistant","tool_calls":[{"id":""}]},{"role":"tool","content":"out"}]});
    repair_tool_call_ids(&mut broken);
    assert_eq!(broken["messages"][1]["tool_call_id"], "call_0_0");
}
