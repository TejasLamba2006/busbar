//! Go chat handler test slice c12.

use serde_json::json;

use crate::common;

fn image_chat(model: &str) -> serde_json::Value {
    json!({"model":model,"messages":[{"role":"user","content":[{"type":"text","text":"what is this"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]}]})
}

// go: internal/handlers/chat/vision_combo_edge_probe_test.go::TestVisionComboEdge_ImageInEarlierTurn_DoesNotPin
#[tokio::test]
async fn earlier_turn_image_does_not_switch_text_combo() {
    let text = common::spawn_mock(|_, _| common::Reply::ok("text answer")).await;
    let f = common::fixture();
    f.upstream_conn("deepseek", "c12-old-image-text", 0, &text.url);
    let vision = vision_upstream(&f, "c12-old-image-vision").await;
    f.combo("c12-old-image", &["deepseek/deepseek-chat"], "fallback");
    f.raw_settings(AG_VISION_SETTINGS);
    let body = json!({"model":"c12-old-image","messages":[
        {"role":"user","content":[{"type":"text","text":"what is this"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]},
        {"role":"assistant","content":"a red square"},
        {"role":"user","content":"and now describe the mood"}
    ]});
    let (status, _, response) = common::call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{response}");
    assert_eq!((text.hits(), vision.hits()), (1, 0), "history media must not trigger a vision switch");
    assert_eq!(text.bodies.lock()[0]["model"], "deepseek-chat", "the combo's own model serves the text-only turn");
}

/// The Antigravity connection the Go vision e2e tests seed as the adapter's vision model.
fn antigravity_adapter(f: &common::Fixture, id: &str, url: &str) {
    f.insert_conn(
        "antigravity",
        id,
        0,
        &json!({"apiKey":"sk-test-ag-key","accessToken":"sk-test-ag-key","baseUrl":url,"projectId":"mock-project-123","expiresAt":"2099-01-01T00:00:00Z","allowPrivateNetworking":true}).to_string(),
    );
}

/// The Go fixture's Antigravity upstream: answers `VISION-ANSWER` in Gemini's own shape.
async fn vision_upstream(f: &common::Fixture, id: &str) -> common::Mock {
    let ag = common::spawn_mock(|_, _| common::Reply::json(200, r#"{"candidates":[{"content":{"parts":[{"text":"VISION-ANSWER"}],"role":"model"}}]}"#)).await;
    antigravity_adapter(f, id, &ag.url);
    ag
}

const AG_VISION_SETTINGS: &str = r#"{"capacityAdapter":{"vision":{"enabled":true,"models":["ag/gemini-3.8-flash-high"]}}}"#;
const RED_SQUARE: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

// go: internal/handlers/chat/vision_adapter_e2e_test.go::TestVisionAdapter_E2E_ChatCompletions_AutoSwitch
#[tokio::test]
async fn chat_completions_image_uses_vision_adapter() {
    let ag = common::spawn_mock(|_, _| common::Reply::json(200, r#"{"candidates":[{"content":{"parts":[{"text":"I see a red square"}],"role":"model"}}]}"#)).await;
    let ds = common::spawn_mock(|_, _| common::Reply::json(400, r#"{"error":{"message":"model does not support images","type":"invalid_request_error"}}"#)).await;
    let f = common::fixture();
    f.raw_settings(AG_VISION_SETTINGS);
    f.upstream_conn("deepseek", "conn-ds", 0, &ds.url);
    antigravity_adapter(&f, "conn-ag", &ag.url);
    let body = json!({"model":"deepseek/deepseek-chat","stream":false,"messages":[{"role":"user","content":[
        {"type":"text","text":"What is in this image?"},
        {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{RED_SQUARE}")}}
    ]}]});
    let (status, _, response) = common::call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{response}");
    assert_eq!(ag.hits(), 1, "the Antigravity vision model must be called once");
    assert_eq!(ds.hits(), 0, "the text-only model must not be called");
    assert!(response.contains("I see a red square"), "expected the vision response: {response}");
}

// go: internal/handlers/chat/vision_adapter_e2e_test.go::TestVisionAdapter_E2E_Messages_AutoSwitch
#[tokio::test]
async fn messages_image_uses_vision_adapter() {
    let ag = common::spawn_mock(|_, _| common::Reply::json(200, r#"{"candidates":[{"content":{"parts":[{"text":"Claude says image recognized"}],"role":"model"}}]}"#)).await;
    let f = common::fixture();
    f.raw_settings(AG_VISION_SETTINGS);
    antigravity_adapter(&f, "conn-ag-msg", &ag.url);
    let body = json!({"model":"deepseek/deepseek-chat","max_tokens":100,"stream":false,"messages":[{"role":"user","content":[
        {"type":"text","text":"Describe image"},
        {"type":"image","source":{"type":"base64","media_type":"image/png","data":RED_SQUARE}}
    ]}]});
    let (status, _, response) = common::call(&f.app(), "/messages", &body).await;
    assert_eq!(status, 200, "{response}");
    assert_eq!(ag.hits(), 1, "the Antigravity vision model must be called once");
    assert!(response.contains("Claude says image recognized"), "expected the vision response in the Claude format: {response}");
    assert!(response.contains(r#""type":"message""#), "{response}");
}

// go: internal/handlers/chat/vision_combo_edge_probe_test.go::TestVisionComboEdge_FusionUsesOriginalModels
#[tokio::test]
async fn fusion_combo_dispatches_only_original_text_panel() {
    let deepseek = common::spawn_mock(|_, _| common::Reply::ok("panel a")).await;
    let groq = common::spawn_mock(|_, _| common::Reply::ok("panel b")).await;
    let f = common::fixture();
    f.upstream_conn("deepseek", "c12-fusion-ds", 0, &deepseek.url);
    f.upstream_conn("groq", "c12-fusion-groq", 1, &groq.url);
    let adapter = vision_upstream(&f, "c12-fusion-adapter").await;
    f.combo("c12-fusion", &["deepseek/deepseek-chat", "groq/llama-3-70b"], "fallback");
    f.raw_settings(r#"{"comboStrategies":{"c12-fusion":{"fallbackStrategy":"fusion"}},"capacityAdapter":{"vision":{"enabled":true,"models":["ag/gemini-3.8-flash-high"]}}}"#);
    let (status, _, response) = common::call(&f.app(), "/chat/completions", &image_chat("c12-fusion")).await;
    assert_eq!(status, 200, "{response}");
    assert_eq!(adapter.hits(), 0, "fusion must fan out the combo's own panel");
    assert!(deepseek.hits() >= 1 && groq.hits() >= 1, "the panel was not fanned out: {} / {}", deepseek.hits(), groq.hits());
}

// go: internal/handlers/chat/vision_combo_edge_probe_test.go::TestVisionComboEdge_RoundRobinFloatsVisionModelEveryTurn
#[tokio::test]
async fn round_robin_combo_sends_each_image_turn_to_capable_member() {
    let up = common::spawn_mock(|_, _| common::Reply::ok("vision answer")).await;
    let f = common::fixture();
    f.upstream_conn("deepseek", "c12-rr-vision", 0, &up.url);
    let adapter = vision_upstream(&f, "c12-rr-adapter").await;
    f.combo("c12-rr", &["deepseek/deepseek-chat", "deepseek/deepseek-v4-vision"], "round-robin");
    f.raw_settings(r#"{"comboStrategies":{"c12-rr":{"fallbackStrategy":"round-robin","stickyRoundRobinLimit":1}},"capacityAdapter":{"vision":{"enabled":true,"models":["ag/gemini-3.8-flash-high"]}}}"#);
    let app = f.app();
    for _ in 0..4 {
        let (status, _, response) = common::call(&app, "/chat/completions", &image_chat("c12-rr")).await;
        assert_eq!(status, 200, "{response}");
    }
    assert_eq!(up.hits(), 4);
    assert_eq!(adapter.hits(), 0, "the combo is already vision-capable; the adapter must stay out");
    assert!(up.bodies.lock().iter().all(|body| body["model"] == "deepseek-v4-vision"), "round-robin leaked a text-only model onto an image turn");
}

// go: internal/handlers/chat/vision_combo_edge_probe_test.go::TestVisionComboEdge_AdapterDisabled_HonorsToggle
#[tokio::test]
async fn disabled_vision_adapter_stays_disabled_for_combo_requests() {
    let text = common::spawn_mock(|_, _| common::Reply::ok("text only upstream")).await;
    let f = common::fixture();
    f.upstream_conn("deepseek", "c12-disabled-text", 1, &text.url);
    let adapter = vision_upstream(&f, "c12-disabled-adapter").await;
    f.combo("c12-main", &["deepseek/deepseek-chat"], "fallback");
    f.raw_settings(r#"{"capacityAdapter":{"vision":{"enabled":false,"models":["ag/gemini-3.8-flash-high"]}}}"#);
    let body = json!({"model":"c12-main","messages":[{"role":"user","content":[{"type":"text","text":"what is this"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]}]});
    let (status, _, response) = common::call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{response}");
    assert_eq!(adapter.hits(), 0, "a disabled adapter must inject nothing");
    assert_eq!(text.hits(), 1);
    assert_eq!(text.bodies.lock()[0]["model"], "deepseek-chat", "the combo's text-only model takes the image");
    assert!(text.bodies.lock()[0]["messages"].to_string().contains("image_url"));
}

// go: internal/handlers/chat/vision_combo_fallback_probe_test.go::TestVisionComboFallback_ChatCompletions_SwitchesToAdapter
#[tokio::test]
async fn vision_combo_image_request_switches_from_text_combo_to_adapter() {
    let text = common::spawn_mock(|_, _| common::Reply::ok("text answer")).await;
    let f = common::fixture();
    f.upstream_conn("deepseek", "c12-fallback-text", 0, &text.url);
    let vision = vision_upstream(&f, "c12-fallback-vision").await;
    f.combo("c12-fallback", &["deepseek/deepseek-chat"], "fallback");
    f.raw_settings(AG_VISION_SETTINGS);
    let body = json!({"model":"c12-fallback","messages":[{"role":"user","content":[{"type":"text","text":"what is this"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]}]});
    let (status, _, response) = common::call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{response}");
    assert!(response.contains("VISION-ANSWER"), "body should carry the vision adapter answer: {response}");
    assert_eq!((vision.hits(), text.hits()), (1, 0));
}

// go: internal/handlers/chat/vision_combo_fallback_probe_test.go::TestVisionComboFallback_Messages_SwitchesToAdapter
#[tokio::test]
async fn vision_combo_messages_image_request_switches_from_text_combo_to_adapter() {
    let text = common::spawn_mock(|_, _| common::Reply::ok("text answer")).await;
    let f = common::fixture();
    f.upstream_conn("deepseek", "c12-msg-fallback-text", 0, &text.url);
    let vision = vision_upstream(&f, "c12-msg-fallback-vision").await;
    f.combo("c12-msg-fallback", &["deepseek/deepseek-chat"], "fallback");
    f.raw_settings(AG_VISION_SETTINGS);
    let body = json!({"model":"c12-msg-fallback","max_tokens":64,"messages":[{"role":"user","content":[{"type":"text","text":"what is this?"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}}]}],"stream":false});
    let (status, _, response) = common::call(&f.app(), "/messages", &body).await;
    assert_eq!(status, 200, "{response}");
    assert!(response.contains("VISION-ANSWER"), "{response}");
    assert_eq!((vision.hits(), text.hits()), (1, 0));
}
// go: internal/handlers/chat/vision_combo_fallback_probe_test.go::TestVisionComboFallback_TextOnlyTurn_StaysOnCombo
#[tokio::test]
async fn text_only_turn_stays_on_text_combo_without_adapter() {
    let text = common::spawn_mock(|_, _| common::Reply::ok("text answer")).await;
    let f = common::fixture();
    f.upstream_conn("deepseek", "c12-text-turn", 0, &text.url);
    let vision = vision_upstream(&f, "c12-text-vision").await;
    f.combo("c12-text", &["deepseek/deepseek-chat"], "fallback");
    f.raw_settings(AG_VISION_SETTINGS);
    let (status, _, response) = common::call(&f.app(), "/chat/completions", &common::chat("c12-text")).await;
    assert_eq!(status, 200, "{response}");
    assert_eq!((text.hits(), vision.hits()), (1, 0));
}

// go: internal/handlers/chat/vision_combo_fallback_probe_test.go::TestVisionComboFallback_AdapterUnreachable_FallsThroughToCombo
#[tokio::test]
async fn unavailable_vision_adapter_falls_through_to_combo_member() {
    let text = common::spawn_mock(|_, _| common::Reply::ok("text fallback")).await;
    let f = common::fixture();
    f.upstream_conn("deepseek", "c12-fallthrough-text", 0, &text.url);
    f.combo("c12-fallthrough", &["deepseek/deepseek-chat"], "fallback");
    f.raw_settings(AG_VISION_SETTINGS);
    let body = json!({"model":"c12-fallthrough","messages":[{"role":"user","content":[{"type":"text","text":"what is this"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]}]});
    let (status, _, response) = common::call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{response}");
    assert_eq!(text.hits(), 1);
}

// go: internal/handlers/chat/vision_combo_fallback_probe_test.go::TestVisionComboFallback_ComboAlreadyVisionCapable_NoAdapter
#[tokio::test]
async fn vision_capable_combo_member_prevents_adapter_injection() {
    // One deepseek upstream serves both members, so the model it was asked for tells them apart.
    let deepseek = common::spawn_mock(|_, _| common::Reply::ok("deepseek answer")).await;
    let f = common::fixture();
    f.upstream_conn("deepseek", "c12-capable-ds", 0, &deepseek.url);
    let adapter = vision_upstream(&f, "c12-capable-adapter").await;
    f.combo("c12-capable", &["deepseek/deepseek-chat", "deepseek/deepseek-v4-vision"], "fallback");
    f.raw_settings(AG_VISION_SETTINGS);
    let body = image_chat("c12-capable");
    let (status, _, response) = common::call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{response}");
    assert_eq!(adapter.hits(), 0, "the adapter pool must not be injected into a vision-capable combo");
    assert_eq!(deepseek.bodies.lock()[0]["model"], "deepseek-v4-vision", "the combo's own vision model goes first");
}

// go: internal/handlers/chat/vision_combo_edge_probe_test.go::TestVisionComboEdge_ComboPoolIsNotACapabilitySource
#[tokio::test]
async fn combo_name_in_vision_pool_is_not_expanded_as_a_capability() {
    let text = common::spawn_mock(|_, _| common::Reply::ok("text answer")).await;
    let f = common::fixture();
    f.upstream_conn("deepseek", "c12-pool-text", 0, &text.url);
    f.combo("c12-pool-main", &["deepseek/deepseek-chat"], "fallback");
    f.combo("c12-pool-vision", &["deepseek/deepseek-v4-vision"], "fallback");
    f.raw_settings(r#"{"capacityAdapter":{"vision":{"enabled":true,"models":["c12-pool-vision"]}}}"#);
    let body = image_chat("c12-pool-main");
    let (status, _, response) = common::call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{response}");
    assert_eq!(text.hits(), 1);
    assert_eq!(text.bodies.lock()[0]["model"], "deepseek-chat", "with nothing injected the combo's own model serves the request");
    assert!(text.bodies.lock().iter().all(|body| body["model"] != "deepseek-v4-vision"), "a combo name in the pool must not be expanded into its leaves");
}
