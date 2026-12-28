use super::*;
use crate::deduplicate_tool_outputs;

fn large(lines: usize) -> String {
    (0..lines)
        .map(|i| format!("build step {i} completed with detailed diagnostic output line\n"))
        .collect()
}

fn chat_body(content: &str, repeat: usize) -> Value {
    let mut msgs = vec![json!({"role":"user","content":"run the build twice"})];
    for _ in 0..repeat {
        msgs.push(json!({"role":"assistant","tool_calls":[{"id":"call_x","type":"function","function":{"name":"bash","arguments":"{\"command\":\"make build\"}"}}]}));
        msgs.push(json!({"role":"tool","tool_call_id":"call_x","name":"bash","content":content}));
    }
    json!({"model":"m","messages":msgs})
}

fn folds(mut body: Value) -> (bool, Value) {
    (deduplicate_tool_outputs(&mut body), body)
}

// go: internal/tokensaver/dedup_test.go::TestDedupToolOutputs_FoldsRepeatedToolResult
#[test]
fn folds_repeated_tool_result() {
    let content = large(60);
    let body = chat_body(&content, 2);
    let before = serde_json::to_vec(&body).expect("marshal").len();
    let (ok, out) = folds(body);
    assert!(ok, "expected the repeated tool result to be deduplicated");
    assert!(serde_json::to_vec(&out).expect("marshal").len() < before);
    let tools: Vec<&str> = out["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter(|m| m["role"] == "tool")
        .filter_map(|m| m["content"].as_str())
        .collect();
    assert_eq!(tools.len(), 2);
    assert_eq!(
        tools[0], content,
        "the first occurrence must stay byte-for-byte intact"
    );
    assert!(
        tools[1].contains("duplicate tool output")
            && tools[1].contains("sha256 ")
            && tools[1].contains("2 message(s) earlier"),
        "{}",
        tools[1]
    );
    assert!(
        !tools[1].contains("build step 5 "),
        "the stub leaked payload content"
    );
}

// go: internal/tokensaver/dedup_test.go::TestDedupToolOutputs_Deterministic
#[test]
fn deterministic() {
    let body = chat_body(&large(60), 3);
    let (ok1, first) = folds(body.clone());
    let (ok2, second) = folds(body);
    assert!(ok1 && ok2);
    assert_eq!(first.to_string(), second.to_string());
}

// go: internal/tokensaver/dedup_test.go::TestDedupToolOutputs_FoldIsAFixedPoint
#[test]
fn fold_is_a_fixed_point() {
    let (ok, mut once) = folds(chat_body(&large(60), 2));
    assert!(ok);
    assert!(
        !deduplicate_tool_outputs(&mut once),
        "a second pass over a folded body folded again"
    );
}

// go: internal/tokensaver/dedup_test.go::TestDedupToolOutputs_LeavesDistinctAndSingleOutputsAlone
#[test]
fn leaves_distinct_and_single_outputs_alone() {
    assert!(
        !folds(chat_body(&large(60), 1)).0,
        "a single output must not be rewritten"
    );
    let a = large(60);
    let b = format!("{}\nextra trailing line\n", large(60));
    let body = json!({"messages":[
        {"role":"tool","tool_call_id":"c1","name":"bash","content":a},
        {"role":"tool","tool_call_id":"c2","name":"bash","content":b}
    ]});
    assert!(!folds(body).0, "distinct outputs must not be folded");
}

// go: internal/tokensaver/dedup_test.go::TestDedupToolOutputs_LeavesSmallRepeatsAlone
#[test]
fn leaves_small_repeats_alone() {
    let small = "short line\n".repeat(20);
    let body = json!({"messages":[
        {"role":"tool","tool_call_id":"c1","name":"bash","content":small},
        {"role":"tool","tool_call_id":"c2","name":"bash","content":small}
    ]});
    assert!(!folds(body).0);
}

// go: internal/tokensaver/dedup_test.go::TestDedupToolOutputs_ByteGainGuard
#[test]
fn byte_gain_guard() {
    let payload = "处理构建日志的详细信息以压缩上下文窗口".repeat(9);
    assert!(
        (500..=600).contains(&payload.len()),
        "{} bytes",
        payload.len()
    );
    let body = json!({"messages":[
        {"role":"tool","tool_call_id":"c1","name":"bash","content":payload},
        {"role":"tool","tool_call_id":"c2","name":"bash","content":payload}
    ]});
    assert!(
        !folds(body).0,
        "a reference that costs over half the payload must not be written"
    );
}

// go: internal/tokensaver/dedup_test.go::TestDedupToolOutputs_SkipsErrorsAndProtectedTools
#[test]
fn skips_errors_and_protected_tools() {
    let content = large(60);
    let dup = |name: &str, is_error: bool| {
        let mut msgs = Vec::new();
        for id in ["c1", "c2"] {
            msgs.push(json!({"role":"assistant","tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":"{}"}}]}));
            msgs.push(json!({"role":"tool","tool_call_id":id,"name":name,"content":content,"is_error":is_error}));
        }
        json!({"messages":msgs})
    };
    assert!(!folds(dup("bash", true)).0, "an error result was folded");
    for name in ["read", "Read", "grep", "edit", "write", "patch"] {
        assert!(
            !folds(dup(name, false)).0,
            "protected tool {name:?} was folded"
        );
    }
}

// go: internal/tokensaver/dedup_test.go::TestDedupToolOutputs_AllShapes
#[test]
fn all_shapes() {
    let content = large(60);
    let mark = "duplicate tool output";
    let (ok, out) = folds(json!({"input":[
        {"type":"function_call","call_id":"f1","name":"shell"},
        {"type":"function_call_output","call_id":"f1","output":content},
        {"type":"function_call","call_id":"f2","name":"shell"},
        {"type":"function_call_output","call_id":"f2","output":content}
    ]}));
    assert!(ok, "Responses function_call_output");
    assert_eq!(out.to_string().matches(mark).count(), 1);

    let (ok, out) = folds(json!({"messages":[
        {"role":"assistant","content":[{"type":"tool_use","id":"tu1","name":"terminal","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"tu1","content":content}]},
        {"role":"assistant","content":[{"type":"tool_use","id":"tu2","name":"terminal","input":{}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"tu2","content":content}]}
    ]}));
    assert!(
        ok && out.to_string().contains(mark),
        "Claude tool_result blocks"
    );

    let part = || json!([{"type":"text","text":content}]);
    let (ok, out) = folds(json!({"messages":[
        {"role":"tool","tool_call_id":"c1","name":"bash","content":part()},
        {"role":"tool","tool_call_id":"c2","name":"bash","content":part()}
    ]}));
    assert!(ok && out.to_string().contains(mark), "array content blocks");
}
