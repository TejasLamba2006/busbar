//! Ports of `hf_image_test.go` through the public image-generation route.

use crate::support::*;
use serde_json::{Value, json};

const FAL_IMAGE: &str = r#"{"images":[{"url":"data:image/png;base64,QUJD"}]}"#;

async fn generate(state: &busbar_api::ApiState, body: Value) -> Out {
    post_json(state, "/images/generations", &body.to_string()).await
}

/// The fake router is the provider's image URL (not a connection base URL, which marks a self-hosted endpoint).
fn router_connection(state: &busbar_api::ApiState, id: &str, base: &str) {
    busbar_api::media::set_hf_router_base(Some(base.to_owned()));
    seed_connection(
        state,
        id,
        "huggingface",
        "apikey",
        1,
        json!({"apiKey":format!("key-{id}")}),
    );
}

fn self_hosted_connection(state: &busbar_api::ApiState, id: &str, base: &str) {
    seed_connection(
        state,
        id,
        "huggingface",
        "apikey",
        1,
        json!({"apiKey":format!("key-{id}"),"baseUrl":base}),
    );
}

// go: internal/handlers/media/hf_image_test.go::TestHandleImages_HuggingFace_FalWire
#[tokio::test]
async fn fal_wire() {
    let (base, log) = mock_json(r#"{"images":[{"url":"data:image/jpeg;base64,QUJD"}]}"#).await;
    let (_dir, state) = state();
    router_connection(&state, "hf-fal-wire", &base);
    let out = generate(&state, json!({
        "model":"hf/black-forest-labs/FLUX.1-dev","prompt":"a red fox","n":2,"size":"1024x768"
    })).await;
    assert_eq!(out.0, 200, "{}", text(&out));
    let seen = log.first();
    assert_eq!(seen.path, "/fal-ai/fal-ai/flux/dev");
    assert_eq!(seen.header("authorization"), "Bearer key-hf-fal-wire");
    let body = seen.json();
    assert_eq!(body["prompt"], "a red fox");
    assert_eq!(body["sync_mode"], true);
    assert_eq!(body["num_images"], 2);
    assert_eq!(body["image_size"], json!({"width":1024,"height":768}));
    assert!(body.get("inputs").is_none());
    assert_eq!(json(&out)["data"][0]["b64_json"], "QUJD");
}

// go: internal/handlers/media/hf_image_test.go::TestHandleImages_HuggingFace_TextToImageHasNoImageField
#[tokio::test]
async fn text_to_image_has_no_source_fields() {
    let (base, log) = mock_json(FAL_IMAGE).await;
    let (_dir, state) = state();
    router_connection(&state, "hf-text", &base);
    let out = generate(&state, json!({"model":"hf/Qwen/Qwen-Image","prompt":"a cat"})).await;
    assert_eq!(out.0, 200, "{}", text(&out));
    for field in ["image_url", "image_urls", "inputs"] {
        assert!(log.first().json().get(field).is_none());
    }
}

// go: internal/handlers/media/hf_image_test.go::TestHandleImages_HuggingFace_EditImageFields
#[tokio::test]
async fn edit_models_use_their_provider_image_field() {
    for (id, model, path, field) in [
        ("hf-kontext", "hf/black-forest-labs/FLUX.1-Kontext-dev", "/fal-ai/fal-ai/flux-kontext/dev", "image_url"),
        ("hf-qwen-edit", "hf/Qwen/Qwen-Image-Edit", "/fal-ai/fal-ai/qwen-image-edit", "image_urls"),
    ] {
        let (base, log) = mock_json(FAL_IMAGE).await;
        let (_dir, state) = state();
        router_connection(&state, id, &base);
        let source = "https://example.com/src.png";
        let out = generate(&state, json!({"model":model,"prompt":"make it blue","image":source})).await;
        assert_eq!(out.0, 200, "{}", text(&out));
        let seen = log.first();
        assert_eq!(seen.path, path);
        let body = seen.json();
        if field == "image_url" {
            assert_eq!(body[field], source);
            assert!(body.get("image_urls").is_none());
        } else {
            assert_eq!(body[field], json!([source]));
        }
        assert!(body.get("inputs").is_none());
    }
}

// go: internal/handlers/media/hf_image_test.go::TestHandleImages_HuggingFace_BareBase64BecomesDataURI
#[tokio::test]
async fn bare_base64_source_becomes_data_uri() {
    let (base, log) = mock_json(FAL_IMAGE).await;
    let (_dir, state) = state();
    router_connection(&state, "hf-bare-source", &base);
    let out = generate(&state, json!({
        "model":"hf/Qwen/Qwen-Image-Edit","prompt":"make it blue","image":"c3JjLWJ5dGVz"
    })).await;
    assert_eq!(out.0, 200, "{}", text(&out));
    assert_eq!(log.first().json()["image_urls"], json!(["data:image/png;base64,c3JjLWJ5dGVz"]));
}

// go: internal/handlers/media/hf_image_test.go::TestHandleImages_HuggingFace_SelfHostedKeepsLegacyPayload
#[tokio::test]
async fn self_hosted_connection_keeps_legacy_payload() {
    let (base, log) = mock(|_| bytes_reply(200, "image/png", &[0x89, 0x50, 0x4e, 0x47])).await;
    let (_dir, state) = state();
    self_hosted_connection(&state, "hf-self-hosted", &base);
    let out = generate(
        &state,
        json!({"model":"hf/black-forest-labs/FLUX.1-Kontext-dev","prompt":"a fox","image":"c3JjLWJ5dGVz"}),
    )
    .await;
    assert_eq!(out.0, 200, "{}", text(&out));
    let seen = log.first();
    assert_eq!(seen.path, "/black-forest-labs/FLUX.1-Kontext-dev");
    let body = seen.json();
    assert_eq!(body["inputs"], "c3JjLWJ5dGVz");
    assert_eq!(body["parameters"]["prompt"], "a fox");
    assert!(body.get("sync_mode").is_none());
    assert!(text(&out).contains("b64_json"));
}
