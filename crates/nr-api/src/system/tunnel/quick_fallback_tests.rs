//! Ports of `internal/tunnel/quick_fallback_test.go`.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{Router, http::StatusCode};

use super::manager::{Options, Service, ServiceConfig};
use super::net::Dns;
use super::test_support::{fake_host, fake_udp_resolver, health_router, serve};

fn service_with_dns(dir: &std::path::Path, dns: Dns, tunnel_url: &str) -> Arc<Service> {
    let mut config = ServiceConfig::new(dir, 20130);
    config.host = fake_host(dir, tunnel_url);
    config.dns = dns;
    config.health_timeout = Duration::from_secs(2);
    Service::new(config)
}

// go: internal/tunnel/quick_fallback_test.go::TestEnableQuickTunnelProbesTunnelURLWhenWorkerRegisterFails
#[tokio::test]
async fn enable_quick_tunnel_probes_tunnel_url_when_worker_register_fails() {
    let dir = tempfile::tempdir().unwrap();
    let nx = fake_udp_resolver(false).await;
    let worker = serve(Router::new().fallback(|| async {
        (StatusCode::BAD_GATEWAY, "worker unavailable")
    }))
    .await;
    let tunnel = serve(health_router()).await;
    let tunnel_url = format!("http://{tunnel}");

    let svc = service_with_dns(
        dir.path(),
        Dns {
            servers: vec![nx],
            os_fallback: false,
        },
        &tunnel_url,
    );
    svc.set_worker_url(&format!("http://{worker}"));

    let res = tokio::time::timeout(Duration::from_secs(10), svc.enable(Options::default()))
        .await
        .expect("enable hung")
        .expect("enable failed even though tunnelUrl answered healthy");
    assert_eq!(res.tunnel_url, tunnel_url);
    assert!(!res.already_running);
    svc.disable().await.unwrap();
}

// go: internal/tunnel/quick_fallback_test.go::TestTunnelHTTPClientsUsePublicDNSFallback
#[tokio::test]
async fn tunnel_http_clients_use_public_dns_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let dns = fake_udp_resolver(true).await;
    let register_hits = Arc::new(AtomicUsize::new(0));
    let hits = register_hits.clone();
    let addr = serve(
        health_router().route(
            "/api/tunnel/register",
            axum::routing::post(move || {
                let hits = hits.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                }
            }),
        ),
    )
    .await;
    let svc = service_with_dns(
        dir.path(),
        Dns {
            servers: vec![dns],
            os_fallback: false,
        },
        "",
    );

    // The `.invalid` name only resolves through the injected public resolver.
    let probe_target = format!("http://quick-dns-test.invalid:{}", addr.port());
    assert!(
        svc.prober.url_alive(&probe_target).await,
        "{probe_target} not reachable via the public DNS fallback"
    );

    svc.set_worker_url(&format!("http://worker-dns-test.invalid:{}", addr.port()));
    svc.register_url("abc123", "https://example.trycloudflare.com").await;
    assert_eq!(register_hits.load(Ordering::SeqCst), 1);
}
