use busbar_policy::semanticcache::build_cache_key;
use serde_json::{Value, json};

fn request(messages: Value) -> Value {
    json!({"model":"gpt-4o", "messages": messages})
}

// go: internal/semanticcache/key_test.go::TestBuildCacheKey_SeparatesNonTextContent
#[test]
fn key_separates_image_content() {
    let a = request(
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAAAAAA"}}]}]),
    );
    let b = request(
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,BBBBBBBB"}}]}]),
    );
    assert_ne!(
        build_cache_key("", &a, &[], ""),
        build_cache_key("", &b, &[], "")
    );
    assert_eq!(
        build_cache_key("", &a, &[], ""),
        build_cache_key("", &a, &[], "")
    );
}

// go: internal/semanticcache/key_test.go::TestBuildCacheKey_SeparatesFilePayloads
#[test]
fn key_separates_file_payloads() {
    let a =
        request(json!([{"role":"user","content":[{"type":"file","file":{"file_data":"AAA"}}]}]));
    let b =
        request(json!([{"role":"user","content":[{"type":"file","file":{"file_data":"BBB"}}]}]));
    assert_ne!(
        build_cache_key("", &a, &[], ""),
        build_cache_key("", &b, &[], "")
    );
}

// go: internal/semanticcache/key_test.go::TestBuildCacheKey_SeparatesUntypedImagePayloads
#[test]
fn key_separates_untyped_image_content() {
    let a = request(
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAAAAAA"}}]}]),
    );
    let b = request(
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,BBBBBBBB"}}]}]),
    );
    assert_ne!(
        build_cache_key("", &a, &[], ""),
        build_cache_key("", &b, &[], "")
    );
}

// go: internal/semanticcache/key_test.go::TestBuildCacheKey_SeparatesResponseShapingParameters
#[test]
fn key_separates_response_shaping_parameters() {
    let messages = json!([{"role":"user","content":"hello"}]);
    let base = request(messages.clone());
    for (field, first, second) in [
        ("max_tokens", json!(16), json!(4096)),
        ("max_completion_tokens", json!(16), json!(4096)),
        ("reasoning_effort", json!("low"), json!("high")),
        ("parallel_tool_calls", json!(true), json!(false)),
    ] {
        let mut a = base.clone();
        let mut b = base.clone();
        a[field] = first;
        b[field] = second;
        assert_ne!(
            build_cache_key("", &a, &[], ""),
            build_cache_key("", &b, &[], ""),
            "{field}"
        );
    }
    let stable = build_cache_key("", &base, &[], "");
    assert!(!stable.is_empty());
    for _ in 0..10 {
        assert_eq!(
            build_cache_key("", &base, &[], ""),
            build_cache_key("", &base, &[], "")
        );
    }
}

// go: internal/semanticcache/key_test.go::TestBuildCacheKey_SeparatesTopPAndStop
#[test]
fn key_separates_top_p_and_stop() {
    let base = request(json!([{"role":"user","content":"hello"}]));
    let mut top_a = base.clone();
    let mut top_b = base.clone();
    top_a["top_p"] = json!(0.9);
    top_b["top_p"] = json!(1.0);
    assert_ne!(
        build_cache_key("", &top_a, &[], ""),
        build_cache_key("", &top_b, &[], "")
    );
    let mut explicit_zero = base.clone();
    explicit_zero["top_p"] = json!(0);
    assert_ne!(
        build_cache_key("", &base, &[], ""),
        build_cache_key("", &explicit_zero, &[], "")
    );
    for (a, b) in [
        (json!("END"), json!("STOP")),
        (json!(["END"]), json!(["STOP"])),
    ] {
        let mut first = base.clone();
        let mut second = base.clone();
        first["stop"] = a;
        second["stop"] = b;
        assert_ne!(
            build_cache_key("", &first, &[], ""),
            build_cache_key("", &second, &[], "")
        );
    }
}

// go: internal/semanticcache/key_test.go::TestBuildCacheKeySeparatesSteer
#[test]
fn key_separates_steer() {
    let req = request(json!([{"role":"user","content":"hello"}]));
    let plain = build_cache_key("", &req, &[], "");
    let deepseek = build_cache_key("", &req, br#"{"ignore":["deepseek"]}"#, "");
    let groq = build_cache_key("", &req, br#"{"ignore":["groq"]}"#, "");
    assert_ne!(plain, deepseek);
    assert_ne!(plain, groq);
    assert_ne!(deepseek, groq);
    assert_eq!(build_cache_key("", &req, &[], ""), plain);
}

// go: internal/semanticcache/key_test.go::TestBuildCacheKeySeparatesNamespace
#[test]
fn key_separates_namespace() {
    let req = request(json!([{"role":"user","content":"hello"}]));
    let a = build_cache_key("", &req, &[], "tenant-123");
    let b = build_cache_key("", &req, &[], "tenant-456");
    let plain = build_cache_key("", &req, &[], "");
    assert_ne!(a, b);
    assert_ne!(a, plain);
    assert_eq!(build_cache_key("", &req, &[], ""), plain);
}

// go: internal/semanticcache/key_message_fields_test.go::TestBuildCacheKeySeparatesMessageToolCallsAndReasoning
#[test]
fn key_separates_message_tool_calls_and_reasoning() {
    let message = |reasoning: &str, tool_id: &str, args: &str| json!([{"role":"assistant","content":"done","reasoning_content":reasoning,"tool_call_id":tool_id,"tool_calls":[{"id":"call-1","type":"function","function":{"name":"fetch","arguments":args}}]}]);
    let baseline = request(message("reason-a", "", "{\"a\":1}"));
    for variant in [
        request(message("reason-b", "", "{\"a\":1}")),
        request(message("reason-a", "", "{\"a\":2}")),
        request(message("reason-a", "call-2", "{\"a\":1}")),
    ] {
        assert_ne!(
            build_cache_key("", &baseline, &[], ""),
            build_cache_key("", &variant, &[], "")
        );
    }
}
