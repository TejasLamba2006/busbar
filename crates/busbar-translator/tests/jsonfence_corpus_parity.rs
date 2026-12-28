use busbar_translator::thinking::{apply_contents, apply_json_fence, strip_json_fence, wants_json};
use serde_json::{Value, json};

#[test]
fn test_wants() {
    for (request, expected) in [
        (r#"{"response_format":{"type":"json_object"}}"#, true),
        (
            r#"{"response_format":{"type":"json_schema","json_schema":{}}}"#,
            true,
        ),
        (r#"{"response_format":"json_object"}"#, true),
        (r#"{"response_format":"json_schema"}"#, true),
        (r#"{"response_format":{"type":"text"}}"#, false),
        (r#"{"response_format":"text"}"#, false),
        (r#"{"messages":[]}"#, false),
        (r#"{"response_format":null}"#, false),
        (r#"{"response_format":""}"#, false),
        (r#"{"response_format":{}}"#, false),
        (r#"{"response_format":{"type":""}"#, false),
        (r#"{"response_format":"yaml"}"#, false),
    ] {
        assert_eq!(wants_json(request.as_bytes()), expected, "{request}");
    }
}

#[test]
fn test_strip() {
    for (input, expected) in [
        (
            "```json\n{\"city\":\"Bandung\"}\n```",
            r#"{"city":"Bandung"}"#,
        ),
        ("```json\n[1,2,3]\n```", "[1,2,3]"),
        ("```\n{\"a\":1}\n```", r#"{"a":1}"#),
        ("```JSON\n{\"a\":1}\n```", r#"{"a":1}"#),
        ("\n\n```json\n{\"a\":1}\n```\n\n", r#"{"a":1}"#),
        (
            "```json\n{\"snippet\":\"```\\ncode\\n```\"}\n```",
            "{\"snippet\":\"```\\ncode\\n```\"}",
        ),
        (
            "Here is the answer:\n```json\n{\"a\":1}\n```",
            "Here is the answer:\n```json\n{\"a\":1}\n```",
        ),
        ("```json\n{\"a\":1}", "```json\n{\"a\":1}"),
        ("```json\n```", "```json\n```"),
        (
            "```json\nnot json at all\n```",
            "```json\nnot json at all\n```",
        ),
        (r#"{"a":1}"#, r#"{"a":1}"#),
        (
            "```json\n{\"a\":1}\n```\nHope that helps",
            "```json\n{\"a\":1}\n```\nHope that helps",
        ),
        ("````json\n{\"a\":1}\n````", r#"{"a":1}"#),
        ("`````json\n{\"a\":1}\n`````", r#"{"a":1}"#),
        (
            "````json\n{\"snippet\":\"```\\ncode\\n```\"}\n````",
            "{\"snippet\":\"```\\ncode\\n```\"}",
        ),
        (
            "````json\n{\"a\":1}\n````\nHope that helps",
            "````json\n{\"a\":1}\n````\nHope that helps",
        ),
        ("````json\n{\"a\":1}", "````json\n{\"a\":1}"),
        ("``json\n{\"a\":1}\n``", "``json\n{\"a\":1}\n``"),
    ] {
        assert_eq!(
            strip_json_fence(input.as_bytes()),
            expected.as_bytes(),
            "{input}"
        );
    }
}

#[test]
fn test_apply_gate() {
    let request = br#"{"response_format":{"type":"json_object"}}"#;
    let fenced = b"```json\n{\"a\":1}\n```";
    assert_eq!(apply_json_fence(br#"{}"#, fenced), fenced);
    assert_eq!(apply_json_fence(request, fenced), br#"{"a":1}"#);
    assert!(apply_json_fence(request, b"").is_empty());
}

#[test]
fn test_apply_contents() {
    let request = br#"{"response_format":{"type":"json_object"}}"#;
    let fence = |inner: &str| format!("```json\n{inner}\n```");
    let envelope = |content: &str| json!({"choices":[{"message":{"content":content}}]}).to_string();

    let body = envelope(&fence(r#"{"city":"Bandung"}"#));
    let out: Value = serde_json::from_slice(&apply_contents(request, body.as_bytes())).unwrap();
    assert_eq!(
        out["choices"][0]["message"]["content"],
        r#"{"city":"Bandung"}"#
    );

    let prose = envelope(&format!("Here is the answer:\n{}", fence(r#"{"a":1}"#)));
    assert_eq!(apply_contents(request, prose.as_bytes()), prose.as_bytes());
    let invalid = envelope(&fence("not json"));
    assert_eq!(
        apply_contents(request, invalid.as_bytes()),
        invalid.as_bytes()
    );
    let plain = envelope(r#"{"a":1}"#);
    assert_eq!(apply_contents(request, plain.as_bytes()), plain.as_bytes());

    let non_chat = json!({"result":fence(r#"{"a":1}"#)}).to_string();
    assert_eq!(
        apply_contents(request, non_chat.as_bytes()),
        non_chat.as_bytes()
    );

    let multiple = json!({"choices":[
        {"message":{"content":fence(r#"{"a":1}"#)}},
        {"message":{"content":fence(r#"{"b":2}"#)}}
    ]})
    .to_string();
    let out: Value = serde_json::from_slice(&apply_contents(request, multiple.as_bytes())).unwrap();
    assert_eq!(out["choices"][0]["message"]["content"], r#"{"a":1}"#);
    assert_eq!(out["choices"][1]["message"]["content"], r#"{"b":2}"#);

    let whole = fence(r#"{"a":1}"#);
    assert_eq!(apply_contents(request, whole.as_bytes()), br#"{"a":1}"#);
    assert_eq!(
        apply_contents(br#"{"response_format":"text"}"#, body.as_bytes()),
        body.as_bytes()
    );

    let with_metadata = json!({"id":"x","usage":{"total_tokens":12},"choices":[
        {"message":{"content":fence(r#"{"a":1}"#)},"finish_reason":"stop"}
    ]})
    .to_string();
    let out: Value =
        serde_json::from_slice(&apply_contents(request, with_metadata.as_bytes())).unwrap();
    assert_eq!(out["id"], "x");
    assert_eq!(out["usage"]["total_tokens"], 12);
    assert_eq!(out["choices"][0]["finish_reason"], "stop");
    assert_eq!(out["choices"][0]["message"]["content"], r#"{"a":1}"#);
}

#[test]
fn test_strip_does_not_mutate_input() {
    let input = b"```json\n{\"a\":1}\n```";
    let before = input.to_vec();
    let _ = strip_json_fence(input);
    assert_eq!(input.as_slice(), before.as_slice());
}
