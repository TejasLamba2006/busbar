//! Go `netlify_relay_test.go`: bundle shape, digest-deploy flow against a fake Netlify API, handler.

use std::{
    cell::RefCell,
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, Uri},
    routing::any,
};

use super::*;
use crate::media::test_support::{post, serve, state};

thread_local! {
    static FORCED: RefCell<Option<(String, u32)>> = const { RefCell::new(None) };
}

/// The plan the tests run under: fake API root and a collapsed poll wait.
pub(super) fn forced_plan() -> Option<Plan> {
    FORCED.with(|forced| {
        forced.borrow().as_ref().map(|(api, attempts)| Plan {
            api: api.clone(),
            interval: Duration::from_millis(1),
            attempts: *attempts,
        })
    })
}

/// Restores the production plan when dropped, so no test leaks the override.
struct Forced;

impl Drop for Forced {
    fn drop(&mut self) {
        FORCED.with(|forced| *forced.borrow_mut() = None);
    }
}

#[derive(Clone)]
struct Call {
    method: String,
    path: String,
    query: String,
    auth: String,
    agent: String,
    body: Vec<u8>,
}

type Route = Box<dyn Fn(&[u8]) -> (u16, Value) + Send + Sync>;

/// Stand-in for api.netlify.com: handlers register per "METHOD /path"; anything unmatched is
/// recorded and fails the test, because a silent miss would let the digest flow look like it worked.
#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<Call>>,
    routes: Mutex<HashMap<String, Route>>,
    unexpected: Mutex<Vec<String>>,
}

impl Fake {
    fn route(&self, key: &str, route: impl Fn(&[u8]) -> (u16, Value) + Send + Sync + 'static) {
        self.routes.lock().unwrap().insert(key.to_owned(), Box::new(route));
    }

    fn fixed(&self, key: &str, status: u16, value: Value) {
        self.route(key, move |_| (status, value.clone()));
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn assert_no_unexpected_calls(&self) {
        assert!(
            self.unexpected.lock().unwrap().is_empty(),
            "unexpected Netlify calls: {:?}",
            self.unexpected.lock().unwrap()
        );
    }
}

/// Starts the fake and points the deploy flow at it with `attempts` polls.
async fn use_fake(attempts: u32) -> (Arc<Fake>, Forced) {
    let fake = Arc::new(Fake::default());
    let shared = fake.clone();
    let app = Router::new().fallback(any(
        move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
            let fake = shared.clone();
            async move {
                let header = |name: &str| {
                    headers
                        .get(name)
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or_default()
                        .to_owned()
                };
                fake.calls.lock().unwrap().push(Call {
                    method: method.to_string(),
                    path: uri.path().to_owned(),
                    query: uri.query().unwrap_or_default().to_owned(),
                    auth: header("authorization"),
                    agent: header("user-agent"),
                    body: body.to_vec(),
                });
                let key = format!("{method} {}", uri.path());
                let routes = fake.routes.lock().unwrap();
                let Some(route) = routes.get(&key) else {
                    fake.unexpected.lock().unwrap().push(key);
                    return (StatusCode::INTERNAL_SERVER_ERROR, String::new());
                };
                let (status, value) = route(&body);
                (StatusCode::from_u16(status).unwrap(), value.to_string())
            }
        },
    ));
    let address = serve(app).await;
    FORCED.with(|forced| *forced.borrow_mut() = Some((format!("http://{address}/api/v1"), attempts)));
    (fake, Forced)
}

fn site_route(fake: &Fake, id: &str, url: &str) {
    fake.fixed("POST /api/v1/sites", 201, json!({"id": id, "ssl_url": url}));
}

fn deploy_route(fake: &Fake, site: &str, deploy: &str, required: &[String], functions: &[String]) {
    fake.fixed(
        &format!("POST /api/v1/sites/{site}/deploys"),
        200,
        json!({"id": deploy, "required": required, "required_functions": functions}),
    );
}

// go: internal/handlers/media/netlify_relay_test.go::TestNetlifyRelayBundleIsLambdaCompatibleCJS
#[test]
fn netlify_relay_bundle_is_lambda_compatible_cjs() {
    assert!(
        !FUNCTION.contains("export "),
        "ESM syntax makes a digest deploy fail with Runtime.UserCodeSyntaxError"
    );
    assert!(FUNCTION.contains("exports.handler"));
    for want in ["x-relay-target", "x-relay-path", "arrayBuffer", "isBase64Encoded"] {
        assert!(FUNCTION.contains(want), "relay bundle is missing {want:?}");
    }
}

// go: internal/handlers/media/netlify_relay_test.go::TestNetlifyRelayBundleRejectsMissingTargetHeader
#[test]
fn netlify_relay_bundle_rejects_missing_target_header() {
    assert!(FUNCTION.contains("statusCode: 400"));
    assert!(FUNCTION.contains("Missing x-relay-target header"));
}

fn u16_at(bytes: &[u8], at: usize) -> usize {
    usize::from(u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap()))
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

// go: internal/handlers/media/netlify_relay_test.go::TestBuildRelayFunctionZipIsAReadableZip
#[test]
fn build_relay_function_zip_is_a_readable_zip() {
    let (zip, sha) = relay_zip();
    assert_eq!(sha, format!("{:x}", Sha256::digest(&zip)));
    assert_eq!(sha.len(), 64);

    // End of central directory: exactly one entry, central directory right before it.
    let end = zip.len() - 22;
    assert_eq!(u32_at(&zip, end), 0x0605_4b50, "end-of-central-directory signature");
    assert_eq!(u16_at(&zip, end + 10), 1, "bundle must hold exactly relay.js");
    let central = u32_at(&zip, end + 16) as usize;
    assert_eq!(u32_at(&zip, central), 0x0201_4b50, "central directory signature");
    let central_name = &zip[central + 46..central + 46 + u16_at(&zip, central + 28)];
    assert_eq!(central_name, b"relay.js");
    assert_eq!(u32_at(&zip, central + 42), 0, "local header offset");

    // The one local entry: stored, named relay.js, carrying the exact bundle bytes.
    assert_eq!(u32_at(&zip, 0), 0x0403_4b50, "local header signature");
    assert_eq!(u16_at(&zip, 8), 0, "entry must be stored");
    let name_len = u16_at(&zip, 26);
    assert_eq!(&zip[30..30 + name_len], b"relay.js");
    let size = u32_at(&zip, 22) as usize;
    let data = &zip[30 + name_len..30 + name_len + size];
    assert_eq!(data, FUNCTION.as_bytes(), "extracted bundle differs from the deployed code");
    let mut crc = flate2::Crc::new();
    crc.update(data);
    assert_eq!(u32_at(&zip, 14), crc.sum(), "entry crc");
    assert_eq!(u32_at(&zip, central + 16), crc.sum(), "central directory crc");
}

// go: internal/handlers/media/netlify_relay_test.go::TestBuildIndexFileDigest
#[test]
fn build_index_file_digest() {
    let (content, sha) = index_file();
    assert_eq!(sha.len(), 40);
    assert!(String::from_utf8_lossy(content).contains("/.netlify/functions/relay"));
}

// go: internal/handlers/media/netlify_relay_test.go::TestBuildRelayURL
#[test]
fn build_relay_url() {
    for (name, site, want) in [
        ("appends the function path", "https://relay-x.netlify.app", "https://relay-x.netlify.app/.netlify/functions/relay"),
        ("trims a trailing slash", "https://relay-x.netlify.app/", "https://relay-x.netlify.app/.netlify/functions/relay"),
        ("empty site url yields just the path", "", "/.netlify/functions/relay"),
    ] {
        assert_eq!(relay_url(site), want, "{name}");
    }
}

// go: internal/handlers/media/netlify_relay_test.go::TestSanitizeNetlifySiteName
#[test]
fn sanitize_netlify_site_name() {
    for (name, input, want) in [
        ("lowercases and strips illegal characters", "Netlify-Relay!!", "netlify-relay"),
        ("collapses hyphen runs", "a---b", "a-b"),
        ("trims leading and trailing hyphens", "--x--", "x"),
        ("keeps digits", "relay-2024", "relay-2024"),
        ("spaces become hyphens", "my relay", "my-relay"),
    ] {
        assert_eq!(site_name(input), want, "{name}");
    }
}

// go: internal/handlers/media/netlify_relay_test.go::TestSanitizeNetlifySiteNameFallsBackToRandom
#[test]
fn sanitize_netlify_site_name_falls_back_to_random() {
    for input in ["", "   ", "!!!"] {
        let got = site_name(input);
        assert!(got.starts_with("relay-") && got.len() > "relay-".len(), "{input:?} -> {got:?}");
    }
}

fn sequence(fake: &Fake) -> Vec<String> {
    fake.calls()
        .iter()
        .map(|call| {
            let query = if call.query.is_empty() { String::new() } else { format!("?{}", call.query) };
            format!("{} {}{query}", call.method, call.path.trim_start_matches("/api/v1"))
        })
        .collect()
}

// go: internal/handlers/media/netlify_relay_test.go::TestNetlifyDeployRelayRoundTrip
#[tokio::test]
async fn netlify_deploy_relay_round_trip() {
    let (fake, _forced) = use_fake(5).await;
    let (_dir, state) = state();
    let (_, relay_sha) = relay_zip();
    let (_, index_sha) = index_file();

    site_route(&fake, "site_1", "https://relay-x.netlify.app");
    deploy_route(&fake, "site_1", "deploy_1", std::slice::from_ref(&index_sha), std::slice::from_ref(&relay_sha));
    fake.fixed("PUT /api/v1/deploys/deploy_1/files/index.html", 200, json!({}));
    fake.fixed("PUT /api/v1/deploys/deploy_1/functions/relay", 200, json!({}));
    fake.fixed("GET /api/v1/deploys/deploy_1", 200, json!({"id": "deploy_1", "state": "ready"}));

    let got = do_deploy(&state, "nfp_test", "netlify-relay").await.unwrap();
    assert_eq!(got, "https://relay-x.netlify.app/.netlify/functions/relay");
    fake.assert_no_unexpected_calls();

    assert_eq!(
        sequence(&fake),
        [
            "POST /sites",
            "POST /sites/site_1/deploys",
            "PUT /deploys/deploy_1/files/index.html",
            "PUT /deploys/deploy_1/functions/relay?runtime=js",
            "GET /deploys/deploy_1",
        ]
    );
    let calls = fake.calls();
    let site: Value = serde_json::from_slice(&calls[0].body).unwrap();
    assert_eq!(site["name"], "netlify-relay", "site name must be the sanitised name");
    let announced: Value = serde_json::from_slice(&calls[1].body).unwrap();
    assert_eq!(announced["files"]["/index.html"], index_sha.as_str());
    assert_eq!(announced["functions"]["relay"], relay_sha.as_str());
    assert_eq!(calls[2].body, INDEX.as_bytes(), "uploaded index.html differs from the digested bytes");
    assert!(!calls[3].body.is_empty(), "relay function uploaded empty");
    for call in &calls {
        assert_eq!(call.auth, "Bearer nfp_test", "{} {}", call.method, call.path);
        assert_eq!(call.agent, "9Router", "{} {}", call.method, call.path);
    }
}

// go: internal/handlers/media/netlify_relay_test.go::TestNetlifyDeployRelaySkipsAssetsNetlifyAlreadyHas
#[tokio::test]
async fn netlify_deploy_relay_skips_assets_netlify_already_has() {
    let (fake, _forced) = use_fake(5).await;
    let (_dir, state) = state();
    site_route(&fake, "s1", "https://a.netlify.app");
    deploy_route(&fake, "s1", "d1", &[], &[]);
    fake.fixed("GET /api/v1/deploys/d1", 200, json!({"state": "ready"}));

    do_deploy(&state, "nfp_test", "a").await.unwrap();
    fake.assert_no_unexpected_calls();
    for call in fake.calls() {
        assert_ne!(call.method, "PUT", "uploaded {} though Netlify required nothing", call.path);
    }
}

// go: internal/handlers/media/netlify_relay_test.go::TestNetlifyDeployRelayPollsUntilReady
#[tokio::test]
async fn netlify_deploy_relay_polls_until_ready() {
    let (fake, _forced) = use_fake(5).await;
    let (_dir, state) = state();
    site_route(&fake, "s1", "https://a.netlify.app");
    deploy_route(&fake, "s1", "d1", &[], &[]);
    let polls = Arc::new(AtomicUsize::new(0));
    let counter = polls.clone();
    fake.route("GET /api/v1/deploys/d1", move |_| {
        if counter.fetch_add(1, Ordering::SeqCst) + 1 < 3 {
            (200, json!({"state": "building"}))
        } else {
            (200, json!({"state": "ready"}))
        }
    });

    do_deploy(&state, "nfp_test", "a").await.unwrap();
    assert!(polls.load(Ordering::SeqCst) >= 3, "polled {} times", polls.load(Ordering::SeqCst));
}

// go: internal/handlers/media/netlify_relay_test.go::TestNetlifyDeployRelaySurfacesFailedDeploy
#[tokio::test]
async fn netlify_deploy_relay_surfaces_failed_deploy() {
    let (fake, _forced) = use_fake(5).await;
    let (_dir, state) = state();
    site_route(&fake, "s1", "https://a.netlify.app");
    deploy_route(&fake, "s1", "d1", &[], &[]);
    fake.fixed(
        "GET /api/v1/deploys/d1",
        200,
        json!({"state": "error", "error_message": "Function build failed"}),
    );

    let error = do_deploy(&state, "nfp_test", "a").await.expect_err("a deploy in state error must fail");
    assert_eq!(error.message(), "Function build failed");
}

// go: internal/handlers/media/netlify_relay_test.go::TestNetlifyDeployRelayTimesOut
#[tokio::test]
async fn netlify_deploy_relay_times_out() {
    let (fake, _forced) = use_fake(2).await;
    let (_dir, state) = state();
    site_route(&fake, "s1", "https://a.netlify.app");
    deploy_route(&fake, "s1", "d1", &[], &[]);
    fake.fixed("GET /api/v1/deploys/d1", 200, json!({"state": "uploading"}));

    let error = do_deploy(&state, "nfp_test", "a").await.expect_err("a stuck deploy must time out");
    assert!(error.message().contains("timed out"), "{error:?}");
    let polls = fake.calls().iter().filter(|call| call.method == "GET").count();
    assert_eq!(polls, 2);
}

// go: internal/handlers/media/netlify_relay_test.go::TestNetlifyDeployRelayMapsTakenSiteName
#[tokio::test]
async fn netlify_deploy_relay_maps_taken_site_name() {
    let (fake, _forced) = use_fake(5).await;
    let (_dir, state) = state();
    fake.fixed("POST /api/v1/sites", 422, json!({"message": "name taken"}));

    let error = do_deploy(&state, "nfp_test", "taken").await.unwrap_err();
    assert!(matches!(error, NetlifyError::Api(StatusCode::CONFLICT, _)), "{error:?}");
    assert!(error.message().contains("name taken"), "{error:?}");
    assert!(error.message().contains("different name"), "{error:?}");
}

// go: internal/handlers/media/netlify_relay_test.go::TestNetlifyDeployRelayPropagatesUpstreamStatusAndMessage
#[tokio::test]
async fn netlify_deploy_relay_propagates_upstream_status_and_message() {
    let (fake, _forced) = use_fake(5).await;
    let (_dir, state) = state();
    fake.fixed("POST /api/v1/sites", 401, json!({"message": "Access Denied"}));

    let error = do_deploy(&state, "nfp_test", "taken").await.unwrap_err();
    assert!(
        matches!(&error, NetlifyError::Api(StatusCode::UNAUTHORIZED, message) if message == "Access Denied"),
        "{error:?}"
    );
}

// go: internal/handlers/media/netlify_relay_test.go::TestNetlifyDeployRelayReportsMissingSiteURL
#[tokio::test]
async fn netlify_deploy_relay_reports_missing_site_url() {
    let (fake, _forced) = use_fake(5).await;
    let (_dir, state) = state();
    fake.fixed("POST /api/v1/sites", 201, json!({"id": "s1"}));

    let error = do_deploy(&state, "nfp_test", "a").await.unwrap_err();
    assert!(matches!(error, NetlifyError::Api(StatusCode::BAD_GATEWAY, _)), "{error:?}");
}

// go: internal/handlers/media/netlify_relay_test.go::TestNetlifyDeployRelaySurfacesUploadFailure
#[tokio::test]
async fn netlify_deploy_relay_surfaces_upload_failure() {
    let (fake, _forced) = use_fake(5).await;
    let (_dir, state) = state();
    let (_, relay_sha) = relay_zip();
    site_route(&fake, "s1", "https://a.netlify.app");
    deploy_route(&fake, "s1", "d1", &[], &[relay_sha]);
    fake.fixed(
        "PUT /api/v1/deploys/d1/functions/relay",
        400,
        json!({"message": "Function zip is invalid"}),
    );

    let error = do_deploy(&state, "nfp_test", "a").await.unwrap_err();
    assert!(
        matches!(&error, NetlifyError::Api(StatusCode::BAD_REQUEST, message) if message == "Function zip is invalid"),
        "{error:?}"
    );
}

async fn post_deploy(state: &ApiState, body: &str) -> (StatusCode, String) {
    let (status, _, bytes) = post(
        routes(),
        state,
        "/api/proxy-pools/netlify-deploy",
        "application/json",
        body.as_bytes().to_vec(),
        &[],
    )
    .await;
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

// go: internal/handlers/media/netlify_relay_test.go::TestHandleNetlifyDeployRequiresToken
#[tokio::test]
async fn handle_netlify_deploy_requires_token() {
    let (fake, _forced) = use_fake(5).await;
    let (_dir, state) = state();

    let (status, body) = post_deploy(&state, r#"{"projectName":"x"}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("token"), "{body}");
    assert!(fake.calls().is_empty(), "a missing token must be rejected before any Netlify call");
}

// go: internal/handlers/media/netlify_relay_test.go::TestHandleNetlifyDeployCreatesPool
#[tokio::test]
async fn handle_netlify_deploy_creates_pool() {
    let (fake, _forced) = use_fake(5).await;
    let (_dir, state) = state();
    let (_, relay_sha) = relay_zip();
    let (_, index_sha) = index_file();
    site_route(&fake, "site_1", "https://relay-x.netlify.app/");
    deploy_route(&fake, "site_1", "deploy_1", &[index_sha], &[relay_sha]);
    fake.fixed("PUT /api/v1/deploys/deploy_1/files/index.html", 200, json!({}));
    fake.fixed("PUT /api/v1/deploys/deploy_1/functions/relay", 200, json!({}));
    fake.fixed("GET /api/v1/deploys/deploy_1", 200, json!({"state": "ready"}));

    let (status, body) = post_deploy(&state, r#"{"netlifyToken":"nfp_test","projectName":"Netlify-Relay!!"}"#).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    fake.assert_no_unexpected_calls();
    let created: Value = serde_json::from_str(&body).unwrap();
    let deploy_url = created["deployUrl"].as_str().unwrap();
    assert_eq!(deploy_url, "https://relay-x.netlify.app/.netlify/functions/relay");
    let site: Value = serde_json::from_slice(&fake.calls()[0].body).unwrap();
    assert_eq!(site["name"], "netlify-relay");

    let pools = state.repo.list_proxy_pools().unwrap();
    assert_eq!(pools.len(), 1, "exactly the one the deploy created");
    let pool = state.repo.get_proxy_pool(&pools[0].id).unwrap().unwrap();
    assert_eq!(pool.r#type, "netlify");
    assert_eq!(pool.next_url(), deploy_url);
    assert!(pool.is_edge_relay(), "a netlify pool must be an edge relay");
    assert!(pool.is_active, "the deploy must hand back an active pool");
    assert_eq!(pool.name, "netlify-relay");
}

// go: internal/handlers/media/netlify_relay_test.go::TestHandleNetlifyDeployMapsAPIFailure
#[tokio::test]
async fn handle_netlify_deploy_maps_api_failure() {
    let (fake, _forced) = use_fake(5).await;
    let (_dir, state) = state();
    fake.fixed("POST /api/v1/sites", 422, json!({"message": "name taken"}));

    let (status, body) = post_deploy(&state, r#"{"netlifyToken":"nfp_test","projectName":"taken"}"#).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("different name"), "{body}");
}

// go: internal/handlers/media/netlify_relay_test.go::TestHandleNetlifyDeployRejectsBadJSON
#[tokio::test]
async fn handle_netlify_deploy_rejects_bad_json() {
    let (_dir, state) = state();
    let (status, body) = post_deploy(&state, "{not json").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

// go: internal/handlers/media/netlify_relay_test.go::TestNetlifyErrorStatusFallsBackToGatewayFault
#[test]
fn netlify_error_status_falls_back_to_gateway_fault() {
    let transport = NetlifyError::Failed("dial tcp: refused".into());
    assert_eq!(transport.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let api = NetlifyError::Api(StatusCode::CONFLICT, "taken".into());
    assert_eq!(api.status(), StatusCode::CONFLICT);
    assert_eq!(api.message(), "taken");
}
