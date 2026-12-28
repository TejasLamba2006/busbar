use super::*;
use crate::{CompactContextOptions, compact_context_by_budget};

fn run(
    messages: Value,
    opts: CompactContextOptions,
) -> (Value, Value, crate::CompactContextResult) {
    let original = json!({"model":"test-model","messages":messages});
    let mut body = original.clone();
    let res = compact_context_by_budget(&mut body, opts);
    (original, body, res)
}
fn opts(window: usize, budget: usize, ratio: f64, preserve: usize) -> CompactContextOptions {
    CompactContextOptions {
        model_context_window: window,
        budget_tokens: budget,
        budget_ratio: ratio,
        preserve_recent_turns: preserve,
    }
}

// go: internal/tokensaver/compact_test.go::TestCompactContextByBudget_TableDriven
#[test]
fn table_driven() {
    let large = "line of tool output data 1234567890\n".repeat(50);
    let error_output = format!(
        "Error: execution failed with exit code 1\n{}",
        "error trace line\n".repeat(30)
    );
    let stub = |body: &Value| {
        body["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .any(|m| {
                m["content"]
                    .as_str()
                    .is_some_and(|c| c.contains("[output compacted:"))
            })
    };

    let (orig, out, res) = run(
        json!([{"role":"system","content":"You are a helpful assistant."},{"role":"user","content":"Hello world"},{"role":"assistant","content":"Hi there!"}]),
        opts(200_000, 0, 0.85, 0),
    );
    assert!(!res.compacted);
    assert_eq!(orig, out, "below threshold remains untouched");

    let (_, out, res) = run(
        json!([
            {"role":"system","content":"System prompt instructions."},
            {"role":"user","content":"Initial user task objective."},
            {"role":"assistant","content":"Running task..."},
            {"role":"tool","tool_call_id":"call_1","content":large},
            {"role":"assistant","content":"I finished the task."},
            {"role":"user","content":"Recent question preserved."}
        ]),
        opts(0, 200, 0.0, 1),
    );
    assert!(res.compacted, "explicit budget threshold");
    assert!(
        out["messages"][0]["content"]
            .as_str()
            .unwrap_or("")
            .contains("instructions")
    );
    assert!(
        out["messages"][1]["content"]
            .as_str()
            .unwrap_or("")
            .contains("Initial")
    );
    assert!(
        out["messages"][5]["content"]
            .as_str()
            .unwrap_or("")
            .contains("preserved")
    );
    assert!(stub(&out));

    let (_, out, res) = run(
        json!([
            {"role":"system","content":"System instructions preserved."},
            {"role":"user","content":"Initial goal preserved."},
            {"role":"tool","tool_call_id":"call_2","content":large},
            {"role":"assistant","content":"Working on it..."},
            {"role":"user","content":"Final question preserved."}
        ]),
        opts(300, 0, 0.85, 1),
    );
    assert!(res.compacted, "85% ratio threshold");
    assert!(
        out["messages"][0]["content"]
            .as_str()
            .unwrap_or("")
            .contains("preserved")
    );
    assert!(
        out["messages"][1]["content"]
            .as_str()
            .unwrap_or("")
            .contains("Initial")
    );
    assert!(
        out["messages"][4]["content"]
            .as_str()
            .unwrap_or("")
            .contains("preserved")
    );
    assert!(stub(&out));

    let (orig, out, res) = run(
        json!([
            {"role":"system","content":"System prompt"},
            {"role":"user","content":"Run command"},
            {"role":"tool","tool_call_id":"call_err","content":error_output},
            {"role":"assistant","content":"Command failed, fixing."},
            {"role":"user","content":"Next step"}
        ]),
        opts(0, 50, 0.0, 1),
    );
    assert!(!res.compacted, "error results are preserved");
    assert_eq!(orig, out);

    let (_, _, res) = run(
        json!([
            {"role":"user","content":"First prompt"},
            {"role":"tool","tool_call_id":"call_old","content":large},
            {"role":"assistant","content":"Turn 1 reply"},
            {"role":"user","content":"Turn 2 user"},
            {"role":"tool","tool_call_id":"call_recent","content":large},
            {"role":"assistant","content":"Turn 2 reply"}
        ]),
        opts(0, 200, 0.0, 2),
    );
    assert!(res.compacted, "protects recent N turns");
}

// go: internal/tokensaver/compact_test.go::TestCompactContextByBudget_ClaudeFormat
#[test]
fn claude_format() {
    let big = "file content dump from tool\n".repeat(60);
    let mut body = json!({"model":"claude-3-5-sonnet-20241022","messages":[
        {"role":"user","content":"Initial prompt"},
        {"role":"assistant","content":[{"type":"tool_use","id":"tu_1","name":"read_file","input":{"path":"foo.txt"}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"tu_1","content":big}]},
        {"role":"assistant","content":"Let me examine this further."},
        {"role":"user","content":"Latest user message"}
    ]});
    let res = compact_context_by_budget(&mut body, opts(0, 150, 0.0, 1));
    assert!(res.compacted, "expected compaction for Claude format");
    let tr = body["messages"][2]["content"][0]["content"]
        .as_str()
        .expect("string");
    assert!(tr.contains("[output compacted:"), "{tr}");
}

// go: internal/tokensaver/compact_test.go::TestCompactContextByBudget_ResponsesInputFormat
#[test]
fn responses_input_format() {
    let big = "responses tool output data\n".repeat(50);
    let mut body = json!({"model":"gpt-4o","input":[
        {"role":"user","content":"Initial input prompt"},
        {"type":"function_call","call_id":"c1","name":"exec"},
        {"type":"function_call_output","call_id":"c1","output":big},
        {"role":"assistant","content":"Done"},
        {"role":"user","content":"Recent input"}
    ]});
    let res = compact_context_by_budget(&mut body, opts(0, 100, 0.0, 1));
    assert!(
        res.compacted,
        "expected Responses input format to be compacted"
    );
    assert!(
        body["input"][2]["output"]
            .as_str()
            .expect("string")
            .contains("[output compacted:")
    );
}

// go: internal/tokensaver/compact_test.go::TestFormatCompactedSummary_MultibyteUTF8
#[test]
fn format_compacted_summary_multibyte_utf8() {
    let text = "こんにちは🌍世界".repeat(50);
    let summary = crate::summary(&text);
    assert!(serde_json::to_string(&json!({"summary": summary})).is_ok());
    assert!(!summary.contains('\u{fffd}'), "{summary:?}");
    assert!(summary.starts_with("こんにちは🌍世界"));
    assert!(summary.ends_with("こんにちは🌍世界"));
}

// go: internal/tokensaver/compact_multibyte_panic_test.go::TestFormatCompactedSummary_MultibyteRuneBoundary
#[test]
fn format_compacted_summary_multibyte_rune_boundary() {
    assert_eq!(
        crate::summary(&"你".repeat(70)),
        "[output compacted: 210 bytes]"
    );
    assert_eq!(
        crate::summary(&"你".repeat(90)),
        "[output compacted: 270 bytes]"
    );
    let got = crate::summary(&"你".repeat(130));
    assert!(
        got.starts_with(&format!("{}\n", "你".repeat(80)))
            && got.ends_with(&format!("\n{}", "你".repeat(40))),
        "{got:?}"
    );
    assert!(
        got.contains("[output compacted: 390 bytes, 1 lines omitted]"),
        "{got:?}"
    );
}

// go: internal/tokensaver/compact_multibyte_panic_test.go::TestCompactContextByBudget_MultibyteToolOutputDoesNotPanic
#[test]
fn multibyte_tool_output_does_not_panic() {
    let mut body = json!({"model":"gpt-4o","messages":[
        {"role":"system","content":"sys"},
        {"role":"user","content":"first task"},
        {"role":"tool","tool_call_id":"call_1","content":"你".repeat(70)},
        {"role":"assistant","content":"done"},
        {"role":"user","content":"follow up"}
    ]});
    let res = compact_context_by_budget(&mut body, opts(0, 10, 0.0, 2));
    assert!(res.compacted && res.compacted_outputs == 1, "{res:?}");
    assert!(serde_json::to_vec(&body).is_ok());
}

// go: internal/tokensaver/compact_final_tool_result_test.go::TestCompactContextByBudget_PreservesFinalToolResult
#[test]
fn preserves_final_tool_result() {
    let older = "older tool output line 1234567890\n".repeat(60);
    let final_output = "freshest tool output line 1234567890\n".repeat(60);
    let call = |id: &str, cmd: &str| json!({"role":"assistant","content":"","tool_calls":[{"id":id,"type":"function","function":{"name":"bash","arguments":json!({"command":cmd}).to_string()}}]});
    let mut body = json!({"model":"test-model","messages":[
        {"role":"system","content":"System prompt"},
        {"role":"user","content":"Initial task"},
        call("c1","ls"),
        {"role":"tool","tool_call_id":"c1","name":"bash","content":older},
        call("c2","pwd"),
        {"role":"tool","tool_call_id":"c2","name":"bash","content":final_output},
        {"role":"assistant","content":"answer"},
        {"role":"user","content":"follow up about the ls output"}
    ]});
    let res = compact_context_by_budget(&mut body, opts(400, 0, 0.0, 0));
    assert!(res.compacted);
    assert_eq!(body["messages"].as_array().map(Vec::len), Some(8));
    assert_eq!(
        body["messages"][5]["content"],
        final_output.as_str(),
        "freshest tool result was compacted"
    );
    assert!(
        body["messages"][3]["content"]
            .as_str()
            .unwrap_or("")
            .contains("[output compacted:")
    );
}

// go: internal/tokensaver/compact_final_tool_result_test.go::TestComputeCompactionCutoff_CoversAdjacentToolResults
#[test]
fn compute_compaction_cutoff_covers_adjacent_tool_results() {
    let items = [
        json!({"role":"user","content":"task"}),
        json!({"role":"tool","tool_call_id":"c1","content":"old"}),
        json!({"role":"assistant","content":"answer"}),
        json!({"role":"user","content":"follow up"}),
    ];
    assert_eq!(crate::cutoff(&items, 2), 2);
    let tool_final = [
        json!({"role":"user","content":"task"}),
        json!({"role":"assistant","content":"","tool_calls":[{"id":"c1","type":"function","function":{"name":"bash"}}]}),
        json!({"role":"tool","tool_call_id":"c1","content":"fresh output"}),
        json!({"role":"assistant","content":"answer"}),
        json!({"role":"user","content":"follow up"}),
    ];
    assert_eq!(crate::cutoff(&tool_final, 2), 2);
}
