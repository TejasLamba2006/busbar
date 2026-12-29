mod common;

use axum::http::StatusCode;
use common::{Reply, call, fixture, spawn_mock};
use serde_json::{Value, json};

fn session_request(model: &str, session: &str) -> Value {
    json!({"model":model,"messages":[{"role":"user","content":"hello"}],"metadata":{"session_id":session}})
}

// go: internal/handlers/chat/session_rotation_test.go::TestGetBestConnection_SessionAffinityPinning
#[tokio::test]
async fn separate_sessions_pin_distinct_accounts_across_turns() {
    let first = spawn_mock(|_, _| Reply::ok("first account")).await;
    let second = spawn_mock(|_, _| Reply::ok("second account")).await;
    let f = fixture();
    f.upstream_conn("openai", "p1-affinity-a", 0, &first.url);
    f.upstream_conn("openai", "p1-affinity-b", 1, &second.url);
    f.raw_settings(
        r#"{"providerStrategies":{"openai":{"rotateStrategy":"round-robin","stickyLimit":1}}}"#,
    );
    let app = f.app();

    for session in ["terminal-a", "terminal-b"] {
        let (status, _, body) = call(
            &app,
            "/chat/completions",
            &session_request("openai/gpt-4o", session),
        )
        .await;
        assert_eq!(status.as_u16(), 200, "{body}");
    }
    let (status, _, body) = call(
        &app,
        "/chat/completions",
        &session_request("openai/gpt-4o", "terminal-a"),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let (status, _, body) = call(
        &app,
        "/chat/completions",
        &session_request("openai/gpt-4o", "terminal-b"),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{body}");

    assert_eq!((first.hits(), second.hits()), (2, 2));
    let bodies = first.bodies.lock();
    assert!(
        bodies
            .iter()
            .all(|body| body["messages"][0]["content"] == "hello")
    );
}

// go: internal/handlers/chat/session_failover_test.go::TestFallback_RebindsAffinityOn429
#[tokio::test]
async fn retryable_failure_rebinds_session_to_serving_account() {
    let first =
        spawn_mock(|_, _| Reply::json(429, r#"{"error":{"message":"rate limited"}}"#)).await;
    let second = spawn_mock(|_, _| Reply::ok("serving account")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "p1-affinity-failing", 0, &first.url);
    f.upstream_conn("deepseek", "p1-affinity-serving", 1, &second.url);
    f.raw_settings(
        r#"{"providerStrategies":{"deepseek":{"rotateStrategy":"round-robin","stickyLimit":1}}}"#,
    );
    let app = f.app();

    let (status, _, body) = call(
        &app,
        "/chat/completions",
        &session_request("deepseek/deepseek-chat", "retry-session"),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let (status, _, body) = call(
        &app,
        "/chat/completions",
        &session_request("deepseek/deepseek-chat", "retry-session"),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert_eq!((first.hits(), second.hits()), (1, 2));
}

// go: internal/handlers/chat/session_rotation_test.go::TestGetBestConnection_SessionAffinityCooldownFailover
#[tokio::test]
async fn a_cooling_affinity_fails_over_and_pins_the_new_account() {
    let first = spawn_mock(|_, _| Reply::ok("first")).await;
    let second = spawn_mock(|_, _| Reply::ok("second")).await;
    let f = fixture();
    f.upstream_conn("openai", "pool-c10-cooldown-a", 0, &first.url);
    f.upstream_conn("openai", "pool-c10-cooldown-b", 1, &second.url);
    f.raw_settings(r#"{"providerStrategies":{"openai":{"rotateStrategy":"round-robin"}}}"#);
    let app = f.app();
    let request = session_request("openai/gpt-4o", "pool-c10-cooldown-session");
    let (status, _, body) = call(&app, "/chat/completions", &request).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The served request clears its account's cooldown off the request path; let that land first.
    assert!(f.state.usage_writer.flush(std::time::Duration::from_secs(5)));
    f.exec(
        "UPDATE providerConnections SET data = ? WHERE id = ?",
        vec![serde_json::json!({"apiKey":"sk-cooldown","baseUrl":first.url,"allowPrivateNetworking":true,"rateLimitedUntil":common::iso_in(chrono::Duration::minutes(5))}).to_string(), "pool-c10-cooldown-a".into()],
    );
    for _ in 0..2 {
        let (status, _, body) = call(&app, "/chat/completions", &request).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    assert_eq!((first.hits(), second.hits()), (1, 2));
}

// go: internal/handlers/chat/session_rotation_test.go::TestGetBestConnection_StickyLimitHigherDistributesNewSessions
#[tokio::test]
async fn high_sticky_limit_still_distributes_new_sessions() {
    let accounts = [
        spawn_mock(|_, _| Reply::ok("one")).await,
        spawn_mock(|_, _| Reply::ok("two")).await,
        spawn_mock(|_, _| Reply::ok("three")).await,
    ];
    let f = fixture();
    for (index, account) in accounts.iter().enumerate() {
        f.upstream_conn("openai", &format!("pool-c10-sticky-{index}"), index as i64, &account.url);
    }
    f.raw_settings(r#"{"providerStrategies":{"openai":{"rotateStrategy":"sticky","stickyLimit":10}}}"#);
    let app = f.app();

    let mut served = Vec::new();
    for session in ["pool-c10-s1", "pool-c10-s2", "pool-c10-s3", "pool-c10-s1"] {
        let (status, _, body) = call(&app, "/chat/completions", &session_request("openai/gpt-4o", session)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let sent_for_session = accounts.iter().map(|account| {
            account.bodies.lock().last().is_some_and(|sent| {
                sent["metadata"]["session_id"] == session
            })
        }).collect::<Vec<_>>();
        let owner = sent_for_session.iter().position(|sent| *sent);
        assert_eq!(sent_for_session.iter().filter(|sent| **sent).count(), 1, "session must reach one account: {session}");
        served.push(owner);
    }
    assert_eq!(served, [Some(0), Some(1), Some(2), Some(0)]);
    assert_eq!(accounts.map(|account| account.hits()), [2, 1, 1]);
}

// go: internal/handlers/chat/session_rotation_test.go::TestGetBestConnection_NonSessionTrafficFallsThrough
#[tokio::test]
async fn requests_without_session_identity_keep_rotating_accounts() {
    let first = spawn_mock(|_, _| Reply::ok("first")).await;
    let second = spawn_mock(|_, _| Reply::ok("second")).await;
    let f = fixture();
    f.upstream_conn("openai", "p1-rotating-a", 0, &first.url);
    f.upstream_conn("openai", "p1-rotating-b", 1, &second.url);
    f.raw_settings(
        r#"{"providerStrategies":{"openai":{"rotateStrategy":"round-robin","stickyLimit":1}}}"#,
    );
    for _ in 0..4 {
        let (status, _, body) = call(
            &f.app(),
            "/chat/completions",
            &json!({"model":"openai/gpt-4o","messages":[{"role":"user","content":"hi"}]}),
        )
        .await;
        assert_eq!(status.as_u16(), 200, "{body}");
    }
    assert_eq!((first.hits(), second.hits()), (2, 2));
}

/// Further turns of a bound conversation do not touch the rotation, so new conversations keep
/// alternating between the accounts.
#[tokio::test]
async fn a_long_conversation_does_not_use_up_other_sessions_turns() {
    let a = spawn_mock(|_, _| Reply::ok("a")).await;
    let b = spawn_mock(|_, _| Reply::ok("b")).await;
    let f = fixture();
    f.raw_settings(r#"{"providerStrategies":{"openai":{"rotateStrategy":"round-robin"}}}"#);
    f.upstream_conn("openai", "conn-a", 1, &a.url);
    f.upstream_conn("openai", "conn-b", 2, &b.url);
    let app = f.app();
    let mut served = Vec::new();
    for session in ["long", "long", "long", "second", "long", "third", "fourth"] {
        let (status, _, body) =
            call(&app, "/chat/completions", &session_request("openai/gpt-4o", session)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        served.push((session, body.contains(r#""content":"a""#)));
    }
    let of = |name: &str| served.iter().filter(|(s, _)| *s == name).map(|(_, a)| *a).collect::<Vec<_>>();
    let long = of("long");
    assert!(long.iter().all(|account| *account == long[0]), "one account per conversation: {served:?}");
    assert_ne!(of("second")[0], long[0], "{served:?}");
    assert_eq!(of("third")[0], long[0], "{served:?}");
    assert_ne!(of("fourth")[0], long[0], "{served:?}");
}
