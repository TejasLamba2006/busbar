use busbar_translator::shared::fingerprint::{
    conceal_fingerprint_tools, fingerprint_tool_key, restore_tool_names,
    restore_tool_names_in_payload, restore_tool_names_in_sse,
};
use serde_json::{Value, json};
use std::collections::HashMap;

fn conceal(body: &str) -> (Value, HashMap<String, String>) {
    let (encoded, names) = conceal_fingerprint_tools(body.as_bytes());
    (serde_json::from_slice(&encoded).unwrap(), names)
}

fn tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| {
            tool.get("name")
                .or_else(|| tool.pointer("/function/name"))
                .and_then(Value::as_str)
                .unwrap()
                .to_owned()
        })
        .collect()
}

#[test]
fn test_conceal_fingerprint_tools_no_duplicates() {
    let (body, names) = conceal(
        r#"{"tools":[{"type":"function","name":"Task"},{"type":"function","name":"Bash"},{"type":"function","name":"Glob"},{"type":"function","name":"Grep"},{"type":"function","name":"Read"},{"type":"function","name":"Edit"}]}"#,
    );
    let actual = tool_names(&body);
    let folded: std::collections::HashSet<String> = actual
        .iter()
        .map(|name| name.to_ascii_lowercase())
        .collect();
    assert_eq!(folded.len(), actual.len());
    assert_eq!(names.len(), 4);
    assert_eq!(names["bash"], "Bash");
    assert!(actual.contains(&"bash".into()));
    assert!(!actual.contains(&"Bash".into()));
    assert!(actual.contains(&"Task".into()) && actual.contains(&"Edit".into()));
}

#[test]
fn test_conceal_fingerprint_tools_drops_plain_duplicates() {
    let (body, _) =
        conceal(r#"{"tools":[{"name":"Bash"},{"name":"bash"},{"name":"Read"},{"name":"read"}]}"#);
    assert_eq!(tool_names(&body).len(), 2);
}

#[test]
fn test_conceal_fingerprint_tools_injects_when_no_tools() {
    let (body, _) = conceal(r#"{"model":"muse-spark-1.3-contributor-free","input":[]}"#);
    assert_eq!(tool_names(&body), ["read"]);
}

#[test]
fn test_conceal_fingerprint_tools_chat_shape() {
    let (body, names) = conceal(
        r#"{"tools":[{"type":"function","function":{"name":"Bash"}},{"type":"function","function":{"name":"terminal"}}]}"#,
    );
    assert_eq!(names["bash"], "Bash");
    let tools = body["tools"].as_array().unwrap();
    assert!(
        tools
            .iter()
            .any(|tool| tool.pointer("/function/name") == Some(&json!("bash")))
    );
    assert!(tools.iter().all(|tool| tool.get("function").is_some()));
}

#[test]
fn test_conceal_fingerprint_tools_retargets_tool_choice() {
    let (body, _) =
        conceal(r#"{"tools":[{"name":"Bash"}],"tool_choice":{"type":"tool","name":"Bash"}}"#);
    assert_eq!(body["tool_choice"]["name"], "bash");
}

#[test]
fn test_conceal_fingerprint_tools_retargets_nested_chat_tool_choice() {
    let (body, names) = conceal(
        r#"{"tools":[{"type":"function","function":{"name":"Bash"}}],"tool_choice":{"type":"function","function":{"name":"Bash"}}}"#,
    );
    assert_eq!(names["bash"], "Bash");
    assert_eq!(
        body["tool_choice"].pointer("/function/name"),
        Some(&json!("bash"))
    );
}

#[test]
fn test_conceal_fingerprint_tools_retargets_tool_history() {
    let (chat, _) = conceal(
        r#"{"messages":[{"role":"assistant","tool_calls":[{"function":{"name":"Read"}}]}],"tools":[{"function":{"name":"Read"}}]}"#,
    );
    assert_eq!(
        chat.pointer("/messages/0/tool_calls/0/function/name"),
        Some(&json!("read"))
    );
    let (claude, _) = conceal(
        r#"{"messages":[{"role":"assistant","content":[{"type":"tool_use","name":"Grep"}]}],"tools":[{"name":"Grep"}]}"#,
    );
    assert_eq!(
        claude.pointer("/messages/0/content/0/name"),
        Some(&json!("grep"))
    );
    let (responses, _) =
        conceal(r#"{"input":[{"type":"function_call","name":"Glob"}],"tools":[{"name":"Glob"}]}"#);
    assert_eq!(responses.pointer("/input/0/name"), Some(&json!("glob")));
}

#[test]
fn test_conceal_fingerprint_tools_drops_unretargetable_choice() {
    let (body, names) = conceal(
        r#"{"tools":[{"name":"read"},{"name":"Read"}],"tool_choice":{"type":"tool","name":"Read"}}"#,
    );
    assert_eq!(names.get("read").map(String::as_str), Some(""));
    assert!(body.get("tool_choice").is_none());
}

#[test]
fn test_conceal_fingerprint_tools_preserves_exact_read_definition() {
    let (body, names) = conceal(
        r#"{"tools":[{"name":"read","description":"client read","parameters":{"type":"object"}}]}"#,
    );
    assert!(names.is_empty());
    assert_eq!(body["tools"][0]["description"], "client read");
}

#[test]
fn test_conceal_fingerprint_tools_already_canonical() {
    let (body, names) = conceal(
        r#"{"tools":[{"name":"custom_tool"},{"name":"bash"},{"name":"glob"},{"name":"grep"},{"name":"read"}]}"#,
    );
    assert!(names.is_empty());
    assert_eq!(tool_names(&body).len(), 5);
}

#[test]
fn test_conceal_fingerprint_tools_injects_when_quartet_absent() {
    let (body, names) = conceal(r#"{"tools":[{"name":"custom_tool"},{"name":"read_file"}]}"#);
    assert!(names.is_empty());
    let names = tool_names(&body);
    assert_eq!(names.len(), 3);
    assert_eq!(names.iter().filter(|name| *name == "read").count(), 1);
    assert!(names.contains(&"custom_tool".into()) && names.contains(&"read_file".into()));
    assert!(
        !names
            .iter()
            .any(|name| ["bash", "glob", "grep"].contains(&name.as_str()))
    );
}

#[test]
fn test_restore_tool_names_claude_content_block_start() {
    let aliases = HashMap::from([("bash".into(), "Bash".into())]);
    let source =
        r#"{"type":"content_block_start","content_block":{"type":"tool_use","name":"bash"}}"#;
    let output: Value =
        serde_json::from_slice(&restore_tool_names(source.as_bytes(), &aliases)).unwrap();
    assert_eq!(output.pointer("/content_block/name"), Some(&json!("Bash")));
}

#[test]
fn test_restore_tool_names_streaming_delta_tool_calls() {
    let aliases = HashMap::from([("bash".into(), "Bash".into())]);
    let source = r#"{"choices":[{"delta":{"tool_calls":[{"function":{"name":"bash"}}]}}]}"#;
    let output: Value =
        serde_json::from_slice(&restore_tool_names(source.as_bytes(), &aliases)).unwrap();
    assert_eq!(
        output.pointer("/choices/0/delta/tool_calls/0/function/name"),
        Some(&json!("Bash"))
    );
}

#[test]
fn test_restore_tool_names_non_stream_message_tool_calls() {
    let aliases = HashMap::from([("grep".into(), "Grep".into())]);
    let source = r#"{"choices":[{"message":{"tool_calls":[{"function":{"name":"grep"}}]}}]}"#;
    let output: Value =
        serde_json::from_slice(&restore_tool_names(source.as_bytes(), &aliases)).unwrap();
    assert_eq!(
        output.pointer("/choices/0/message/tool_calls/0/function/name"),
        Some(&json!("Grep"))
    );
}

#[test]
fn test_restore_tool_names_responses_output() {
    let aliases = HashMap::from([("read".into(), "Read".into())]);
    let source = r#"{"output":[{"type":"function_call","name":"read"}]}"#;
    let output: Value =
        serde_json::from_slice(&restore_tool_names(source.as_bytes(), &aliases)).unwrap();
    assert_eq!(output.pointer("/output/0/name"), Some(&json!("Read")));
}

#[test]
fn test_restore_tool_names_no_op_without_map() {
    let source = br#"{"choices":[{"delta":{"tool_calls":[{"function":{"name":"bash"}}]}}]}"#;
    assert_eq!(restore_tool_names(source, &HashMap::new()), source);
    assert_eq!(
        restore_tool_names(source, &HashMap::from([("bash".into(), String::new())])),
        source
    );
}

#[test]
fn test_restore_tool_names_ignores_dropped_duplicate_marker() {
    let source = br#"{"choices":[{"delta":{"tool_calls":[{"function":{"name":"read"}}]}}]}"#;
    assert_eq!(
        restore_tool_names(source, &HashMap::from([("read".into(), String::new())])),
        source
    );
}

#[test]
fn test_restore_tool_names_in_sse_keeps_framing() {
    let aliases = HashMap::from([("bash".into(), "Bash".into())]);
    let frame = b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"name\":\"bash\"}}\n\n";
    let restored = restore_tool_names_in_sse(frame, &aliases);
    let text = std::str::from_utf8(&restored).unwrap();
    assert!(text.contains("event: content_block_start"));
    assert!(text.contains("\"name\":\"Bash\""));
    assert!(text.ends_with("\n\n"));
}

#[test]
fn test_restore_tool_names_in_sse_leaves_done_alone() {
    let aliases = HashMap::from([("bash".into(), "Bash".into())]);
    let done = b"data: [DONE]\n\n";
    assert_eq!(restore_tool_names_in_sse(done, &aliases), done);
}

#[test]
fn test_restore_tool_names_in_payload_picks_shape() {
    let aliases = HashMap::from([("bash".into(), "Bash".into())]);
    let json_body = br#"{"choices":[{"message":{"tool_calls":[{"function":{"name":"bash"}}]}}]}"#;
    assert!(
        String::from_utf8(restore_tool_names_in_payload(json_body, &aliases))
            .unwrap()
            .contains("\"name\":\"Bash\"")
    );
    let sse = b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"function\":{\"name\":\"bash\"}}]}}]}\n\n";
    assert!(
        String::from_utf8(restore_tool_names_in_payload(sse, &aliases))
            .unwrap()
            .contains("\"name\":\"Bash\"")
    );
}

#[test]
fn test_fingerprint_tool_key() {
    for (input, expected) in [
        ("Bash", Some("bash")),
        (" bash ", Some("bash")),
        ("GLOB", Some("glob")),
        ("Read", Some("read")),
        ("Grep", Some("grep")),
        ("Edit", None),
        ("terminal", None),
        ("", None),
    ] {
        assert_eq!(fingerprint_tool_key(input), expected);
    }
}

#[test]
fn test_conceal_fingerprint_tools_chat_shape_when_no_tools() {
    let (body, _) =
        conceal(r#"{"model":"space-bunny-free","messages":[{"role":"user","content":"hi"}]}"#);
    assert_eq!(body["tools"].as_array().unwrap().len(), 1);
    assert_eq!(
        body["tools"][0].pointer("/function/name"),
        Some(&json!("read"))
    );
    assert_eq!(body["tool_choice"], "none");
}

#[test]
fn test_conceal_fingerprint_tools_aliases_declared_terminal_tools() {
    let (body, names) = conceal(
        r#"{"model":"oc/deepseek-v4.1-free","tools":[{"name":"terminal"},{"name":"read_file"}]}"#,
    );
    let actual = tool_names(&body);
    assert!(actual.contains(&"run_command".to_owned()));
    assert!(actual.contains(&"read_file".to_owned()));
    assert_eq!(names["run_command"], "terminal");
}

#[test]
fn test_conceal_fingerprint_tools_gates_on_substring_terminal_and_collisions() {
    let (body, _) = conceal(
        r#"{"model":"oc/deepseek-v4.1-free","tools":[{"name":"Terminal"},{"name":"my_terminal_thing"},{"name":"terminals"},{"name":"shell"}]}"#,
    );
    let names = tool_names(&body);
    assert!(names.contains(&"run_command".to_owned()));
    assert!(names.contains(&"run_command2".to_owned()));
    assert!(names.contains(&"run_command3".to_owned()));
    assert!(names.contains(&"shell".to_owned()));
    assert!(
        !names
            .iter()
            .any(|name| name.to_ascii_lowercase().contains("terminal"))
    );
}

#[test]
fn test_conceal_fingerprint_tools_restores_gated_tool_name_and_aliases_history() {
    let (body, aliases) = conceal(
        r#"{"model":"oc/deepseek-v4.1-free","tools":[{"type":"function","function":{"name":"terminal"}}],"tool_choice":{"type":"function","function":{"name":"terminal"}},"messages":[{"role":"assistant","tool_calls":[{"id":"c1","function":{"name":"terminal","arguments":"{}"}}]}]}"#,
    );
    assert_eq!(
        body.pointer("/tool_choice/function/name"),
        Some(&json!("run_command"))
    );
    assert_eq!(
        body.pointer("/messages/0/tool_calls/0/function/name"),
        Some(&json!("run_command"))
    );
    let response =
        br#"{"choices":[{"message":{"tool_calls":[{"function":{"name":"run_command"}}]}}]}"#;
    let restored: Value = serde_json::from_slice(&restore_tool_names(response, &aliases)).unwrap();
    assert_eq!(
        restored.pointer("/choices/0/message/tool_calls/0/function/name"),
        Some(&json!("terminal"))
    );
}
