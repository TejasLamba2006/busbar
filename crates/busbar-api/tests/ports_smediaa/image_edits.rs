//! Ports of `image_edits_test.go` and `image_content_type_test.go`.

use crate::support::*;
use serde_json::{Value, json};

const OCTET: Option<&str> = Some("application/octet-stream");
const OK_IMAGE: &str = r#"{"created":1,"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="}]}"#;

async fn edit_multipart(state: &busbar_api::ApiState, parts: &[Part<'_>]) -> Out {
    let (content_type, body) = multipart(parts);
    post(engine(), state, "/images/edits", &content_type, body, &[]).await
}

async fn edit_json(state: &busbar_api::ApiState, body: Value) -> Out {
    post_json(state, "/images/edits", &body.to_string()).await
}

// go: internal/handlers/media/image_edits_test.go::TestHandleImageEdits_MissingPrompt
#[tokio::test]
async fn missing_prompt() {
    let (_dir, state) = state();
    let out = edit_multipart(
        &state,
        &[
            Part::Field("model", "dall-e-2"),
            Part::File("image", "test.png", OCTET, b"fake image data"),
        ],
    )
    .await;
    assert_eq!(out.0, 400, "{}", text(&out));
    assert!(text(&out).contains("Missing required field: prompt"), "{}", text(&out));
}

// go: internal/handlers/media/image_edits_test.go::TestHandleImageEdits_MissingImage
#[tokio::test]
async fn missing_image() {
    let (_dir, state) = state();
    let out = edit_multipart(
        &state,
        &[Part::Field("prompt", "make it blue"), Part::Field("model", "dall-e-2")],
    )
    .await;
    assert_eq!(out.0, 400, "{}", text(&out));
    assert!(text(&out).contains("Missing required field: image"), "{}", text(&out));
}

// go: internal/handlers/media/image_edits_test.go::TestHandleImageEdits_InvalidMultipart
#[tokio::test]
async fn invalid_multipart() {
    let (_dir, state) = state();
    let out = post(
        engine(),
        &state,
        "/images/edits",
        "multipart/form-data",
        b"not multipart".to_vec(),
        &[],
    )
    .await;
    assert_eq!(out.0, 400, "{}", text(&out));
    assert!(text(&out).contains("invalid multipart form"), "{}", text(&out));
}

// go: internal/handlers/media/image_edits_test.go::TestHandleImageEdits_ValidRequest
#[tokio::test]
async fn valid_request() {
    let (base, log) = mock_json(OK_IMAGE).await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-1",
        "xai",
        "apikey",
        1,
        json!({"apiKey": "sk-test", "baseUrl": base}),
    );
    let out = edit_multipart(
        &state,
        &[
            Part::Field("prompt", "make it blue"),
            Part::Field("model", "xai/grok-2-image-1212"),
            Part::Field("size", "1024x1024"),
            Part::Field("response_format", "b64_json"),
            Part::Field("background", "transparent"),
            Part::Field("quality", "high"),
            Part::Field("n", "2"),
            Part::File("image", "primary.png", OCTET, b"primary image data"),
            Part::File("image", "secondary.png", OCTET, b"secondary image data"),
            Part::File("mask", "mask.png", OCTET, b"mask data"),
        ],
    )
    .await;
    assert_eq!(out.0, 200, "{}", text(&out));
    let seen = log.first();
    assert!(
        seen.path.ends_with("/v1/images/edits") || seen.path.ends_with("/images/edits"),
        "path {}",
        seen.path
    );
    assert_eq!(seen.header("authorization"), "Bearer sk-test");
    let body = seen.json();
    assert_eq!(body["prompt"], "make it blue");
    assert!(body["image"].as_str().unwrap().starts_with("data:image/"));
    let images = body["images"].as_array().expect("one additional image");
    assert_eq!(images.len(), 1);
    assert!(images[0].as_str().unwrap().starts_with("data:image/"));
    assert!(body["mask"].as_str().unwrap().starts_with("data:image/"));
    assert_eq!(body["model"], "grok-2-image-1212");
    assert_eq!(body["size"], "1024x1024");
    assert_eq!(body["response_format"], "b64_json");
    assert_eq!(body["background"], "transparent");
    assert_eq!(body["quality"], "high");
    assert_eq!(body["n"], 2);
    let served = json(&out);
    assert_eq!(served["data"].as_array().unwrap().len(), 1);
    assert!(served["data"][0]["b64_json"].as_str().unwrap().starts_with("iVBORw0KGgo"));
}

// go: internal/handlers/media/image_edits_test.go::TestHandleImageEdits_WithoutOptionalFields
#[tokio::test]
async fn without_optional_fields() {
    let (base, log) = mock_json(OK_IMAGE).await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-1",
        "openai",
        "apikey",
        1,
        json!({"apiKey": "sk-test", "baseUrl": base}),
    );
    let out = edit_multipart(
        &state,
        &[
            Part::Field("prompt", "edit this"),
            Part::File("image", "test.png", OCTET, b"image data"),
        ],
    )
    .await;
    assert_eq!(out.0, 200, "{}", text(&out));
    let form = log.first().text();
    assert!(form.contains("name=\"model\"\r\n\r\ndall-e-2\r\n"), "{form}");
    assert!(form.contains("edit this") && form.contains("image data"), "{form}");
    assert!(!form.contains("name=\"n\""), "{form}");
}

// go: internal/handlers/media/image_edits_test.go::TestHandleImageEdits_MultipleMasksUsesFirst
#[tokio::test]
async fn multiple_masks_uses_first() {
    let (base, log) = mock_json(OK_IMAGE).await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-1",
        "xai",
        "apikey",
        1,
        json!({"apiKey": "sk-test", "baseUrl": base}),
    );
    let out = edit_multipart(
        &state,
        &[
            Part::Field("prompt", "test"),
            Part::Field("model", "xai/grok-2-image-1212"),
            Part::File("image", "test.png", OCTET, b"image data"),
            Part::File("mask", "mask1.png", OCTET, b"first mask"),
            Part::File("mask", "mask2.png", OCTET, b"second mask"),
        ],
    )
    .await;
    assert_eq!(out.0, 200, "{}", text(&out));
    assert_eq!(
        log.first().json()["mask"],
        "data:image/png;base64,Zmlyc3QgbWFzaw=="
    );
}

// go: internal/handlers/media/image_edits_test.go::TestFileToDataURI
#[tokio::test]
async fn file_to_data_uri() {
    let cases: [(&[u8], Option<&str>, &str); 3] = [
        (b"fake png data", Some("image/png"), "data:image/png;base64,"),
        (
            b"\xff\xd8\xff\xe0\x00\x10JFIF",
            None,
            "data:image/jpeg;base64,",
        ),
        (b"unknown binary", OCTET, "data:image/png;base64,"),
    ];
    for (content, content_type, want_prefix) in cases {
        let (base, log) = mock_json(OK_IMAGE).await;
        let (_dir, state) = state();
        seed_connection(
            &state,
            "conn-1",
            "xai",
            "apikey",
            1,
            json!({"apiKey": "sk-test", "baseUrl": base}),
        );
        let out = edit_multipart(
            &state,
            &[
                Part::Field("prompt", "p"),
                Part::Field("model", "xai/grok-2-image-1212"),
                Part::File("image", "test.bin", content_type, content),
            ],
        )
        .await;
        assert_eq!(out.0, 200, "{}", text(&out));
        let image = log.first().json()["image"].as_str().unwrap().to_owned();
        assert!(image.starts_with(want_prefix), "{image}");
    }
}

// go: internal/handlers/media/image_edits_test.go::TestHandleImageEdits_WhitespacePrompt
#[tokio::test]
async fn whitespace_prompt() {
    let (_dir, state) = state();
    let out = edit_multipart(
        &state,
        &[
            Part::Field("prompt", "   "),
            Part::Field("model", "dall-e-2"),
            Part::File("image", "test.png", OCTET, b"fake image data"),
        ],
    )
    .await;
    assert_eq!(out.0, 400, "{}", text(&out));
    assert!(text(&out).contains("Missing required field: prompt"), "{}", text(&out));
}

// go: internal/handlers/media/image_edits_test.go::TestHandleImageEdits_TableDriven
#[tokio::test]
async fn table_driven() {
    let (base, log) = mock(|seen| {
        let body = seen.text();
        assert!(body.contains("make it purple") && body.contains("image"), "{body}");
        json_reply(200, OK_IMAGE)
    })
    .await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-1",
        "openai",
        "apikey",
        1,
        json!({"apiKey": "sk-test", "baseUrl": base}),
    );

    struct Case {
        name: &'static str,
        json: Option<Value>,
        multipart: Option<Vec<(&'static str, Option<&'static str>)>>,
        status: u16,
        error: &'static str,
    }
    let cases = [
        Case {
            name: "Multipart with image file and prompt parsed and routed",
            json: None,
            multipart: Some(vec![
                ("prompt", None),
                ("model", None),
                ("image", Some("sample png data")),
            ]),
            status: 200,
            error: "",
        },
        Case {
            name: "JSON with image URL and prompt parsed and routed",
            json: Some(
                json!({"prompt": "make it purple", "model": "dall-e-2", "image": "https://example.com/test.png"}),
            ),
            multipart: None,
            status: 200,
            error: "",
        },
        Case {
            name: "Missing required image in JSON returns clean 400 Bad Request",
            json: Some(json!({"prompt": "make it purple", "model": "dall-e-2"})),
            multipart: None,
            status: 400,
            error: "Missing required field: image",
        },
        Case {
            name: "Missing required prompt in JSON returns clean 400 Bad Request",
            json: Some(json!({"image": "https://example.com/test.png", "model": "dall-e-2"})),
            multipart: None,
            status: 400,
            error: "Missing required field: prompt",
        },
        Case {
            name: "Missing required prompt in multipart returns clean 400 Bad Request",
            json: None,
            multipart: Some(vec![("model", None), ("image", Some("sample png data"))]),
            status: 400,
            error: "Missing required field: prompt",
        },
        Case {
            name: "Missing required image in multipart returns clean 400 Bad Request",
            json: None,
            multipart: Some(vec![("prompt", None), ("model", None)]),
            status: 400,
            error: "Missing required field: image",
        },
    ];
    for case in cases {
        let out = match (&case.json, &case.multipart) {
            (Some(body), _) => edit_json(&state, body.clone()).await,
            (_, Some(spec)) => {
                let mut parts = Vec::new();
                for (name, file) in spec {
                    parts.push(match (*name, file) {
                        ("prompt", _) => Part::Field("prompt", "make it purple"),
                        ("model", _) => Part::Field("model", "dall-e-2"),
                        (name, Some(data)) => Part::File(name, "test.png", OCTET, data.as_bytes()),
                        (name, None) => Part::Field(name, ""),
                    });
                }
                edit_multipart(&state, &parts).await
            }
            _ => unreachable!(),
        };
        assert_eq!(out.0, case.status, "{}: {}", case.name, text(&out));
        if !case.error.is_empty() {
            assert!(text(&out).contains(case.error), "{}: {}", case.name, text(&out));
            let error = json(&out);
            assert_eq!(error["error"]["type"], "invalid_request_error", "{}", case.name);
        }
    }
    assert_eq!(log.len(), 2);
}

// go: internal/handlers/media/image_edits_test.go::TestHandleImageEdits_RoutesToProviders
#[tokio::test]
async fn routes_to_providers() {
    // Go reaches the real codex URL and only asserts "not a 400"; a loopback
    // upstream keeps the same assertion off the internet.
    let (base, _log) = mock_json(OK_IMAGE).await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-cx",
        "codex",
        "apikey",
        1,
        json!({"apiKey": "sk-codex-test", "baseUrl": base}),
    );
    let out = edit_json(
        &state,
        json!({
            "prompt": "make it orange",
            "model": "codex/gpt-image-1.5",
            "image": format!("data:image/png;base64,{PNG_1X1}"),
        }),
    )
    .await;
    assert_ne!(out.0, 400, "{}", text(&out));
}

// go: internal/handlers/media/image_content_type_test.go::TestFileToDataURI_DetectsContentType
#[tokio::test]
async fn detects_content_type() {
    let png: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";
    let jpeg: &[u8] = b"\xff\xd8\xff\xe0\x00\x10JFIF";
    let webp: &[u8] = b"RIFF\x2a\x00\x00\x00WEBPVP8 ";
    let cases: [(&str, Option<&str>, &[u8], &str); 6] = [
        ("PNG with missing Content-Type", None, png, "image/png"),
        ("PNG with application/octet-stream", OCTET, png, "image/png"),
        ("JPEG with missing Content-Type", None, jpeg, "image/jpeg"),
        ("JPEG with application/octet-stream", OCTET, jpeg, "image/jpeg"),
        ("WebP with missing Content-Type", None, webp, "image/webp"),
        ("WebP with application/octet-stream", OCTET, webp, "image/webp"),
    ];
    for (name, content_type, data, expected) in cases {
        let (base, log) = mock_json(OK_IMAGE).await;
        let (_dir, state) = state();
        seed_connection(
            &state,
            "conn-1",
            "xai",
            "apikey",
            1,
            json!({"apiKey": "sk-test", "baseUrl": base}),
        );
        let out = edit_multipart(
            &state,
            &[
                Part::Field("prompt", "p"),
                Part::Field("model", "xai/grok-2-image-1212"),
                Part::File("image", "test.img", content_type, data),
            ],
        )
        .await;
        assert_eq!(out.0, 200, "{name}: {}", text(&out));
        let image = log.first().json()["image"].as_str().unwrap().to_owned();
        let prefix = format!("data:{expected};base64,");
        assert!(image.starts_with(&prefix), "{name}: {image}");
    }
}
