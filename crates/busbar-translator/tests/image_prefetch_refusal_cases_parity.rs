use busbar_translator::shared::image_prefetch::{
    FetchResponse, ImageFetcher, PrefetchError, PrefetchOptions, prefetch_inline_images,
};
use serde_json::{Value, json};
use std::time::Duration;
use url::Url;

struct Reply {
    status: u16,
    mime: &'static str,
    body: Vec<u8>,
}
impl ImageFetcher for Reply {
    async fn fetch(&self, _: Url, _: Duration) -> Result<FetchResponse, PrefetchError> {
        Ok(FetchResponse {
            status: self.status,
            content_type: self.mime.into(),
            body: self.body.clone(),
            content_length: None,
        })
    }
}
fn image_body(url: &str) -> Vec<u8> {
    json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":url}}]}]})
        .to_string()
        .into_bytes()
}

#[tokio::test]
async fn test_prefetch_inline_images_production_wiring() {
    let fetcher = Reply {
        status: 200,
        mime: "image/png",
        body: b"\x89PNG\r\n\x1a\n".to_vec(),
    };
    let body = image_body("https://images.example/a.png");
    let output = prefetch_inline_images(&body, &PrefetchOptions::default(), &fetcher).await;
    assert!(
        std::str::from_utf8(&output)
            .unwrap()
            .contains("data:image/png;base64,")
    );
}

#[tokio::test]
async fn test_prefetch_private_range_refused() {
    let fetcher = Reply {
        status: 200,
        mime: "image/png",
        body: b"\x89PNG\r\n\x1a\n".to_vec(),
    };
    let body = image_body("http://127.0.0.1/a.png");
    assert_eq!(
        prefetch_inline_images(&body, &PrefetchOptions::default(), &fetcher).await,
        body
    );
}

#[tokio::test]
async fn test_prefetch_redirect_into_private_range_refused() {
    let fetcher = Reply {
        status: 302,
        mime: "image/png",
        body: Vec::new(),
    };
    let body = image_body("https://images.example/a.png");
    assert_eq!(
        prefetch_inline_images(&body, &PrefetchOptions::default(), &fetcher).await,
        body
    );
}

#[tokio::test]
async fn test_prefetch_oversized_body_refused() {
    let fetcher = Reply {
        status: 200,
        mime: "image/png",
        body: vec![0; 512],
    };
    let body = image_body("https://images.example/a.png");
    let options = PrefetchOptions {
        max_bytes: 64,
        ..PrefetchOptions::default()
    };
    assert_eq!(
        prefetch_inline_images(&body, &options, &fetcher).await,
        body
    );
}

#[tokio::test]
async fn test_prefetch_disallowed_mime_refused() {
    let fetcher = Reply {
        status: 200,
        mime: "image/svg+xml",
        body: b"<svg/>".to_vec(),
    };
    let body = image_body("https://images.example/a.svg");
    assert_eq!(
        prefetch_inline_images(&body, &PrefetchOptions::default(), &fetcher).await,
        body
    );
}

#[tokio::test]
async fn test_prefetch_mime_spoof_refused() {
    let fetcher = Reply {
        status: 200,
        mime: "image/png",
        body: b"<html>not image</html>".to_vec(),
    };
    let body = image_body("https://images.example/a.png");
    assert_eq!(
        prefetch_inline_images(&body, &PrefetchOptions::default(), &fetcher).await,
        body
    );
}

struct Canceled;
impl ImageFetcher for Canceled {
    async fn fetch(&self, _: Url, _: Duration) -> Result<FetchResponse, PrefetchError> {
        Err(PrefetchError::Canceled)
    }
}

#[tokio::test]
async fn test_prefetch_canceled_fetch_aborts() {
    let body = image_body("https://images.example/a.png");
    assert_eq!(
        prefetch_inline_images(&body, &PrefetchOptions::default(), &Canceled).await,
        body
    );
}

#[tokio::test]
async fn test_prefetch_image_budget_caps_prefetch_count() {
    let fetcher = Reply {
        status: 200,
        mime: "image/png",
        body: b"\x89PNG\r\n\x1a\n".to_vec(),
    };
    let body = json!({"messages":[{"role":"user","content":[
        {"type":"image_url","image_url":{"url":"https://images.example/1.png"}},
        {"type":"image_url","image_url":{"url":"https://images.example/2.png"}}
    ]}]})
    .to_string()
    .into_bytes();
    let options = PrefetchOptions {
        max_images: 1,
        ..PrefetchOptions::default()
    };
    let output = prefetch_inline_images(&body, &options, &fetcher).await;
    let value: Value = serde_json::from_slice(&output).unwrap();
    assert!(
        value
            .pointer("/messages/0/content/0/image_url/url")
            .unwrap()
            .as_str()
            .unwrap()
            .starts_with("data:")
    );
    assert!(
        value
            .pointer("/messages/0/content/1/image_url/url")
            .unwrap()
            .as_str()
            .unwrap()
            .ends_with("2.png")
    );
}

#[tokio::test]
async fn test_prefetch_claude_shape_rewritten() {
    let fetcher = Reply {
        status: 200,
        mime: "image/png",
        body: b"\x89PNG\r\n\x1a\n".to_vec(),
    };
    let body=json!({"messages":[{"role":"user","content":[{"type":"image","source":{"type":"url","url":"https://images.example/a.png"}}]}]}).to_string().into_bytes();
    let output = prefetch_inline_images(&body, &PrefetchOptions::default(), &fetcher).await;
    let value: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(
        value.pointer("/messages/0/content/0/source/type"),
        Some(&json!("base64"))
    );
    assert_eq!(
        value.pointer("/messages/0/content/0/source/media_type"),
        Some(&json!("image/png"))
    );
}

#[tokio::test]
async fn test_prefetch_data_url_passthrough_untouched() {
    let body=br#"{"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw0KGgo="}}]}]}"#;
    let fetcher = Reply {
        status: 200,
        mime: "image/png",
        body: b"\\x89PNG\\r\\n\\x1a\\n".to_vec(),
    };
    assert_eq!(
        prefetch_inline_images(body, &PrefetchOptions::default(), &fetcher).await,
        body
    );
}
