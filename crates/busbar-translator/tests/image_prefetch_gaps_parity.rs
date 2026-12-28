use busbar_translator::shared::image_prefetch::{
    FetchResponse, ImageFetcher, PrefetchError, PrefetchOptions, prefetch_inline_images,
    validate_prefetch_url,
};
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use url::Url;

struct FixedImage {
    mime: &'static str,
    bytes: &'static [u8],
}
impl ImageFetcher for FixedImage {
    async fn fetch(&self, _: Url, _: Duration) -> Result<FetchResponse, PrefetchError> {
        Ok(FetchResponse {
            status: 200,
            content_type: self.mime.into(),
            body: self.bytes.to_vec(),
            content_length: None,
        })
    }
}

#[tokio::test]
async fn test_prefetch_refusals_do_not_spend_the_budget() {
    struct OneHit(AtomicUsize);
    impl ImageFetcher for OneHit {
        async fn fetch(&self, _: Url, _: Duration) -> Result<FetchResponse, PrefetchError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(FetchResponse {
                status: 200,
                content_type: "image/png".into(),
                body: b"\x89PNG\r\n\x1a\n".to_vec(),
                content_length: None,
            })
        }
    }
    let fetcher = OneHit(AtomicUsize::new(0));
    let body = json!({"messages":[{"role":"user","content":[
        {"type":"image_url","image_url":{"url":"ftp://example.com/a.png"}},
        {"type":"image_url","image_url":{"url":"http://10.0.0.1/a.png"}},
        {"type":"image_url","image_url":{"url":"http://127.0.0.1/a.png"}},
        {"type":"image_url","image_url":{"url":"ftp://example.com/b.png"}},
        {"type":"image_url","image_url":{"url":"https://images.example/good.png"}}
    ]}]});
    let options = PrefetchOptions {
        max_images: 1,
        allow_loopback: true,
        ..PrefetchOptions::default()
    };
    let output = prefetch_inline_images(body.to_string().as_bytes(), &options, &fetcher).await;
    assert!(
        std::str::from_utf8(&output)
            .unwrap()
            .contains("data:image/png;base64,")
    );
    assert_eq!(fetcher.0.load(Ordering::SeqCst), 1);
}

#[test]
fn test_prefetch_blocks_zoned_ipv6_literal() {
    for raw in [
        "https://[::1%25lo]:41249/a.png",
        "https://[fd00:ec2::254%25eth0]/a.png",
        "https://[fe80::1%25eth0]/a.png",
    ] {
        assert!(validate_prefetch_url(raw, false).is_err());
    }
}

#[tokio::test]
async fn test_prefetch_rewrites_string_image_url() {
    let body = json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":"https://images.example/a.png"}]}]});
    let fetcher = FixedImage {
        mime: "image/png",
        bytes: b"\x89PNG\r\n\x1a\n",
    };
    let output = prefetch_inline_images(
        body.to_string().as_bytes(),
        &PrefetchOptions::default(),
        &fetcher,
    )
    .await;
    let result: Value = serde_json::from_slice(&output).unwrap();
    assert!(
        result
            .pointer("/messages/0/content/0/image_url")
            .unwrap()
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
}
