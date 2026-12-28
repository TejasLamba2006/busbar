use busbar_chat::combo::legacy_media::*;
use serde_json::Value;

fn strip(body: &str, candidates: &[&str]) -> Vec<u8> {
    let candidates = candidates
        .iter()
        .map(|c| (*c).to_owned())
        .collect::<Vec<_>>();
    let mut request: Value = serde_json::from_str(body).expect("body JSON");
    if maybe_strip_legacy_media(&mut request, &candidates, &|_| false) {
        serde_json::to_vec(&request).expect("encode")
    } else {
        body.as_bytes().to_vec()
    }
}

// go: internal/handlers/chat/legacy_media_test.go::TestStripLegacyMediaNoCandidateServes
#[test]
fn strip_legacy_media_no_candidate_serves() {
    let body = r#"{"messages":[{"role":"system","content":"you are helpful"},{"role":"user","content":[{"type":"text","text":"what is in this picture?"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]},{"role":"assistant","content":"a cat"},{"role":"user","content":"thanks, now write me a poem"}]}"#;
    let cleaned: Value =
        serde_json::from_slice(&strip(body, &["cust/text-only-model"])).expect("JSON");
    let messages = cleaned["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 4);
    let old = messages[1]["content"]
        .as_array()
        .expect("old-turn content stays a block array");
    assert!(
        old.iter().all(|b| b["type"] != "image_url"),
        "old-turn image_url survived: {old:?}"
    );
    assert_eq!(messages[3]["content"], "thanks, now write me a poem");
    assert_eq!(messages[0]["content"], "you are helpful");
}

// go: internal/handlers/chat/legacy_media_test.go::TestStripLegacyMediaKeptWhenCandidateServes
#[test]
fn strip_legacy_media_kept_when_candidate_serves() {
    let body = r#"{"messages":[{"role":"user","content":[{"type":"text","text":"see this?"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]},{"role":"assistant","content":"yes"},{"role":"user","content":"and this one?"}]}"#;
    assert_eq!(
        strip(body, &["openai/gpt-4o"]),
        body.as_bytes(),
        "rewritten although a vision-capable candidate exists"
    );
}

// go: internal/handlers/chat/legacy_media_test.go::TestStripLegacyMediaKeepsTrailingImage
#[test]
fn strip_legacy_media_keeps_trailing_image() {
    let body = r#"{"messages":[{"role":"user","content":[{"type":"text","text":"and now?"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]}]}"#;
    assert_eq!(
        strip(body, &["cust/text-only-model"]),
        body.as_bytes(),
        "trailing-run media was stripped"
    );
}

// go: internal/handlers/chat/legacy_media_test.go::TestStripLegacyMediaOllamaImagesArray
#[test]
fn strip_legacy_media_ollama_images_array() {
    let body = r#"{"messages":[{"role":"user","content":"what is this?","images":["base64data"]},{"role":"assistant","content":"a cat"},{"role":"user","content":"ok good"}]}"#;
    let cleaned = String::from_utf8(strip(body, &["cust/text-only-model"])).expect("utf8");
    assert!(
        !cleaned.contains("images") && !cleaned.contains("base64data"),
        "{cleaned}"
    );
    assert!(cleaned.contains(r#""ok good""#), "{cleaned}");
}

// go: internal/handlers/chat/legacy_media_test.go::TestStripLegacyMediaGeminiParts
#[test]
fn strip_legacy_media_gemini_parts() {
    let body = r#"{"contents":[{"role":"user","parts":[{"text":"what is this?"},{"inlineData":{"mimeType":"image/png","data":"AAAA"}}]},{"role":"model","parts":[{"text":"a cat"}]},{"role":"user","parts":[{"text":"ok good"}]}]}"#;
    let cleaned = String::from_utf8(strip(body, &["cust/text-only-model"])).expect("utf8");
    assert!(!cleaned.contains("inlineData"), "{cleaned}");
    assert!(cleaned.contains(r#""ok good""#), "{cleaned}");
}

// go: internal/handlers/chat/legacy_media_test.go::TestTrailingRunStartSpansSplitTurn
#[test]
fn trailing_run_start_spans_split_turn() {
    let items: Vec<Value> = serde_json::from_str(r#"[{"role":"user","content":"old"},{"role":"assistant","content":"ok"},{"role":"user","content":"part one"},{"role":"user","content":"part two"}]"#).expect("items");
    assert_eq!(trailing_run_start(&items), 2);
}

// go: internal/handlers/chat/legacy_media_test.go::TestVisionUnsupportedClassifiesAsModelFit
#[test]
fn vision_unsupported_classifies_as_model_fit() {
    let crown = br#"{"error":{"message":"forward to upstream: messages[302].content[1].type has unsupported value \"image_url\"","type":"upstream_error"}}"#;
    assert!(
        busbar_providers::errors::is_model_fit_error(400, crown),
        "vision-unsupported 400 not classified as model fit"
    );
    assert!(!busbar_providers::errors::is_model_fit_error(
        400,
        br#"{"error":{"message":"invalid api key"}}"#
    ));
}
