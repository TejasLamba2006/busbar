use busbar_translator::shared::image_prefetch::{
    FetchResponse, ImageFetcher, PrefetchError, PrefetchOptions, prefetch_inline_images,
    validate_prefetch_url,
};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use url::Url;

fn tiny_png() -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend([0u8; 120]);
    png
}

fn prefetch_test_body(image_url: &str) -> Vec<u8> {
    format!(
        r#"{{"model":"m","messages":[{{"role":"user","content":[{{"type":"image_url","image_url":{{"url":"{image_url}"}}}}]}}]}}"#
    )
    .into_bytes()
}

/// Serves one fixed response and counts how often the origin was reached.
struct Origin {
    content_type: &'static str,
    body: Vec<u8>,
    hits: AtomicUsize,
    fail: Option<PrefetchError>,
}
impl Origin {
    fn serving(content_type: &'static str, body: Vec<u8>) -> Self {
        Self {
            content_type,
            body,
            hits: AtomicUsize::new(0),
            fail: None,
        }
    }
}
impl ImageFetcher for Origin {
    async fn fetch(&self, _: Url, _: Duration) -> Result<FetchResponse, PrefetchError> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = self.fail {
            return Err(error);
        }
        Ok(FetchResponse {
            status: 200,
            content_type: self.content_type.into(),
            body: self.body.clone(),
            content_length: None,
        })
    }
}

fn allow() -> PrefetchOptions {
    PrefetchOptions {
        allow_loopback: true,
        ..PrefetchOptions::default()
    }
}

// go: internal/translator/image_prefetch_wiring_test.go::TestPrefetchInlineImages_Refusals
#[tokio::test]
async fn prefetch_inline_images_refusals() {
    let png = tiny_png();

    // private_range_refused: literal loopback is refused before any dial.
    let origin = Origin::serving("image/png", png.clone());
    let body = prefetch_test_body("http://127.0.0.1:41000/a.png");
    let out = prefetch_inline_images(&body, &PrefetchOptions::default(), &origin).await;
    assert_eq!(out, body, "private-range URL was rewritten");
    assert_eq!(origin.hits.load(Ordering::SeqCst), 0);

    // redirect_into_private_range_refused: every hop passes the same URL guard.
    assert_eq!(
        validate_prefetch_url("http://169.254.169.254/latest/meta-data/", true),
        Err(PrefetchError::SsrfBlocked)
    );

    // oversized_body_refused
    let mut big = png.clone();
    big.extend(vec![0u8; 4096]);
    let origin = Origin::serving("image/png", big);
    let body = prefetch_test_body("https://images.example/a.png");
    let opts = PrefetchOptions {
        max_bytes: 256,
        ..allow()
    };
    assert_eq!(
        prefetch_inline_images(&body, &opts, &origin).await,
        body,
        "oversized image was inlined"
    );

    // disallowed_mime_refused
    let origin = Origin::serving(
        "image/svg+xml",
        br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#.to_vec(),
    );
    let body = prefetch_test_body("https://images.example/a.svg");
    assert_eq!(
        prefetch_inline_images(&body, &allow(), &origin).await,
        body,
        "SVG was inlined"
    );

    // mime_spoof_refused
    let origin = Origin::serving(
        "image/png",
        b"<!DOCTYPE html><html><body>not an image</body></html>".to_vec(),
    );
    let body = prefetch_test_body("https://images.example/a.png");
    assert_eq!(
        prefetch_inline_images(&body, &allow(), &origin).await,
        body,
        "HTML spoofed as PNG was inlined"
    );

    // canceled_context_aborts: a canceled egress never inlines anything.
    let origin = Origin {
        fail: Some(PrefetchError::Canceled),
        ..Origin::serving("image/png", png.clone())
    };
    let body = prefetch_test_body("https://images.example/a.png");
    assert_eq!(
        prefetch_inline_images(&body, &allow(), &origin).await,
        body,
        "canceled context still inlined"
    );

    // image_budget_caps_prefetch_count
    let origin = Origin::serving("image/png", png.clone());
    let body = br#"{"model":"m","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://images.example/1.png"}},{"type":"image_url","image_url":{"url":"https://images.example/2.png"}}]}]}"#;
    let opts = PrefetchOptions {
        max_images: 1,
        ..allow()
    };
    let out = String::from_utf8(prefetch_inline_images(body, &opts, &origin).await).unwrap();
    assert_eq!(out.matches("data:image/png;base64,").count(), 1, "{out}");
    assert!(
        out.contains("/2.png"),
        "second image should have stayed a URL:\n{out}"
    );

    // claude_shape_rewritten
    let origin = Origin::serving("image/png", png.clone());
    let body = br#"{"model":"m","messages":[{"role":"user","content":[{"type":"image","source":{"type":"url","url":"https://images.example/a.png"}}]}]}"#;
    let out = String::from_utf8(prefetch_inline_images(body, &allow(), &origin).await).unwrap();
    assert!(
        !out.contains("images.example"),
        "claude url source not rewritten:\n{out}"
    );
    assert!(
        out.contains(r#""type":"base64""#) && out.contains(r#""media_type":"image/png""#),
        "{out}"
    );

    // data_url_passthrough_untouched
    let origin = Origin::serving("image/png", png);
    let body = prefetch_test_body("data:image/png;base64,iVBORw0KGgo=");
    assert_eq!(prefetch_inline_images(&body, &allow(), &origin).await, body);
    assert_eq!(origin.hits.load(Ordering::SeqCst), 0);
}

// go: internal/translator/image_prefetch_verify_gaps_test.go::TestPrefetch_LabelsByMagicBytes
#[tokio::test]
async fn prefetch_labels_by_magic_bytes() {
    let mut gif = b"GIF89a".to_vec();
    gif.extend([0u8; 120]);
    let origin = Origin::serving("image/png", gif);
    let body = prefetch_test_body("https://images.example/a.png");
    let out = String::from_utf8(prefetch_inline_images(&body, &allow(), &origin).await).unwrap();
    assert!(out.contains("data:image/gif;base64,"), "{out}");
    assert!(
        !out.contains("data:image/png;base64,"),
        "declared Content-Type won over the bytes:\n{out}"
    );
}

// go: internal/translator/image_prefetch_verify_gaps_test.go::TestPrefetch_BlocksCloudMetadataRanges
#[test]
fn prefetch_blocks_cloud_metadata_ranges() {
    for raw in [
        "http://100.100.100.200/latest/meta-data/",
        "http://100.64.0.1/a.png",
        "http://192.0.0.192/a.png",
        "http://198.18.0.1/a.png",
    ] {
        assert!(
            validate_prefetch_url(raw, false).is_err(),
            "{raw} was allowed"
        );
    }
}

// go: internal/translator/image_prefetch_verify_gaps_test.go::TestPrefetch_KeepsPublicAddressesReachable
#[test]
fn prefetch_keeps_public_addresses_reachable() {
    for raw in [
        "https://1.1.1.1/a.png",
        "https://8.8.8.8/a.png",
        "https://93.184.216.34/a.png",
        "https://100.63.255.255/a.png",
        "https://100.128.0.1/a.png",
    ] {
        assert!(
            validate_prefetch_url(raw, false).is_ok(),
            "{raw} was refused"
        );
    }
}

// go: internal/translator/image_prefetch_verify_gaps_test.go::TestPrefetch_RewritesResponsesInput
#[tokio::test]
async fn prefetch_rewrites_responses_input() {
    let origin = Origin::serving("image/png", tiny_png());
    let body = br#"{"model":"m","input":[{"role":"user","content":[{"type":"input_image","image_url":"https://images.example/a.png"}]}]}"#;
    let out = String::from_utf8(prefetch_inline_images(body, &allow(), &origin).await).unwrap();
    assert!(
        !out.contains("images.example"),
        "Responses input_image kept its remote URL:\n{out}"
    );
    assert!(out.contains("data:image/png;base64,"), "{out}");
}

// go: internal/translator/image_prefetch_verify_gaps_test.go::TestPrefetch_BlocksZonedIPv6Literal
#[test]
fn prefetch_blocks_zoned_ipv6_literal() {
    for raw in [
        "https://[::1%25lo]:41249/a.png",
        "https://[fd00:ec2::254%25eth0]/a.png",
        "https://[fe80::1%25eth0]/a.png",
    ] {
        assert!(
            validate_prefetch_url(raw, false).is_err(),
            "{raw} was allowed"
        );
    }
}
