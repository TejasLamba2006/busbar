use busbar_translator::shared::image_prefetch::{
    PrefetchError, max_raw_size_for_base64_limit, prefetch_inline_images, validate_prefetch_mime,
    validate_prefetch_url,
};
use serde_json::json;

/// Padded base64 byte length of `raw_len` raw bytes.
fn estimate_base64_payload_size(raw_len: u64) -> u64 {
    raw_len.div_ceil(3) * 4
}

#[test]
fn test_image_prefetch_classified_errors() {
    for input in [
        "ftp://example.com/a.png",
        "file:///etc/passwd",
        "data:image/png;base64,x",
        "javascript:alert(1)",
        "https://[::1]/a.png",
        "",
    ] {
        assert!(validate_prefetch_url(input, false).is_err(), "{input}");
    }
    for input in [
        "http://127.0.0.1/a.png",
        "http://10.0.0.1/a.png",
        "http://169.254.169.254/a.png",
        "http://192.168.1.1/a.png",
        "http://[fe80::1]/a.png",
        "https://localhost/a.png",
        "https://metadata.google.internal/a.png",
    ] {
        assert_eq!(
            validate_prefetch_url(input, false).err(),
            Some(PrefetchError::SsrfBlocked),
            "{input}"
        );
    }
    for input in [
        "text/html",
        "application/json",
        "application/octet-stream",
        "video/mp4",
        "audio/mpeg",
        "image/svg+xml",
        "",
    ] {
        assert_eq!(
            validate_prefetch_mime(input),
            Err(PrefetchError::UnsupportedMime),
            "{input}"
        );
    }
    for (size, expected) in [
        (0, 0),
        (1, 4),
        (2, 4),
        (3, 4),
        (4, 8),
        (5, 8),
        (6, 8),
        (1024, 1368),
    ] {
        assert_eq!(estimate_base64_payload_size(size), expected);
    }
    for limit in [5 << 20, 10 << 20, 20 << 20] {
        let raw = max_raw_size_for_base64_limit(limit);
        assert!(estimate_base64_payload_size(raw) <= limit);
        assert!(estimate_base64_payload_size(raw + 4) > limit);
    }
    assert_eq!(PrefetchError::Network.category(), "egress_network_error");
    assert_eq!(PrefetchError::Timeout.status(), 504);
    assert_eq!(PrefetchError::Canceled.status(), 499);
}

#[tokio::test]
async fn test_prefetch_preserves_untouched_numbers() {
    struct Image;
    impl busbar_translator::shared::image_prefetch::ImageFetcher for Image {
        async fn fetch(
            &self,
            _: url::Url,
            _: std::time::Duration,
        ) -> Result<busbar_translator::shared::image_prefetch::FetchResponse, PrefetchError> {
            Ok(busbar_translator::shared::image_prefetch::FetchResponse {
                status: 200,
                content_type: "image/png".into(),
                body: b"\x89PNG\r\n\x1a\n".to_vec(),
                content_length: None,
            })
        }
    }
    let source = json!({"seed":9007199254740993_u64,"max_tokens":1000000,"temperature":0.7,"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://images.example/a.png"}}]}]});
    let bytes = source.to_string();
    let output = prefetch_inline_images(bytes.as_bytes(), &Default::default(), &Image).await;
    let result: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(result["seed"], 9007199254740993_u64);
    assert_eq!(result["max_tokens"], 1000000);
    assert_eq!(result["temperature"], 0.7);
}

#[test]
fn test_prefetch_blocks_zoned_ipv6_literal() {
    for host in [
        "https://[::1%25lo]/a.png",
        "https://[fd00::254%25eth0]/a.png",
        "https://[fe80::1%25eth0]/a.png",
    ] {
        assert!(validate_prefetch_url(host, false).is_err(), "{host}");
    }
}
