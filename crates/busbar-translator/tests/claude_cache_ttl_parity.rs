use busbar_translator::claude::anchor_claude_cache;
use serde_json::json;

#[test]
fn test_anchor_claude_cache_clears_earlier_system_markers() {
    let body = json!({"tools":[{"name":"read","input_schema":{"type":"object"}}],"system":[
        {"type":"text","text":"first","cache_control":{"type":"ephemeral"}},
        {"type":"text","text":"second","cache_control":{"type":"ephemeral","ttl":"1h"}},
        {"type":"text","text":"third","cache_control":{"type":"ephemeral","ttl":"5m"}},
        {"type":"text","text":"fourth"}
    ],"messages":[{"role":"user","content":[{"type":"text","text":"test","cache_control":{"type":"ephemeral"}}]}]});
    let result = anchor_claude_cache(&body, body.to_string().len(), "5m");
    assert_eq!(result.to_string().matches("cache_control").count(), 3);
    for index in 0..3 {
        assert!(result["system"][index].get("cache_control").is_none());
    }
    assert!(result["system"][3]["cache_control"]["ttl"].is_null());
    assert!(result["tools"][0]["cache_control"]["ttl"].is_null());
    assert!(result["messages"][0]["content"][0]["cache_control"]["ttl"].is_null());
    assert_eq!(
        anchor_claude_cache(&result, result.to_string().len(), "5m"),
        result
    );
}

#[test]
fn test_anchor_claude_cache_preserves_last_system_anchor() {
    for system in [
        json!([{"type":"text","text":"a"}]),
        json!([{"type":"text","text":"a","cache_control":{"type":"ephemeral"}}]),
        json!([{"type":"text","text":"a","cache_control":{"type":"ephemeral","ttl":"1h"}}]),
    ] {
        let result = anchor_claude_cache(
            &json!({"system":system,"messages":[{"role":"user","content":"test"}]}),
            100,
            "5m",
        );
        assert!(result["system"][0]["cache_control"]["ttl"].is_null());
    }
}

#[test]
fn test_anchor_claude_cache_with_ttl() {
    let body = json!({"system":[{"type":"text","text":"sys"}],"tools":[{"name":"a","input_schema":{"type":"object"}}],"messages":[{"role":"user","content":"hi"}]});
    let default = anchor_claude_cache(&body, 100, "");
    assert!(default["system"][0]["cache_control"]["ttl"].is_null());
    assert!(default["tools"][0]["cache_control"]["ttl"].is_null());
    let one_hour = anchor_claude_cache(&body, 100, "1h");
    assert_eq!(one_hour["system"][0]["cache_control"]["ttl"], "1h");
    assert_eq!(one_hour["tools"][0]["cache_control"]["ttl"], "1h");
}
