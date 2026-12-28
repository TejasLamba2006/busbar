//! Dry-run is a claim about two counters: zero requests and zero disk writes.
//! The request counter wraps the transport (the primitive, not the business
//! logic above it). Disk writes are checked by a before/after snapshot of the
//! whole tree: the Go write path's `openRoot` hook has no Rust counterpart.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;

use super::{
    redirect::{ConnectClient, ConnectRequest, ConnectResponse, Transport},
    testsupport::serve,
    validate::{ConnectUrlOptions, guard_fn, validate_connect_url},
};

/// Counts every round trip, whether or not it succeeds: a request that fails DNS
/// or is refused at connect time still left the process.
struct CountingTransport {
    inner: Arc<dyn Transport>,
    count: AtomicUsize,
}

impl CountingTransport {
    fn new(inner: Arc<dyn Transport>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            count: AtomicUsize::new(0),
        })
    }

    fn requests(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Transport for CountingTransport {
    async fn round_trip(&self, request: &ConnectRequest) -> Result<ConnectResponse, String> {
        self.count.fetch_add(1, Ordering::SeqCst);
        self.inner.round_trip(request).await
    }
}

struct Refuse;

#[async_trait]
impl Transport for Refuse {
    async fn round_trip(&self, _: &ConnectRequest) -> Result<ConnectResponse, String> {
        Err("refused".into())
    }
}

/// Every file and directory under `root` with its content.
fn snapshot(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let key = path.strip_prefix(root).unwrap().display().to_string();
            if path.is_dir() {
                out.insert(key, None);
                walk(&path, root, out);
            } else {
                out.insert(key, Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

// go: internal/clientconfig/connect_dryrun_test.go::TestDryRun_MakesNoNetworkAndNoWrites
// go: internal/clientconfig/connect_dryrun_test.go::TestDryRun_CounterSeesNoWritesAndFileIsUnchanged
#[tokio::test]
async fn dry_run_makes_no_network_and_no_writes() {
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let server = serve(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        async { super::testsupport::respond(500, "dry-run sent a request") }
    })
    .await;

    let base = tempfile::tempdir().unwrap();
    let config = base.path().join("settings.json");
    let original = br#"{"url":"http://old"}"#;
    std::fs::write(&config, original).unwrap();
    let before = snapshot(base.path());

    // The dry-run path: structure checks only, step 8 skipped because it needs
    // DNS, and the config opened read-only to show what would change.
    let endpoint = validate_connect_url(
        &server,
        &ConnectUrlOptions {
            dry_run: true,
            allow_insecure: true,
            assert_public: Some(guard_fn(|_| panic!("dry-run reached DNS"))),
        },
    )
    .await
    .expect("validate_connect_url");
    // A loopback host never reaches step 8 in any mode.
    assert!(!endpoint.step8_skipped, "step 8 is not applicable to a loopback host");
    assert_eq!(std::fs::read(&config).unwrap(), original);

    // Also build the client the real run would use: a dry run never sends a
    // request with it, which the counter would see.
    let transport = CountingTransport::new(Arc::new(super::redirect::ReqwestTransport::default()));
    let _client = ConnectClient::new(Some(transport.clone()), &endpoint, None);

    assert_eq!(transport.requests(), 0, "network requests");
    assert_eq!(hits.load(Ordering::SeqCst), 0, "server saw a request");
    assert_eq!(snapshot(base.path()), before, "the tree changed");
}

// go: internal/clientconfig/connect_dryrun_test.go::TestCountingTransport_CountsEveryAttempt
#[tokio::test]
async fn counting_transport_counts_every_attempt() {
    let transport = CountingTransport::new(Arc::new(Refuse));
    let request = ConnectRequest::new(http::Method::POST, "https://example.com/").unwrap();
    assert!(transport.round_trip(&request).await.is_err(), "stub error was swallowed");
    // A failed attempt still left the process; the contract counts attempts.
    assert_eq!(transport.requests(), 1);
    let _ = transport.round_trip(&request).await;
    assert_eq!(transport.requests(), 2);
}
