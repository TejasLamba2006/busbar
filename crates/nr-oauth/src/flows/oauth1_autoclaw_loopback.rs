use crate::flows::autoclaw_loopback::{AutoClawLoopback, test_server};
use std::{net::TcpListener, time::Duration};

fn free_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("reserve ephemeral port");
    listener.local_addr().expect("bound address").port()
}

async fn callback_status(addr: std::net::SocketAddr, state: &str) -> reqwest::StatusCode {
    reqwest::get(format!(
        "http://{addr}/auth/callback-zai?state={state}&code=code-{state}"
    ))
    .await
    .expect("callback reaches listener")
    .status()
}

async fn wait_down(server: &AutoClawLoopback) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if server.snapshot().0.is_none() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("loopback listener released");
}

// go: internal/handlers/oauth/autoclaw_loopback_test.go::TestAutoclawLoopbackServesConcurrentLogins
#[tokio::test]
async fn serves_concurrent_logins() {
    let server = test_server(free_port(), Duration::from_secs(60));
    server.start().await.expect("start first login");
    server.start().await.expect("start second login");
    let addr = server.snapshot().0.expect("loopback listener bound");
    assert_eq!(
        callback_status(addr, "login-a").await,
        reqwest::StatusCode::OK
    );
    assert!(server.take_callback("login-a"));
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        callback_status(addr, "login-b").await,
        reqwest::StatusCode::OK
    );
    assert!(server.take_callback("login-b"));
    wait_down(&server).await;
}

// go: internal/handlers/oauth/autoclaw_loopback_test.go::TestAutoclawLoopbackStopsWhenLastWaiterLeaves
#[tokio::test]
async fn stops_when_last_waiter_leaves() {
    let server = test_server(free_port(), Duration::from_secs(60));
    server.start().await.expect("start first login");
    server.start().await.expect("start second login");
    let addr = server.snapshot().0.expect("loopback listener bound");
    server.release();
    assert_eq!(
        server.snapshot().0,
        Some(addr),
        "listener stays for remaining login"
    );
    server.release();
    wait_down(&server).await;
    assert_eq!(server.snapshot().1, 0);
}

// go: internal/handlers/oauth/autoclaw_loopback_test.go::TestAutoclawLoopbackUnansweredCallbackReleasesPort
#[tokio::test]
async fn unanswered_callback_releases_port_and_retry_rebinds() {
    let server = test_server(free_port(), Duration::from_millis(100));
    server.start().await.expect("start login");
    let first = server.snapshot().0.expect("loopback listener bound");
    wait_down(&server).await;
    assert_eq!(server.snapshot().1, 0);
    server.start().await.expect("retry starts");
    assert_ne!(server.snapshot().0, None, "retry rebinds listener");
    server.stop();
    wait_down(&server).await;
    assert!(TcpListener::bind(first).is_ok());
}
