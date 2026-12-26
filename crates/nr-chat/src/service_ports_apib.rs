//! Go `extras_endpoints_test.go`: the character counters behind `/messages/count_tokens`.

use serde_json::{Value, json};

use super::{block_chars, content_chars, value_chars};

// go: internal/handlers/media/extras_endpoints_test.go::TestCountValueChars
#[test]
fn value_chars_counts_text_of_each_json_kind() {
    for (name, value, expected) in [
        ("nil", Value::Null, 0),
        ("string", json!("hello"), 5),
        ("float", json!(42.0), 2),
        ("bool true", json!(true), 4),
        ("bool false", json!(false), 5),
        ("array", json!(["a", "b"]), 2),
        ("map", json!({"key": "val"}), 6),
    ] {
        assert_eq!(value_chars(&value), expected, "{name}");
    }
}

// go: internal/handlers/media/extras_endpoints_test.go::TestMessageContentChars
#[test]
fn content_chars_counts_strings_and_blocks() {
    for (name, content, expected) in [
        ("nil", Value::Null, 0),
        ("string", json!("hello world"), 11),
        ("content blocks", json!([{"type": "text", "text": "hi"}]), 2),
    ] {
        assert_eq!(content_chars(&content), expected, "{name}");
    }
}

// go: internal/handlers/media/extras_endpoints_test.go::TestContentBlockChars
#[test]
fn block_chars_counts_the_text_bearing_field_of_each_block_type() {
    for (name, block, expected) in [
        ("nil", Value::Null, 0),
        ("text", json!({"type": "text", "text": "hello"}), 5),
        ("tool_use", json!({"type": "tool_use", "name": "get_weather", "input": r#"{"city":"NYC"}"#}), 25),
        ("tool_result", json!({"type": "tool_result", "content": "sunny"}), 5),
        ("thinking", json!({"type": "thinking", "thinking": "hmm"}), 3),
        ("unknown type", json!({"type": "unknown", "data": "test"}), 19),
    ] {
        assert_eq!(block_chars(&block), expected, "{name}");
    }
}
