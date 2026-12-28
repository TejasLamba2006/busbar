use axum::{Router, routing::get};

use super::{Reach, SSRF_BLOCKED, assert_public_url, check_literal_host, client};
use crate::media::test_support::serve;

async fn upstream() -> std::net::SocketAddr {
    serve(Router::new().route("/", get(|| async { "ok" }))).await
}

// go: internal/handlers/media/media_transport_guard_test.go::TestMediaClient_DialGuardRefusesPrivateWhenNetworkingDisallowed
#[tokio::test]
async fn dial_guard_refuses_private_when_networking_disallowed() {
    let address = upstream().await;
    // A name that resolves to loopback never reaches the socket: the resolver
    // that vets the answer is the one the connection uses.
    let error = client(Reach::Public)
        .get(format!("http://localhost:{}/", address.port()))
        .send()
        .await
        .unwrap_err();
    assert!(format!("{error:?}").contains(SSRF_BLOCKED), "{error:?}");
    // Literal IPs skip DNS, so they are judged before the request.
    let literal = url::Url::parse(&format!("http://{address}/")).unwrap();
    assert_eq!(
        check_literal_host(&literal, Reach::Public),
        Err(SSRF_BLOCKED.into())
    );
}

// go: internal/handlers/media/media_transport_guard_test.go::TestMediaClient_DialGuardAllowsPrivateWhenNetworkingAllowed
#[tokio::test]
async fn dial_guard_allows_private_when_networking_allowed() {
    let address = upstream().await;
    let body = client(Reach::Private)
        .get(format!("http://localhost:{}/", address.port()))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(body, "ok");
    let literal = url::Url::parse(&format!("http://{address}/")).unwrap();
    assert!(check_literal_host(&literal, Reach::Private).is_ok());
}

#[tokio::test]
async fn loopback_reach_admits_loopback_only() {
    let address = upstream().await;
    let body = client(Reach::Loopback)
        .get(format!("http://localhost:{}/", address.port()))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(body, "ok");
    let lan = url::Url::parse("http://192.168.1.10/").unwrap();
    assert!(check_literal_host(&lan, Reach::Loopback).is_err());
}

#[tokio::test]
async fn public_url_assertion_refuses_internal_names_and_literals() {
    for blocked in [
        "http://localhost/",
        "http://printer.local/",
        "http://metadata.internal/",
        "http://169.254.169.254/latest",
        "http://[::1]/",
        "http://10.0.0.5:8080/",
        "http://100.100.100.200/",
    ] {
        assert!(assert_public_url(blocked).await.is_err(), "{blocked}");
    }
    assert!(assert_public_url("http://1.1.1.1/").await.is_ok());
}

#[tokio::test]
async fn redirect_hop_to_loopback_is_refused() {
    let target = upstream().await;
    let location = format!("http://127.0.0.1:{}/", target.port());
    let redirector = serve(Router::new().route(
        "/",
        get(move || {
            let location = location.clone();
            async move { (axum::http::StatusCode::FOUND, [("location", location)]) }
        }),
    ))
    .await;
    let error = client(Reach::Private)
        .get(format!("http://localhost:{}/", redirector.port()))
        .send()
        .await
        .unwrap_err();
    assert!(error.is_redirect(), "{error:?}");
}
