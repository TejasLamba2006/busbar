use busbar_translator::shared::image_prefetch::{
    FetchResponse, ImageFetcher, PrefetchError, PrefetchOptions, max_raw_size_for_base64_limit,
    prefetch_inline_images, prefetch_mime_type, validate_prefetch_mime, validate_prefetch_url,
};
use serde_json::Value;

/// Padded base64 byte length of `raw_len` raw bytes.
fn estimate_base64_payload_size(raw_len: u64) -> u64 {
    raw_len.div_ceil(3) * 4
}
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use url::Url;

#[test]
fn image_prefetch_classifies_invalid_urls_and_private_network_targets() {
    for url in [
        "",
        "file:///tmp/a.png",
        "ftp://example.com/a.png",
        "http:///missing-host",
    ] {
        assert_eq!(
            validate_prefetch_url(url, false).err(),
            Some(PrefetchError::InvalidScheme)
        );
    }
    for url in [
        "http://127.0.0.1/a.png",
        "https://localhost/a.png",
        "https://metadata.google.internal/a.png",
        "https://10.0.0.1/a.png",
        "https://[::1]/a.png",
        "https://[fd00::1]/a.png",
        "https://[fe80::1]/a.png",
        "https://100.100.100.200/a.png",
        "https://192.0.0.192/a.png",
    ] {
        assert_eq!(
            validate_prefetch_url(url, false).err(),
            Some(PrefetchError::SsrfBlocked),
            "{url}"
        );
    }
    for url in [
        "https://1.1.1.1/a.png",
        "https://100.63.255.255/a.png",
        "https://100.128.0.1/a.png",
    ] {
        assert!(validate_prefetch_url(url, false).is_ok(), "{url}");
    }
    assert!(validate_prefetch_url("http://127.0.0.1/a.png", true).is_ok());
    for url in ["https://[::1%25lo]/a.png", "https://[fd00::1%25eth0]/a.png"] {
        assert!(
            validate_prefetch_url(url, false).is_err(),
            "zoned private IP {url}"
        );
    }
}

#[test]
fn image_prefetch_checks_mime_allowlist_and_magic_bytes() {
    for mime in [
        "image/jpeg",
        "image/png",
        "image/webp",
        "image/gif",
        "image/png; charset=binary",
    ] {
        assert!(validate_prefetch_mime(mime).is_ok(), "{mime}");
    }
    for mime in ["text/plain", "image/svg+xml", "application/octet-stream"] {
        assert_eq!(
            validate_prefetch_mime(mime),
            Err(PrefetchError::UnsupportedMime)
        );
    }
    assert_eq!(prefetch_mime_type("image/png", b"GIF89a"), Ok("image/gif"));
    assert_eq!(
        prefetch_mime_type("image/gif", b"not an image"),
        Err(PrefetchError::UnsupportedMime)
    );
    assert_eq!(estimate_base64_payload_size(0), 0);
    assert_eq!(
        (1..=6)
            .map(estimate_base64_payload_size)
            .collect::<Vec<_>>(),
        [4, 4, 4, 8, 8, 8]
    );
    assert!(estimate_base64_payload_size(max_raw_size_for_base64_limit(1024)) <= 1024);
}

struct CountingFetcher {
    calls: AtomicUsize,
}
impl ImageFetcher for CountingFetcher {
    async fn fetch(&self, _: Url, _: Duration) -> Result<FetchResponse, PrefetchError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(FetchResponse {
            status: 200,
            content_type: "image/png".into(),
            body: b"\x89PNG\r\n\x1a\nsmall".to_vec(),
            content_length: None,
        })
    }
}

#[tokio::test]
async fn image_prefetch_rewrites_responses_image_strings_without_changing_numbers() {
    let fetcher = CountingFetcher {
        calls: AtomicUsize::new(0),
    };
    let input = br#"{"model":"m","seed":9007199254740993,"input":[{"role":"user","content":[{"type":"input_image","image_url":"https://images.example/a.png"}]}]}"#;
    let output = prefetch_inline_images(input, &PrefetchOptions::default(), &fetcher).await;
    let value: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(value["seed"], 9007199254740993_u64);
    assert_eq!(
        value["input"][0]["content"][0]["image_url"],
        "data:image/png;base64,iVBORw0KGgpzbWFsbA=="
    );
    assert_eq!(fetcher.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn image_prefetch_refused_urls_do_not_consume_success_budget() {
    let fetcher = CountingFetcher {
        calls: AtomicUsize::new(0),
    };
    let input = br#"{"messages":[{"role":"user","content":[
        {"type":"image_url","image_url":{"url":"ftp://example.com/a.png"}},
        {"type":"image_url","image_url":{"url":"http://10.0.0.1/a.png"}},
        {"type":"image_url","image_url":{"url":"https://images.example/a.png"}}
    ]}]}"#;
    let options = PrefetchOptions {
        max_images: 1,
        ..PrefetchOptions::default()
    };
    let output = prefetch_inline_images(input, &options, &fetcher).await;
    assert!(
        std::str::from_utf8(&output)
            .unwrap()
            .contains("data:image/png;base64,")
    );
    assert_eq!(fetcher.calls.load(Ordering::SeqCst), 1);
}
