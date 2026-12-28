//! Ports of `dashboard/models_catalog_cache_test.go`.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{http::StatusCode, response::IntoResponse};
use bytes::Bytes;
use tokio::sync::{Notify, Semaphore};

use super::{Captured, MAX_ENTRIES, ModelsCatalog};
use crate::admin::test_support::{call, test_state};

async fn ok_body(calls: Arc<AtomicUsize>, body: &'static str) -> Captured {
    calls.fetch_add(1, Ordering::SeqCst);
    Captured {
        status: StatusCode::OK,
        body: Bytes::from_static(body.as_bytes()),
    }
}

async fn text(response: axum::response::Response) -> (StatusCode, String) {
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

// go: internal/handlers/dashboard/models_catalog_cache_test.go::TestModelsCatalogCachesSuccessfulBody
#[tokio::test]
async fn caches_successful_body() {
    let catalog = ModelsCatalog::default();
    let calls = Arc::new(AtomicUsize::new(0));
    for call in 0..3 {
        let response = catalog
            .serve("conn-1", ok_body(calls.clone(), r#"{"models":[{"id":"a"}]}"#))
            .await;
        let (status, body) = text(response).await;
        assert_eq!(status, 200, "call {call}");
        assert_eq!(body, r#"{"models":[{"id":"a"}]}"#, "call {call}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1, "later opens must be cache hits");
}

// go: internal/handlers/dashboard/models_catalog_cache_test.go::TestModelsCatalogDoesNotCacheErrors
#[tokio::test]
async fn does_not_cache_errors() {
    let catalog = ModelsCatalog::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let produce = |calls: Arc<AtomicUsize>| async move {
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            Captured {
                status: StatusCode::UNAUTHORIZED,
                body: Bytes::from_static(br#"{"error":"bad key"}"#),
            }
        } else {
            Captured {
                status: StatusCode::OK,
                body: Bytes::from_static(br#"{"models":[]}"#),
            }
        }
    };
    let first = catalog.serve("conn-2", produce(calls.clone())).await;
    assert_eq!(first.status(), 401);
    let second = catalog.serve("conn-2", produce(calls.clone())).await;
    assert_eq!(second.status(), 200, "error must not be cached");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

// go: internal/handlers/dashboard/models_catalog_cache_test.go::TestModelsCatalogCollapsesConcurrentMisses
#[tokio::test]
async fn collapses_concurrent_misses() {
    let catalog = Arc::new(ModelsCatalog::default());
    let calls = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(Semaphore::new(0));
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let (catalog, calls, release) = (catalog.clone(), calls.clone(), release.clone());
        tasks.push(tokio::spawn(async move {
            let produce = async move {
                calls.fetch_add(1, Ordering::SeqCst);
                release.acquire().await.unwrap().forget();
                Captured {
                    status: StatusCode::OK,
                    body: Bytes::from_static(br#"{"models":[]}"#),
                }
            };
            catalog.serve("conn-3", produce).await.status()
        }));
    }
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    release.add_permits(1);
    for task in tasks {
        assert_eq!(task.await.unwrap(), 200);
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "upstream must be called once for 8 concurrent callers"
    );
}

// go: internal/handlers/dashboard/models_catalog_cache_test.go::TestModelsCatalogInvalidateForcesRefetch
#[tokio::test]
async fn invalidate_forces_refetch() {
    let catalog = ModelsCatalog::default();
    let calls = Arc::new(AtomicUsize::new(0));
    catalog.serve("conn-4", ok_body(calls.clone(), r#"{"models":[]}"#)).await;
    catalog.invalidate("conn-4");
    catalog.serve("conn-4", ok_body(calls.clone(), r#"{"models":[]}"#)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

// go: internal/handlers/dashboard/models_catalog_cache_test.go::TestModelsCatalogEntryExpires
#[tokio::test]
async fn entry_expires() {
    let catalog = ModelsCatalog::default();
    catalog.store("conn-5", Bytes::from_static(br#"{"models":[]}"#));
    catalog.expire("conn-5");
    let calls = Arc::new(AtomicUsize::new(0));
    catalog.serve("conn-5", ok_body(calls.clone(), r#"{"models":[]}"#)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "an expired entry must be refetched");
}

// go: internal/handlers/dashboard/models_catalog_cache_test.go::TestModelsCatalogEvictsWhenFull
#[test]
fn evicts_when_full() {
    let catalog = ModelsCatalog::default();
    for i in 0..MAX_ENTRIES + 5 {
        let key = format!("{}{}", char::from(b'a' + (i % 26) as u8), i / 26);
        catalog.store(&key, Bytes::from_static(b"{}"));
    }
    assert!(catalog.len() <= MAX_ENTRIES, "cache holds {} entries", catalog.len());
}

// go: internal/handlers/dashboard/models_catalog_cache_test.go::TestModelsCatalogWriterCapturesStatusAndBody
#[tokio::test]
async fn writer_captures_status_and_body() {
    let response = (StatusCode::IM_A_TEAPOT, "hi").into_response();
    let captured = Captured::from_response(response).await;
    assert_eq!(captured.status, 418);
    assert_eq!(&captured.body[..], b"hi");
}

// go: internal/handlers/dashboard/models_catalog_cache_test.go::TestModelsCatalogWriterDefaultsTo200
#[tokio::test]
async fn writer_defaults_to_200() {
    let captured = Captured::from_response("x".into_response()).await;
    assert_eq!(captured.status, 200, "a body written before any status is a 200");
}

// go: internal/handlers/dashboard/models_catalog_cache_test.go::TestModelsCatalogInvalidatedByConnectionEditAndDelete
#[tokio::test]
async fn invalidated_by_connection_edit_and_delete() {
    let (_file, state) = test_state();
    let conn_id = "conn-cache-invalidate";
    let mut data = busbar_db::repo::Obj::new();
    data.insert("apiKey".into(), serde_json::json!("sk-x"));
    data.insert(
        "providerSpecificData".into(),
        serde_json::json!({"baseUrl":"https://api.example.com/v1"}),
    );
    state
        .repo
        .create_provider_connection(conn_id, "openai-compatible-chat-abc", "apikey", "Node", None, &data)
        .unwrap();
    let live = &super::LIVE;
    live.store(conn_id, Bytes::from_static(br#"{"models":[{"id":"stale"}]}"#));
    assert!(live.has(conn_id), "precondition: cache entry should be present");

    let (status, body) = call(
        &state,
        "PUT",
        &format!("/api/connections/{conn_id}"),
        Some(r#"{"name":"Renamed"}"#),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(!live.has(conn_id), "edit left a stale catalogue cached");

    live.store(conn_id, Bytes::from_static(br#"{"models":[{"id":"stale"}]}"#));
    let (status, body) = call(&state, "DELETE", &format!("/api/connections/{conn_id}"), None).await;
    assert_eq!(status, 200, "{body}");
    assert!(!live.has(conn_id), "delete left a cached catalogue for a removed connection");
}

// go: internal/handlers/dashboard/models_catalog_cache_test.go::TestModelsCatalogInvalidateDuringFlightDoesNotRestoreStaleBody
#[tokio::test]
async fn invalidate_during_flight_does_not_restore_stale_body() {
    let catalog = Arc::new(ModelsCatalog::default());
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let produce = {
        let (calls, started, release) = (calls.clone(), started.clone(), release.clone());
        move || {
            let (calls, started, release) = (calls.clone(), started.clone(), release.clone());
            async move {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    started.notify_one();
                    release.notified().await;
                }
                Captured {
                    status: StatusCode::OK,
                    body: Bytes::from_static(br#"{"models":[{"id":"pre-sync"}]}"#),
                }
            }
        }
    };
    let flight = {
        let (catalog, produce) = (catalog.clone(), produce.clone());
        tokio::spawn(async move { catalog.serve("conn-race", produce()).await.status() })
    };
    started.notified().await;
    catalog.invalidate("conn-race");
    release.notify_one();
    flight.await.unwrap();
    assert!(!catalog.has("conn-race"), "stale body restored after invalidate");

    catalog.serve("conn-race", produce()).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "invalidate must survive the in-flight fetch"
    );
}
