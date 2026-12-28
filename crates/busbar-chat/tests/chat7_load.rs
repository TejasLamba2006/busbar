//! Many requests at once through one account, as several coding agents behind one key produce them.

mod common;

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::http::StatusCode;
use common::{Reply, call, chat, fixture, spawn_mock};

const PARALLEL: usize = 80;

#[tokio::test(flavor = "multi_thread")]
async fn one_account_serves_a_burst_of_parallel_requests() {
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = seen.clone();
    let upstream = spawn_mock(move |_, _| {
        counter.fetch_add(1, Ordering::SeqCst);
        Reply::ok("pong").after(Duration::from_millis(100))
    })
    .await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-busy", 1, &upstream.url);
    let app = f.app();

    let started = std::time::Instant::now();
    let replies = futures::future::join_all((0..PARALLEL).map(|_| {
        let app = app.clone();
        async move { call(&app, "/chat/completions", &chat("deepseek/deepseek-chat")).await }
    }))
    .await;

    for (status, _, body) in &replies {
        assert_eq!(*status, StatusCode::OK, "{body}");
    }
    assert_eq!(seen.load(Ordering::SeqCst), PARALLEL, "one upstream call per request");
    // Three at a time would need 27 rounds of 100 ms.
    assert!(started.elapsed() < Duration::from_millis(2000), "ran in parallel: {:?}", started.elapsed());
    let row = f.repo.get_provider_connection_by_id("conn-busy").unwrap().unwrap();
    assert!(!row.data.contains("rateLimitedUntil"), "load must not park the account: {}", row.data);
}

#[test]
fn only_the_providers_own_failures_reach_the_breaker() {
    use busbar_chat::resilience_admit::attempt_status;
    use busbar_core::Error;

    assert_eq!(attempt_status(&Err(Error::Transport("reset".into()))), Some(0));
    assert_eq!(attempt_status(&Err(Error::Upstream { status: 429, body: String::new() })), Some(429));
    assert_eq!(attempt_status(&Err(Error::BadRequest("no messages".into()))), None);
    assert_eq!(attempt_status(&Err(Error::Internal("bug".into()))), None);
}
