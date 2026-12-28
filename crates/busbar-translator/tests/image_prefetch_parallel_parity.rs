use busbar_translator::shared::image_prefetch::{
    FetchResponse, ImageFetcher, PrefetchError, PrefetchOptions, prefetch_inline_images,
};
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use url::Url;

struct ConcurrentFetcher {
    active: AtomicUsize,
    maximum: AtomicUsize,
    calls: AtomicUsize,
}
impl ConcurrentFetcher {
    fn new() -> Self {
        Self {
            active: AtomicUsize::new(0),
            maximum: AtomicUsize::new(0),
            calls: AtomicUsize::new(0),
        }
    }
}
impl ImageFetcher for ConcurrentFetcher {
    async fn fetch(&self, _: Url, _: Duration) -> Result<FetchResponse, PrefetchError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let current = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.maximum.fetch_max(current, Ordering::SeqCst);
        tokio::task::yield_now().await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(FetchResponse {
            status: 200,
            content_type: "image/png".into(),
            body: b"\x89PNG\r\n\x1a\n".to_vec(),
            content_length: None,
        })
    }
}

#[tokio::test]
async fn test_prefetch_fetches_images_concurrently() {
    let fetcher = ConcurrentFetcher::new();
    let blocks=(0..4).map(|i|json!({"type":"image_url","image_url":{"url":format!("https://images.example/{i}.png")}})).collect::<Vec<_>>();
    let body = json!({"messages":[{"role":"user","content":blocks}]});
    let result = prefetch_inline_images(
        body.to_string().as_bytes(),
        &PrefetchOptions::default(),
        &fetcher,
    )
    .await;
    assert!(fetcher.maximum.load(Ordering::SeqCst) > 1);
    assert_eq!(
        std::str::from_utf8(&result)
            .unwrap()
            .matches("data:image/png;base64,")
            .count(),
        4
    );
}

#[tokio::test]
async fn test_prefetch_budget_applies_in_document_order() {
    let fetcher = ConcurrentFetcher::new();
    let blocks=(0..6).map(|i|json!({"type":"image_url","image_url":{"url":format!("https://images.example/{i}.png")}})).collect::<Vec<_>>();
    let body = json!({"messages":[{"role":"user","content":blocks}]});
    let options = PrefetchOptions {
        max_images: 2,
        ..PrefetchOptions::default()
    };
    let result = prefetch_inline_images(body.to_string().as_bytes(), &options, &fetcher).await;
    let output: serde_json::Value = serde_json::from_slice(&result).unwrap();
    assert!(
        output
            .pointer("/messages/0/content/0/image_url/url")
            .unwrap()
            .as_str()
            .unwrap()
            .starts_with("data:")
    );
    assert!(
        output
            .pointer("/messages/0/content/1/image_url/url")
            .unwrap()
            .as_str()
            .unwrap()
            .starts_with("data:")
    );
    assert!(
        output
            .pointer("/messages/0/content/2/image_url/url")
            .unwrap()
            .as_str()
            .unwrap()
            .starts_with("https:")
    );
    assert_eq!(fetcher.calls.load(Ordering::SeqCst), 2);
}

struct CountingFetcher {
    calls: Arc<AtomicUsize>,
}
impl ImageFetcher for CountingFetcher {
    async fn fetch(&self, _: Url, _: Duration) -> Result<FetchResponse, PrefetchError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(FetchResponse {
            status: 200,
            content_type: "image/png".into(),
            body: b"\x89PNG\r\n\x1a\n".to_vec(),
            content_length: None,
        })
    }
}

#[tokio::test]
async fn test_prefetch_shared_client_across_passes() {
    let calls = Arc::new(AtomicUsize::new(0));
    let fetcher = CountingFetcher {
        calls: calls.clone(),
    };
    for _ in 0..2 {
        let body=br#"{"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://images.example/a.png"}}]}]}"#;
        prefetch_inline_images(body, &PrefetchOptions::default(), &fetcher).await;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn test_prefetch_refusal_prefix_does_not_starve_the_budget() {
    let fetcher = ConcurrentFetcher::new();
    let blocks=(0..4).map(|i|json!({"type":"image_url","image_url":{"url":format!("https://images.example/bad{i}.png")}})).chain([json!({"type":"image_url","image_url":{"url":"https://images.example/good.png"}})]).collect::<Vec<_>>();
    let body = json!({"messages":[{"role":"user","content":blocks}]});
    let options = PrefetchOptions {
        max_images: 1,
        ..PrefetchOptions::default()
    };
    let result = prefetch_inline_images(body.to_string().as_bytes(), &options, &fetcher).await;
    assert!(
        std::str::from_utf8(&result)
            .unwrap()
            .contains("data:image/png;base64,")
    );
}

#[tokio::test]
async fn test_prefetch_healthy_body_costs_one_wave() {
    let fetcher = ConcurrentFetcher::new();
    let blocks=(0..4).map(|i|json!({"type":"image_url","image_url":{"url":format!("https://images.example/{i}.png")}})).collect::<Vec<_>>();
    let body = json!({"messages":[{"role":"user","content":blocks}]});
    prefetch_inline_images(
        body.to_string().as_bytes(),
        &PrefetchOptions::default(),
        &fetcher,
    )
    .await;
    assert_eq!(fetcher.calls.load(Ordering::SeqCst), 4);
}
