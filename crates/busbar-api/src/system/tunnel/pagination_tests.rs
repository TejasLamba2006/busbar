//! Ports of `internal/tunnel/cloudflare_api_pagination_test.go`.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use serde::Deserialize;

use super::cloudflare::Cloudflare;
use super::test_support::mock_api;

#[derive(Deserialize)]
struct Item {
    #[allow(dead_code)]
    id: String,
}

// go: internal/tunnel/cloudflare_api_pagination_test.go::TestListAllPages_StopsOnEmptyResultAndMissingResultInfo
#[tokio::test]
async fn list_all_pages_stops_on_empty_result_and_missing_result_info() {
    // An empty result with total_count zero stops after the first page.
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    let base = mock_api(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        r#"{"success":true,"errors":[],"result":[],"result_info":{"page":1,"per_page":100,"total_count":0}}"#
            .into()
    })
    .await;
    let tunnels: Vec<Item> = Cloudflare::new(base)
        .list_all_pages("tok", "/accounts/a1/cfd_tunnel?is_deleted=false")
        .await
        .unwrap();
    assert!(tunnels.is_empty());
    assert_eq!(requests.load(Ordering::SeqCst), 1, "requests for an empty list");

    // A response without result_info stops after the first page without duplicating items.
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    let base = mock_api(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        r#"{"success":true,"errors":[],"result":[{"id":"z1"}]}"#.into()
    })
    .await;
    let zones: Vec<Item> = Cloudflare::new(base)
        .list_all_pages("tok", "/zones")
        .await
        .unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 1, "requests without result_info");
    assert_eq!(zones.len(), 1, "must not duplicate the page across 100 iterations");
}
