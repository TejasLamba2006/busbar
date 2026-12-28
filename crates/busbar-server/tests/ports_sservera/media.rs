//! Stale image parts in history, stripped for text-only upstreams.
use serde_json::{Value, json};

use crate::common::*;

const CROWN_ERROR: &str = r#"{"error":{"message":"messages[302].content[1].type has unsupported value \"image_url\"","type":"upstream_error","param":"","code":null}}"#;

/// A text-only provider: any body with an image part is refused with a 400.
async fn crown_upstream(env: &Env) -> Upstream {
    env.upstream(|req| {
        if req.text().contains("image_url") {
            Reply::json(400, CROWN_ERROR)
        } else {
            chat_completion()
        }
    })
    .await
}

fn legacy_media_body(model: &str) -> Value {
    json!({
        "model": model,
        "stream": false,
        "messages": [
            {"role": "system", "content": "you are helpful"},
            {"role": "user", "content": [
                {"type": "text", "text": "what is in this picture?"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
            ]},
            {"role": "assistant", "content": "a cat"},
            {"role": "user", "content": "thanks, now write me a poem"},
        ],
    })
}

// go: internal/integration/legacy_media_e2e_test.go::TestLegacyMediaStrippedForTextOnlyModel
#[tokio::test]
async fn legacy_media_stripped_for_text_only_model() {
    let env = Env::new();
    let up = crown_upstream(&env).await;
    env.add_connection("conn-deepseek", "deepseek", "Text Only Account", &up, "sk-upstream")
        .await;
    env.post("/v1/chat/completions", &legacy_media_body("deepseek-chat"))
        .await
        .assert_status(200);
    let sent = up.last().text();
    assert!(!sent.contains("image_url"), "upstream still received an image_url part: {sent}");
    assert!(
        sent.contains("media from an earlier turn removed"),
        "stripped media left no placeholder behind: {sent}"
    );
    assert!(sent.contains("thanks, now write me a poem"), "trailing turn lost in transit: {sent}");
}

// go: internal/integration/legacy_media_e2e_test.go::TestLegacyMediaStrippedThroughCombo
#[tokio::test]
async fn legacy_media_stripped_through_combo() {
    let env = Env::new();
    let up = crown_upstream(&env).await;
    env.add_connection("conn-deepseek", "deepseek", "Text Only Account", &up, "sk-upstream")
        .await;
    env.add_combo("combo-bansos", "bansos", &["deepseek/deepseek-chat"]);
    env.post("/v1/chat/completions", &legacy_media_body("bansos"))
        .await
        .assert_status(200);
    let sent = up.last().text();
    assert!(!sent.contains("image_url"), "combo forwarded an image_url part to a text-only upstream: {sent}");
    assert_eq!(up.count(), 1, "the strip should have prevented the 400 entirely");
}

// go: internal/integration/legacy_media_e2e_test.go::TestLegacyMediaKeptWhenComboHasVisionMember
#[tokio::test]
async fn legacy_media_kept_when_combo_has_vision_member() {
    let env = Env::new();
    let vision = env.upstream(|_| chat_completion()).await;
    let text_only = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-openai", "openai", "Vision Account", &vision, "sk-openai").await;
    env.add_connection("conn-deepseek", "deepseek", "Text Only Account", &text_only, "sk-deepseek")
        .await;
    env.add_combo("combo-mixed", "mixed", &["openai/gpt-4o", "deepseek/deepseek-chat"]);
    env.post("/v1/chat/completions", &legacy_media_body("mixed"))
        .await
        .assert_status(200);
    assert_eq!(vision.count(), 1, "vision member requests");
    assert!(
        vision.last().text().contains("image_url"),
        "vision member received a stripped history: {}",
        vision.last().text()
    );
    assert_eq!(text_only.count(), 0, "text-only member requests");
}

// go: internal/integration/legacy_media_e2e_test.go::TestCurrentTurnImageStillReachesUpstream
#[tokio::test]
async fn current_turn_image_still_reaches_upstream() {
    let env = Env::new();
    env.repo
        .update_settings_raw(
            json!({"capacityAdapter": {"vision": {"enabled": false}}})
                .as_object()
                .expect("settings"),
        )
        .expect("disable capacity adapter");
    let up = crown_upstream(&env).await;
    env.add_connection("conn-deepseek", "deepseek", "Text Only Account", &up, "sk-upstream")
        .await;
    let body = json!({
        "model": "deepseek-chat",
        "stream": false,
        "messages": [{"role": "user", "content": [
            {"type": "text", "text": "what is in this picture?"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
        ]}],
    });
    let res = env.post("/v1/chat/completions", &body).await;
    assert_ne!(res.status, 200, "the image was silently dropped: {}", res.trunc());
    assert!(
        up.last().text().contains("image_url"),
        "current-turn image was stripped in transit: {}",
        up.last().text()
    );
}
