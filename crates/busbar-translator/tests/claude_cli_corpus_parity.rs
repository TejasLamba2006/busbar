use busbar_translator::claude::sanitize_request;
use busbar_translator::gemini::antigravity::decloak::{
    decloak_claude_stream_event,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[test]
fn test_claude_cli_corpus() {
    let cases = [
        (
            "unknown block survives",
            json!({"model":"m","max_tokens":8,"messages":[{"role":"user","content":[{"type":"text","text":"hi"},{"type":"future_block","payload":{}}]}]}),
            &["future_block"][..],
            &[][..],
            1,
        ),
        (
            "unknown message key survives",
            json!({"model":"m","max_tokens":8,"messages":[{"role":"user","content":"hi","cache_config":{"ttl":1}}]}),
            &["cache_config"][..],
            &[][..],
            1,
        ),
        (
            "tool_addition and tool_removal survive",
            json!({"model":"m","max_tokens":8,"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":[{"type":"tool_addition","tool":{"type":"tool_definition","name":"z"}}]},{"role":"assistant","content":[{"type":"tool_removal","name":"z"}]},{"role":"user","content":"go"}]}),
            &["tool_addition", "tool_removal"][..],
            &[][..],
            4,
        ),
        (
            "mid-history system turn is lifted",
            json!({"model":"m","max_tokens":8,"messages":[{"role":"user","content":"one"},{"role":"assistant","content":"two"},{"role":"system","content":"reminder"},{"role":"user","content":"three"}]}),
            &["<system-reminder>\\nreminder\\n</system-reminder>"][..],
            &["\"role\":\"system\"", "\"system\":"][..],
            3,
        ),
        (
            "foreign key is stripped",
            json!({"model":"m","max_tokens":8,"messages":[{"role":"user","content":"hi","reasoning_content":"x"}]}),
            &[][..],
            &["reasoning_content"][..],
            1,
        ),
        (
            "message output_config is stripped and empty turn dropped",
            json!({"model":"m","max_tokens":8,"messages":[{"role":"assistant","content":[{"type":"text","text":"two"}]},{"role":"system","content":[],"output_config":{"format":"text"}},{"role":"user","content":"three"}]}),
            &["two"][..],
            &["output_config", "\"role\":\"system\""][..],
            2,
        ),
    ];

    for (name, body, expected, absent, message_count) in cases {
        let result = sanitize_request(&body, false);
        let encoded = result.to_string();
        if message_count > 0 {
            assert_eq!(
                result["messages"].as_array().map(Vec::len),
                Some(message_count),
                "{name}: {result}"
            );
        }
        for needle in expected {
            assert!(
                encoded.contains(needle),
                "{name}: missing {needle:?} in {result}"
            );
        }
        for needle in absent {
            assert!(
                !encoded.contains(needle),
                "{name}: unexpected {needle:?} in {result}"
            );
        }
    }
}

#[test]
fn test_decloak_stream_event_cases() {
    let names = BTreeMap::from([
        ("run_code_ide".to_owned(), "run_code".to_owned()),
        ("read_file_ide".to_owned(), "read_file".to_owned()),
    ]);
    let tool = json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_01xyz","name":"run_code_ide","input":{}}});
    assert_eq!(
        decloak_claude_stream_event(&tool, &names)["content_block"]["name"],
        "run_code"
    );

    let decoy = json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_02","name":"Task","input":{}}});
    assert_eq!(decloak_claude_stream_event(&decoy, &names), decoy);

    let text = json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hello"}});
    assert_eq!(decloak_claude_stream_event(&text, &names), text);
    assert_eq!(decloak_claude_stream_event(&tool, &BTreeMap::new()), tool);
}

#[test]
fn test_decloak_claude_stream_event() {
    let names = BTreeMap::from([("bash_cmd_ide".to_owned(), "bash_cmd".to_owned())]);
    let event = json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"call_1","name":"bash_cmd_ide","input":{}}});
    let output = decloak_claude_stream_event(&event, &names);
    assert_eq!(output["content_block"]["name"], "bash_cmd");
    assert_eq!(event["content_block"]["name"], "bash_cmd_ide");
}

#[test]
fn test_claude_cli_corpus_tool_use_null_input_survives() {
    let body = json!({"model":"m","max_tokens":8,"messages":[
        {"role":"user","content":"hi"},
        {"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"z","input":null}]}
    ]});

    let result = sanitize_request(&body, false);
    let messages = result["messages"].as_array().unwrap();
    assert!(messages.len() >= 2, "tool turn dropped: {result}");
    let blocks = messages[1]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 1, "tool block dropped: {result}");
    assert_eq!(
        blocks[0]["type"], "tool_use",
        "block type changed: {result}"
    );
    assert_eq!(
        blocks[0]["input"],
        Value::Null,
        "null input rewritten: {result}"
    );
}
