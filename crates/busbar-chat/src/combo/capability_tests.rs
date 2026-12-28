use super::*;
use serde_json::json;
use std::collections::HashMap;

#[test]
fn required_media_detected_only_from_current_user_turn() {
    let body = json!({"messages":[{"role":"user","content":"old image"},{"role":"assistant","content":"done"},{"role":"user","content":[{"type":"image_url","image_url":{"url":"x"}},{"type":"text","text":"read pdf"}]}],"tools":[{"type":"function"}]});
    let required = required_capabilities(&body);
    assert!(required.vision);
    assert!(required.tools);
    let old_only = json!({"messages":[{"role":"user","content":"an image_url reference"},{"role":"assistant","content":"text"},{"role":"user","content":"question"}]});
    assert!(!required_capabilities(&old_only).vision);
}

#[test]
fn capability_reorder_and_adapter_preserve_fallbacks_and_key_allowlist() {
    let required = RequiredCapabilities {
        vision: true,
        ..RequiredCapabilities::default()
    };
    let original = vec!["text/model".into()];
    let pool = vec!["vision/model".into()];
    let capabilities = HashMap::from([
        ("text/model".into(), ModelCapabilities::default()),
        (
            "vision/model".into(),
            ModelCapabilities {
                vision: true,
                ..ModelCapabilities::default()
            },
        ),
    ]);
    assert_eq!(
        capacity_adapter_models(&original, &required, &capabilities, &pool, None),
        ["text/model", "vision/model"]
    );
    assert_eq!(
        reorder_by_capabilities(
            &["text/model".into(), "vision/model".into()],
            &required,
            &capabilities
        ),
        ["vision/model", "text/model"]
    );
    assert_eq!(
        capacity_adapter_models(&original, &required, &capabilities, &pool, Some(&|entry| original.iter().any(|own| own == entry))),
        original
    );
}
