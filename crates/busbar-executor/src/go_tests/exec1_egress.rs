//! Ports of the Go egress tests: retry policy, dead keep-alive sockets, strict proxy, TLS fallback,
//! response-header bounds and proxy scheme handling (`internal/proxy/*_test.go`).

use std::{
    error::Error as StdError,
    fmt,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use super::support::{
    Mock, Reply, blackhole_edge, mock, mock_fixed, raw_server, read_http_request, tls_server,
};
use crate::{
    pool::{ClientSpec, HttpPool},
    proxy::{Egress, STRICT_PROXY_REQUIRED, insecure_tls_requested, is_dead_keepalive_socket},
    retry::{
        RetryPolicyOverride, resolve_retry_policy, retry_wait, transient_policy, with_retry_policy,
        with_seat_budget,
    },
};

fn no_env(_: &str) -> Option<String> {
    None
}

fn post(url: &str, body: &'static str) -> reqwest::Request {
    reqwest::Client::new()
        .post(url)
        .header("content-type", "application/json")
        .body(body)
        .build()
        .expect("request")
}

fn egress<'a>(pool: &'a HttpPool, proxy: Option<&'a str>, url: &'a str) -> Egress<'a> {
    let mut egress = Egress::new(pool, proxy, "rustls", url, true);
    egress.env = &no_env;
    egress
}

async fn status_of(url: &str, retry: Option<RetryPolicyOverride>) -> u16 {
    let (pool, request) = (HttpPool::new(), post(url, r#"{"model":"x"}"#));
    let egress = egress(&pool, None, url);
    let send = egress.do_request(request);
    let response = match retry {
        Some(policy) => with_retry_policy(policy, send).await,
        None => send.await,
    };
    response.expect("an answer").status().as_u16()
}

/// Waits are shortened to a millisecond; the attempt counts stay the built-in ones.
const FAST: RetryPolicyOverride = RetryPolicyOverride {
    attempts: 0,
    delay: Duration::from_millis(1),
    backoff: 0.0,
    jitter: 0.0,
};

fn counting(status: u16, body: &'static str) -> impl Fn(usize, &super::support::Recorded) -> Reply {
    move |_, _| Reply::new(status, body).header("content-type", "application/json")
}

// ---- retry.go ----

// go: internal/proxy/retry_test.go::TestTransientRetryPolicy_MatchesUpstreamDefaults
#[test]
fn transient_retry_policy_matches_upstream_defaults() {
    for (status, attempts, seconds) in [(502, 3, 3), (503, 3, 2), (504, 2, 3)] {
        let policy = transient_policy(status)
            .unwrap_or_else(|| panic!("status {status} must have a retry policy"));
        assert_eq!(
            (policy.attempts, policy.delay),
            (attempts, Duration::from_secs(seconds)),
            "status {status}"
        );
    }
    assert!(
        transient_policy(429).is_none(),
        "429 belongs to the account fallback path"
    );
    assert!(transient_policy(400).is_none(), "400 must not be retried");
}

// go: internal/proxy/retry_test.go::TestDoRequest_RetriesTransientUpstreamUntilServed
#[tokio::test]
async fn do_request_retries_transient_upstream_until_served() {
    let upstream = mock(|n, _| {
        if n <= 3 {
            Reply::new(503, r#"{"error":{"code":"service_overloaded","message":"The backend is temporarily overloaded. Please retry."}}"#)
                .header("content-type", "application/json")
        } else {
            Reply::new(200, "data: {\"ok\":true}\n\n").header("content-type", "text/event-stream")
        }
    })
    .await;
    assert_eq!(status_of(&upstream.url, Some(FAST)).await, 200);
    assert_eq!(upstream.hits(), 4, "3 failing + 1 served");
}

// go: internal/proxy/retry_test.go::TestDoRequest_ReportsRealStatusWhenRetriesExhausted
#[tokio::test]
async fn do_request_reports_real_status_when_retries_exhausted() {
    let upstream = mock(counting(
        503,
        r#"{"error":{"code":"service_overloaded","message":"still overloaded"}}"#,
    ))
    .await;
    let (pool, url) = (HttpPool::new(), upstream.url.clone());
    let response = with_retry_policy(
        FAST,
        egress(&pool, None, &url).do_request(post(&url, r#"{"model":"m"}"#)),
    )
    .await
    .expect("the last answer");
    assert_eq!(
        response.status().as_u16(),
        503,
        "the real status must survive for failover"
    );
    assert!(response.text().await.unwrap().contains("still overloaded"));
    assert_eq!(upstream.hits(), 4, "4 attempts before giving up");
}

// go: internal/proxy/retry_test.go::TestDoRequest_DoesNotRetryClientErrors
#[tokio::test]
async fn do_request_does_not_retry_client_errors() {
    for status in [400, 401, 403, 404, 429] {
        let upstream = mock(counting(status, r#"{"error":{"message":"nope"}}"#)).await;
        assert_eq!(
            status_of(&upstream.url, None).await,
            status,
            "reported verbatim"
        );
        assert_eq!(upstream.hits(), 1, "status {status} must not be retried");
    }
}

// go: internal/proxy/retry_test.go::TestDoRequest_RetryStopsWhenStatusStopsBeingTransient
#[tokio::test]
async fn do_request_retry_stops_when_status_stops_being_transient() {
    let upstream = mock(|n, _| {
        if n == 1 {
            Reply::new(503, "")
        } else {
            Reply::new(400, r#"{"error":{"message":"model not supported"}}"#)
        }
    })
    .await;
    assert_eq!(
        status_of(&upstream.url, Some(FAST)).await,
        400,
        "the final answer wins"
    );
    assert_eq!(upstream.hits(), 2);
}

// go: internal/proxy/retry_test.go::TestDoRequest_AbandonsRetryWhenClientIsGone
#[tokio::test]
async fn do_request_abandons_retry_when_client_is_gone() {
    let upstream = mock(counting(503, r#"{"error":{"code":"service_overloaded"}}"#)).await;
    let (pool, url) = (HttpPool::new(), upstream.url.clone());
    let egress = egress(&pool, None, &url);

    // The client hung up before the request went out: nothing reaches the upstream.
    let started = Instant::now();
    tokio::select! {
        biased;
        () = async {} => {}
        _ = egress.do_request(post(&url, r#"{"model":"x"}"#)) => panic!("an abandoned request must not be sent"),
    }
    assert_eq!(upstream.hits(), 0);

    // The client hung up mid-backoff (the built-in wait is seconds): the wait is cut short.
    let outcome = tokio::time::timeout(
        Duration::from_millis(300),
        egress.do_request(post(&url, r#"{"model":"x"}"#)),
    )
    .await;
    assert!(
        outcome.is_err(),
        "the backoff must still be pending when the client leaves"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "waited {:?} for a backoff nobody can use",
        started.elapsed()
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        upstream.hits(),
        1,
        "the abandoned retry must not hit the upstream again"
    );
}

// ---- retry_policy.go ----

// go: internal/proxy/retry_policy_test.go::TestRetryPolicyOverride_ConfiguresAttemptsAndDelay
#[tokio::test]
async fn retry_policy_override_configures_attempts_and_delay() {
    let upstream = mock(counting(503, r#"{"error":{"message":"still overloaded"}}"#)).await;
    let policy = RetryPolicyOverride {
        attempts: 1,
        delay: Duration::from_millis(5),
        ..Default::default()
    };
    assert_eq!(status_of(&upstream.url, Some(policy)).await, 503);
    assert_eq!(upstream.hits(), 2, "attempts=1 gives 1 initial + 1 retry");
}

// go: internal/proxy/retry_policy_test.go::TestRetryPolicyOverride_ZeroFieldsKeepDefaults
#[test]
fn retry_policy_override_zero_fields_keep_defaults() {
    assert_eq!(
        resolve_retry_policy(),
        RetryPolicyOverride::default(),
        "no policy in scope resolves to the zero override"
    );
    let built_in = transient_policy(503).expect("503 policy").delay;
    assert_eq!(
        retry_wait(built_in, 1, &RetryPolicyOverride::default()),
        built_in
    );
}

// go: internal/proxy/retry_policy_test.go::TestRetryWait_BackoffScalesPerAttempt
#[test]
fn retry_wait_backoff_scales_per_attempt() {
    let base = Duration::from_millis(100);
    for (name, attempt, backoff, want) in [
        ("first attempt unscaled", 1, 2.0, base),
        ("second attempt doubles", 2, 2.0, 2 * base),
        ("third attempt quadruples", 3, 2.0, 4 * base),
        ("backoff 1 is fixed", 3, 1.0, base),
        ("unset backoff is fixed", 3, 0.0, base),
    ] {
        let policy = RetryPolicyOverride {
            backoff,
            ..Default::default()
        };
        assert_eq!(retry_wait(base, attempt, &policy), want, "{name}");
    }
}

// go: internal/proxy/retry_policy_test.go::TestRetryWait_JitterStaysInBounds
#[test]
fn retry_wait_jitter_stays_in_bounds() {
    let base = Duration::from_secs(1);
    assert_eq!(
        retry_wait(base, 1, &RetryPolicyOverride::default()),
        base,
        "zero jitter keeps the wait exact"
    );

    let policy = RetryPolicyOverride {
        jitter: 0.5,
        ..Default::default()
    };
    let waits: Vec<Duration> = (0..200).map(|_| retry_wait(base, 1, &policy)).collect();
    let (lo, hi) = (waits.iter().min().unwrap(), waits.iter().max().unwrap());
    assert!(
        *lo >= Duration::from_millis(500) && *hi <= Duration::from_millis(1500),
        "jitter 0.5 waits left [{lo:?}, {hi:?}]"
    );
    assert!(lo != hi, "jitter must actually spread the waits");

    let wide = RetryPolicyOverride {
        jitter: 1.5,
        ..Default::default()
    };
    for _ in 0..100 {
        assert!(
            retry_wait(base, 1, &wide) <= 2 * base,
            "jitter 1.5 is clamped to [0, 2s]"
        );
    }
}

// go: internal/proxy/retry_policy_test.go::TestRetryPolicyOverride_NeverRetries429
#[tokio::test]
async fn retry_policy_override_never_retries_429() {
    let upstream = mock(counting(429, r#"{"error":{"message":"rate limited"}}"#)).await;
    let policy = RetryPolicyOverride {
        attempts: 5,
        delay: Duration::from_millis(1),
        ..Default::default()
    };
    assert_eq!(status_of(&upstream.url, Some(policy)).await, 429);
    assert_eq!(upstream.hits(), 1, "429 must never be retried here");
}

// go: internal/proxy/retry_policy_test.go::TestRetryPolicyOverride_SeatBudgetStillBounds
#[tokio::test]
async fn retry_policy_override_seat_budget_still_bounds() {
    let upstream = mock(counting(503, r#"{"error":{"message":"still overloaded"}}"#)).await;
    let policy = RetryPolicyOverride {
        attempts: 5,
        delay: Duration::from_millis(50),
        ..Default::default()
    };
    let url = upstream.url.clone();
    let status = with_seat_budget(40, status_of(&url, Some(policy))).await;
    assert_eq!(status, 503);
    assert_eq!(
        upstream.hits(),
        1,
        "a 50ms wait must skip the retry under a 40ms budget"
    );
}

// ---- dead_socket_retry.go ----

// go: internal/proxy/dead_socket_retry_test.go::TestDoRequest_RetriesDeadKeepAliveSocket
#[tokio::test]
async fn do_request_retries_dead_keepalive_socket() {
    let (edge, served) = blackhole_edge(1).await;
    assert_eq!(
        status_of(&edge.url, None).await,
        200,
        "the fresh socket answers"
    );
    assert_eq!(served.load(Ordering::SeqCst), 2, "1 dropped + 1 served");
}

#[derive(Debug)]
struct Wrapped(&'static str, Box<dyn StdError + Send + Sync>);

impl fmt::Display for Wrapped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.0, self.1)
    }
}

impl StdError for Wrapped {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&*self.1)
    }
}

// go: internal/proxy/dead_socket_retry_test.go::TestIsDeadKeepAliveSocket
#[test]
fn is_dead_keepalive_socket_classification() {
    use std::io::{Error, ErrorKind};
    let wrapped = |prefix, kind| Wrapped(prefix, Box::new(Error::new(kind, "os error")));
    let in_hand = true;
    for (name, error, response_in_hand, want) in [
        (
            "server closed idle connection",
            Box::new(Error::other(
                r#"Post "https://x": http: server closed idle connection"#,
            )) as Box<dyn StdError>,
            false,
            true,
        ),
        (
            "wrapped EOF",
            Box::new(wrapped(r#"Post "https://x""#, ErrorKind::UnexpectedEof)),
            false,
            true,
        ),
        (
            "broken pipe errno",
            Box::new(wrapped(
                "write tcp 1.2.3.4:5->6.7.8.9:443",
                ErrorKind::BrokenPipe,
            )),
            false,
            true,
        ),
        (
            "connection reset by peer errno",
            Box::new(wrapped(
                "read tcp 1.2.3.4:5->6.7.8.9:443",
                ErrorKind::ConnectionReset,
            )),
            false,
            true,
        ),
        (
            "response in hand is not retried",
            Box::new(wrapped(r#"Post "https://x""#, ErrorKind::UnexpectedEof)),
            in_hand,
            false,
        ),
        (
            "dial failure is not a dead socket",
            Box::new(Error::other("dial tcp: no route to host")),
            false,
            false,
        ),
        (
            "timeout is not a dead socket",
            Box::new(Error::new(ErrorKind::TimedOut, "deadline has elapsed")),
            false,
            false,
        ),
        (
            "unrelated broken pipe text is not a dead socket",
            Box::new(Error::other("broken pipe in unrelated context")),
            false,
            false,
        ),
    ] {
        assert_eq!(
            is_dead_keepalive_socket(error.as_ref(), response_in_hand),
            want,
            "{name}: {error}"
        );
    }
}

// go: internal/proxy/dead_socket_retry_test.go::TestSend_RetriesDeadKeepAliveSocketOnlyOnce
#[tokio::test]
async fn send_retries_dead_keepalive_socket_only_once() {
    let (edge, served) = blackhole_edge(2).await;
    let (pool, url) = (HttpPool::new(), edge.url.clone());
    let error = egress(&pool, None, &url)
        .do_request_once(post(&url, r#"{"model":"x"}"#))
        .await
        .expect_err("the retry also lands on a dead socket");
    assert!(
        error
            .to_string()
            .starts_with("transport error: upstream request:")
            || error.to_string().contains("upstream request:"),
        "{error}"
    );
    assert_eq!(served.load(Ordering::SeqCst), 2, "exactly 1 + 1 retry");
}

// go: internal/proxy/dead_socket_retry_test.go::TestSend_DoesNotRetryWithoutReplayableBody
#[tokio::test]
async fn send_does_not_retry_without_replayable_body() {
    let (edge, served) = blackhole_edge(usize::MAX).await;
    let (pool, url) = (HttpPool::new(), edge.url.clone());
    let body = reqwest::Body::wrap_stream(futures::stream::once(async {
        Ok::<_, std::io::Error>(bytes::Bytes::from_static(br#"{"model":"x"}"#))
    }));
    let request = reqwest::Client::new()
        .post(&url)
        .body(body)
        .build()
        .expect("request");
    assert!(
        request.try_clone().is_none(),
        "a streamed body cannot be replayed"
    );
    egress(&pool, None, &url)
        .do_request_once(request)
        .await
        .expect_err("the socket failure must surface");
    assert_eq!(
        served.load(Ordering::SeqCst),
        1,
        "exactly one attempt without a replayable body"
    );
}

// ---- proxy_egress.go / proxy_strict.go ----

fn dead_proxy_reply() -> Reply {
    Reply::new(403, "proxy refuses to tunnel\n").header("content-type", "text/plain; charset=utf-8")
}

async fn closed_port() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("reserve a port");
    format!("http://{}", listener.local_addr().expect("address"))
}

// go: internal/proxy/proxy_egress_test.go::TestDoRequest_AssignedProxyFailureDoesNotFallBackToDirect
#[tokio::test]
async fn assigned_proxy_failure_does_not_fall_back_to_direct() {
    let upstream = mock_fixed(200, r#"{"ok":true}"#).await;
    let pool = HttpPool::new();
    let error = egress(&pool, Some("http://127.0.0.1:1"), &upstream.url)
        .do_request(post(&upstream.url, r#"{"model":"x"}"#))
        .await
        .expect_err("an unreachable assigned proxy fails the request");
    assert!(
        error.to_string().contains("refusing to route direct"),
        "the error must name the egress decision, got {error}"
    );
    assert_eq!(
        upstream.hits(),
        0,
        "the request reached the upstream from the real IP despite an assigned proxy"
    );
}

// go: internal/proxy/proxy_egress_test.go::TestDoRequest_AmbientProxyStillFallsBackToDirect
#[tokio::test]
async fn ambient_proxy_still_falls_back_to_direct() {
    let upstream = mock_fixed(200, r#"{"ok":true}"#).await;
    let pool = HttpPool::new();
    let ambient = |name: &str| (name == "HTTP_PROXY").then(|| "http://127.0.0.1:1".to_owned());
    let mut egress = egress(&pool, None, &upstream.url);
    egress.env = &ambient;
    let response = egress
        .do_request(post(&upstream.url, r#"{"model":"x"}"#))
        .await
        .expect("an ambient proxy must not block the direct path");
    assert_eq!(response.status().as_u16(), 200);
    assert!(
        upstream.hits() > 0,
        "the direct fallback did not reach the upstream"
    );
}

// go: internal/proxy/proxy_strict_test.go::TestDoRequestStrictProxyNeverReplaysDirect
#[tokio::test]
async fn strict_proxy_never_replays_direct() {
    // "strict connection" sets the flag; "strict pool client" is an assigned proxy alone.
    for (name, strict) in [
        ("strict connection refuses the direct replay", true),
        ("assigned pool refuses without the strict flag", false),
    ] {
        let upstream = mock_fixed(200, "").await;
        let proxy = mock(|_, _| dead_proxy_reply()).await;
        let pool = HttpPool::new();
        let mut egress = egress(&pool, Some(&proxy.url), &upstream.url);
        egress.strict_proxy = strict;
        egress
            .do_request(post(&upstream.url, r#"{"model":"x"}"#))
            .await
            .expect_err(name);
        assert_eq!(
            upstream.hits(),
            0,
            "{name}: strict traffic escaped over the real IP"
        );
        assert!(
            proxy.hits() > 0,
            "{name}: the assigned proxy was never dialed, so nothing was refused"
        );
    }
}

// go: internal/proxy/proxy_strict_test.go::TestDoRequestStrictProxyRefusesWhenProxyIsUnreachable
#[tokio::test]
async fn strict_proxy_refuses_when_proxy_is_unreachable() {
    let upstream = mock_fixed(200, "").await;
    let dead = closed_port().await;
    let pool = HttpPool::new();
    let mut egress = egress(&pool, Some(&dead), &upstream.url);
    egress.strict_proxy = true;
    egress
        .do_request(post(&upstream.url, "{}"))
        .await
        .expect_err("an unreachable strict proxy must fail the request");
    assert_eq!(
        upstream.hits(),
        0,
        "strict traffic escaped over the real IP"
    );
}

// go: internal/proxy/proxy_strict_test.go::TestDoRequestStrictProxyAllowsDirectWhenNothingConfigured
#[tokio::test]
async fn strict_proxy_allows_direct_when_nothing_configured() {
    let upstream = mock_fixed(200, "").await;
    let pool = HttpPool::new();
    let mut egress = egress(&pool, None, &upstream.url);
    egress.strict_proxy = false;
    egress
        .do_request(post(&upstream.url, "{}"))
        .await
        .expect("no proxy configured must keep working direct");
    assert_eq!(upstream.hits(), 1);
}

// go: internal/proxy/proxy_strict_test.go::TestDoRequestAssignedPoolRefusesDirectReplay
#[tokio::test]
async fn assigned_pool_refuses_direct_replay() {
    let upstream = mock_fixed(200, "").await;
    let proxy = mock(|_, _| dead_proxy_reply()).await;
    let pool = HttpPool::new();
    let error = egress(&pool, Some(&proxy.url), &upstream.url)
        .do_request(post(&upstream.url, "{}"))
        .await
        .expect_err("an assigned pool that refuses the tunnel must fail");
    assert!(
        error.to_string().contains(STRICT_PROXY_REQUIRED),
        "error = {error}, want it to name the egress refusal"
    );
    assert_eq!(
        upstream.hits(),
        0,
        "assigned-pool traffic escaped over the real IP"
    );
}

// ---- proxy_tls_fallback.go ----

fn strict_ssl(value: &'static str) -> impl Fn(&str) -> Option<String> + Send + Sync {
    move |name| (name == "STRICT_SSL").then(|| value.to_owned())
}

// go: internal/proxy/proxy_tls_fallback_test.go::TestDoRequestRetriesWithInsecureTLS
#[tokio::test]
async fn do_request_retries_with_insecure_tls() {
    let (upstream, hits) = tls_server().await;
    let (pool, env) = (HttpPool::new(), strict_ssl("false"));
    let mut egress = egress(&pool, None, &upstream.url);
    egress.env = &env;
    let response = egress
        .do_request(post(&upstream.url, "{}"))
        .await
        .expect("a self-signed upstream is retried without certificate verification");
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "the insecure retry must have reached the upstream"
    );
}

// go: internal/proxy/proxy_tls_fallback_test.go::TestDoRequestStrictSSLRefusesInsecureRetry
#[tokio::test]
async fn a_refused_certificate_is_not_tried_again_unless_asked() {
    let (upstream, hits) = tls_server().await;
    let pool = HttpPool::new();
    let error = egress(&pool, None, &upstream.url)
        .do_request(post(&upstream.url, "{}"))
        .await
        .expect_err("a request is not retried without verification by itself");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "no insecure attempt may have been made"
    );
    let text = error.to_string();
    for part in ["certificate failed the check", "STRICT_SSL=false", "can read your keys", "UnknownIssuer"] {
        assert!(text.contains(part), "no {part:?} in {text}");
    }
}

// go: internal/proxy/proxy_tls_fallback_test.go::TestDoRequestDoesNotMaskCertificateErrorAsProxyFailure
#[tokio::test]
async fn do_request_does_not_mask_certificate_error_as_proxy_failure() {
    let (upstream, _) = tls_server().await;
    let (pool, env) = (HttpPool::new(), strict_ssl("1"));
    let mut egress = egress(&pool, None, &upstream.url);
    egress.env = &env;
    let error = egress
        .do_request(post(&upstream.url, "{}"))
        .await
        .expect_err("the certificate failure");
    assert!(
        !error.to_string().contains("route direct")
            && !error.to_string().contains("retrying direct"),
        "a certificate failure must not be replayed direct: {error}"
    );
}

// go: internal/proxy/proxy_tls_fallback_test.go::TestInsecureClientForCachesAndSkipsVerification
#[tokio::test]
async fn insecure_client_caches_and_skips_verification() {
    let (upstream, _) = tls_server().await;
    let pool = HttpPool::new();
    let spec = |proxy_url, target_url, insecure| ClientSpec {
        proxy_url,
        tls_profile: "rustls",
        target_url,
        allow_private: true,
        ambient: true,
        insecure,
        follow_redirects: true,
    };
    let proxied = || spec(Some("http://127.0.0.1:1"), "http://127.0.0.1:1", true);
    let first = pool.client_with(&proxied(), &no_env).await.expect("client");
    let second = pool.client_with(&proxied(), &no_env).await.expect("client");
    assert!(
        Arc::ptr_eq(&first, &second),
        "insecure clients must be cached per proxy url"
    );
    let direct = pool
        .client_with(&spec(None, &upstream.url, true), &no_env)
        .await
        .expect("client");
    assert!(
        !Arc::ptr_eq(&direct, &first),
        "the direct insecure client must not share a pool with a proxied one"
    );
    assert!(
        direct.get(&upstream.url).send().await.is_ok(),
        "the insecure client must skip certificate verification"
    );
    let strict = pool
        .client_with(&spec(None, &upstream.url, false), &no_env)
        .await
        .expect("client");
    assert!(
        strict.get(&upstream.url).send().await.is_err(),
        "the verifying client must reject the self-signed certificate"
    );
}

// go: internal/proxy/proxy_tls_fallback_test.go::TestStrictTLSRequestedFollowsEnv
#[test]
fn insecure_tls_requested_follows_env() {
    for (value, want) in [
        ("", false),
        ("0", true),
        ("false", true),
        ("true", false),
        ("1", false),
        (" false", true),
    ] {
        let env = move |name: &str| (name == "STRICT_SSL").then(|| value.to_owned());
        assert_eq!(insecure_tls_requested(&env), want, "STRICT_SSL={value:?}");
    }
}

// ---- connect_budget.go / response_header_timeout.go ----

// go: internal/proxy/connect_budget_test.go::TestWithConnectBudget_BoundsTheStack
#[tokio::test]
async fn connect_budget_bounds_the_stack() {
    let budget = Duration::from_millis(60);
    let started = Instant::now();
    let outcome = crate::connect_budget::until_headers(budget, std::future::pending::<()>()).await;
    assert!(outcome.is_err(), "a stalled stack must hit the deadline");
    assert!(
        started.elapsed() < budget + Duration::from_secs(2),
        "request hung for {:?}",
        started.elapsed()
    );
}

// go: internal/proxy/connect_budget_test.go::TestWithConnectBudget_LiftsAfterHeaders
#[tokio::test]
async fn connect_budget_lifts_after_headers() {
    use tokio::io::AsyncWriteExt;
    let server = raw_server(|_, mut stream| async move {
        read_http_request(&mut stream).await;
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = stream.write_all(b"c\r\ndata: late\n\n\r\n0\r\n\r\n").await;
        let _ = stream.shutdown().await;
    })
    .await;
    let client = reqwest::Client::new();
    let response = crate::connect_budget::until_headers(
        Duration::from_millis(150),
        client.get(&server.url).send(),
    )
    .await
    .expect("budget")
    .expect("healthy request");
    let body = response
        .text()
        .await
        .expect("body read after headers must not be cut by the connect budget");
    assert!(
        body.contains("late"),
        "body = {body:?}, want the late frame"
    );
}

// go: internal/proxy/connect_budget_test.go::TestWithConnectBudget_HealthyPathUnchanged
#[tokio::test]
async fn connect_budget_healthy_path_unchanged() {
    let upstream = mock_fixed(200, "ok").await;
    let response =
        crate::connect_budget::until_headers(Duration::from_secs(60), reqwest::get(&upstream.url))
            .await
            .expect("budget")
            .expect("request");
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(response.text().await.unwrap(), "ok");
}

// go: internal/proxy/connect_budget_test.go::TestWithConnectBudget_SlowHeadersNotCutByConnectBudget
#[tokio::test]
async fn slow_headers_not_cut_by_connect_budget() {
    let upstream = mock(|_, _| Reply::new(200, "ok").delayed(Duration::from_millis(250))).await;
    let pool = HttpPool::new();
    let mut egress = egress(&pool, None, &upstream.url);
    egress.header_timeout = Duration::from_secs(1);
    let response = egress
        .do_request(post(&upstream.url, "{}"))
        .await
        .expect("slow response headers must not be cut by a connect budget");
    assert_eq!(response.text().await.unwrap(), "ok");
}

// go: internal/proxy/response_header_timeout_test.go::TestWithResponseHeaderTimeoutDelayedHeaders
#[tokio::test]
async fn response_header_timeout_delayed_headers() {
    let upstream: Mock = mock(|_, _| {
        Reply::new(200, r#"{"ok":true}"#)
            .header("content-type", "application/json")
            .delayed(Duration::from_millis(400))
    })
    .await;
    let pool = HttpPool::new();
    let mut fast = egress(&pool, None, &upstream.url);
    fast.header_timeout = Duration::from_millis(50);
    let error = fast
        .do_request(post(&upstream.url, "{}"))
        .await
        .expect_err("a 50ms wait must hit the response-header timeout");
    assert!(
        error
            .to_string()
            .contains("timeout awaiting response headers"),
        "{error}"
    );

    let mut slow = egress(&pool, None, &upstream.url);
    slow.header_timeout = Duration::from_secs(30);
    assert!(
        slow.do_request(post(&upstream.url, "{}")).await.is_ok(),
        "a 30s wait must serve the delayed headers"
    );
}

// ---- socks5_scheme.go ----

// go: internal/proxy/socks5_scheme_test.go::TestNewSafeTransportForProxySchemeHandling
#[tokio::test]
async fn proxy_scheme_handling() {
    for (name, proxy_url, wants_proxy) in [
        (
            "socks5 pool dials the proxy",
            "socks5://user:pass@127.0.0.1:1",
            true,
        ),
        (
            "socks5h pool dials the proxy",
            "socks5h://user:pass@127.0.0.1:1",
            true,
        ),
        ("http pool dials the proxy", "http://127.0.0.1:1", true),
        (
            "undialable scheme installs no proxy",
            "quic://127.0.0.1:7777",
            false,
        ),
        ("empty installs no proxy", "", false),
    ] {
        // A dialable proxy at a dead port is refused (never replayed direct); an ignored one goes direct.
        let upstream = mock_fixed(200, "").await;
        let pool = HttpPool::new();
        let result = egress(&pool, Some(proxy_url), &upstream.url)
            .do_request(post(&upstream.url, "{}"))
            .await;
        assert_eq!(result.is_err(), wants_proxy, "{name}: {result:?}");
        assert_eq!(upstream.hits(), usize::from(!wants_proxy), "{name}");
    }
}

// ---- ambient_proxy.go ----

// go: internal/proxy/ambient_proxy_test.go::TestNewSafeTransportHonoursAmbientEnv
#[test]
fn ambient_env_proxy_is_honoured() {
    let env = |name: &str| {
        matches!(name, "HTTPS_PROXY" | "HTTP_PROXY")
            .then(|| "socks5h://192.168.22.206:1080".to_owned())
    };
    assert_eq!(
        crate::pool::ambient_proxy("https://api.opencode.ai", &env).as_deref(),
        Some("socks5h://192.168.22.206:1080")
    );
}

// go: internal/proxy/ambient_proxy_test.go::TestNewDirectSafeTransportNeverProxies
#[tokio::test]
async fn direct_client_never_proxies() {
    let upstream = mock_fixed(200, "ok").await;
    let env = |name: &str| {
        matches!(name, "HTTPS_PROXY" | "HTTP_PROXY").then(|| "socks5h://127.0.0.1:1".to_owned())
    };
    let spec = ClientSpec {
        proxy_url: None,
        tls_profile: "rustls",
        target_url: &upstream.url,
        allow_private: true,
        ambient: false,
        insecure: false,
        follow_redirects: true,
    };
    let client = HttpPool::new()
        .client_with(&spec, &env)
        .await
        .expect("direct client");
    let response = client
        .get(&upstream.url)
        .send()
        .await
        .expect("the escape leg must stay proxy-free");
    assert_eq!(response.status().as_u16(), 200);
}
