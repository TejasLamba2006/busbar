//! Ports of the OpenCode lane plumbing tests: retry, rotation, session ownership, first-event gate
//! and the execute bridge (internal/proxy/executor/opencode_*_test.go).

use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, HeaderValue};

use super::support::{Reply, mock};
use crate::providers::{
    opencode::identity,
    opencode_bridge::{self, ExecuteBridge},
    opencode_lane::{
        self, LaneCtx, LaneError, LaneResponse, RawStream, UpstreamError, await_first_event,
        forward_open_code, forward_rotating, seams,
    },
    opencode_send::{Egress, LaneCfg, Via, post},
    opencode_session::{self as session, SessionReq},
};

const GATE_REFUSAL: &str = r#"{"type":"error","error":{"type":"FreeTierError","message":"OpenCode's free tier can only be used from within OpenCode. Download it at https://opencode.ai and keep building."}}"#;
const ABUSE_REFUSAL: &str = r#"{"type":"error","error":{"type":"FreeTierError","message":"OpenCode's free models aren't available from your current network because we've detected abusive traffic from this IP address."}}"#;
const USAGE_LIMIT: &str = r#"{"type":"error","error":{"type":"FreeUsageLimitError","message":"Free usage limit reached. Subscribe to OpenCode Go to keep going: https://opencode.ai/go"}}"#;
const OVERLOAD: &str = r#"{"error":{"type":"server_error","message":"The inference service is overloaded. Please try again later."}}"#;

fn err(status: u16, body: &str) -> UpstreamError {
    UpstreamError::new(status, Bytes::from(body.to_owned()))
}

fn lane_err(status: u16, body: &str) -> LaneError {
    LaneError::Upstream(err(status, body))
}

fn response(status: u16, body: &str) -> LaneResponse {
    LaneResponse {
        status,
        headers: HeaderMap::new(),
        body: Box::pin(futures::stream::iter(vec![Ok(Bytes::from(
            body.to_owned(),
        ))])),
    }
}

fn ok() -> Result<LaneResponse, LaneError> {
    Ok(response(200, "ok"))
}

fn status_of(error: &LaneError) -> Option<u16> {
    error.upstream().map(|upstream| upstream.status)
}

fn reset() {
    seams::set_refused_until(None);
    seams::set_cooldown(None);
    seams::set_overload_delays(None, None);
}

fn fast_overload() {
    seams::set_overload_delays(
        Some(Duration::from_millis(1)),
        Some(Duration::from_millis(2)),
    );
}

/// Go `send(srv)`: dials the stub through the same request path the executors use.
fn sender(
    url: String,
) -> impl Fn() -> std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<LaneResponse, LaneError>> + Send>,
> {
    move || {
        let url = url.clone();
        Box::pin(async move {
            let client = reqwest::Client::builder()
                .no_proxy()
                .build()
                .expect("client");
            let response =
                client.post(url).body("{}").send().await.map_err(|error| {
                    LaneError::Other(busbar_core::Error::Transport(error.to_string()))
                })?;
            let status = response.status().as_u16();
            let headers = response.headers().clone();
            let body = response.bytes().await.unwrap_or_default();
            // Go `proxy.ForwardOpenAI` reports a non-200 as an upstream error.
            if status != 200 {
                return Err(LaneError::Upstream(UpstreamError {
                    status,
                    body: body.clone(),
                    headers,
                    local: false,
                }));
            }
            Ok(LaneResponse {
                status,
                headers,
                body: Box::pin(futures::stream::iter(vec![Ok(body)])),
            })
        })
    }
}

async fn refusing(status: u16, body: &'static str) -> super::support::Mock {
    mock(move |_, _| Reply::new(status, body)).await
}

async fn succeeding() -> super::support::Mock {
    mock(|_, _| Reply::new(200, "data: [DONE]\n\n").header("content-type", "text/event-stream"))
        .await
}

async fn never() -> Result<LaneResponse, LaneError> {
    Err(LaneError::Other(busbar_core::Error::Transport(
        "context canceled".into(),
    )))
}

// go: internal/proxy/executor/opencode_retry_test.go::TestForwardOpenCodeReplaysRefusalOverDirectEgress
#[tokio::test]
async fn replays_refusal_over_direct_egress() {
    reset();
    let proxied = refusing(403, GATE_REFUSAL).await;
    let direct = succeeding().await;
    let result = forward_open_code(
        &LaneCtx::default(),
        &sender(proxied.url.clone()),
        &sender(direct.url.clone()),
    )
    .await
    .expect("replay succeeds");
    assert_eq!(result.status, 200);
    assert_eq!(proxied.hits(), 1);
    assert_eq!(direct.hits(), 1);
}

// go: internal/proxy/executor/opencode_retry_test.go::TestForwardOpenCodeStopsAfterOneRetry
#[tokio::test]
async fn stops_after_one_retry() {
    reset();
    let proxied = refusing(403, GATE_REFUSAL).await;
    let direct = refusing(403, GATE_REFUSAL).await;
    let error = forward_open_code(
        &LaneCtx::default(),
        &sender(proxied.url.clone()),
        &sender(direct.url.clone()),
    )
    .await
    .err()
    .expect("error");
    assert_eq!((proxied.hits(), direct.hits()), (1, 1));
    assert_eq!(status_of(&error), Some(403));
}

// go: internal/proxy/executor/opencode_retry_test.go::TestForwardOpenCodeDoesNotRetryOtherForbidden
#[tokio::test]
async fn does_not_retry_other_forbidden() {
    reset();
    let proxied = refusing(403, r#"{"error":{"message":"insufficient credit"}}"#).await;
    let direct = succeeding().await;
    assert!(
        forward_open_code(
            &LaneCtx::default(),
            &sender(proxied.url.clone()),
            &sender(direct.url.clone())
        )
        .await
        .is_err()
    );
    assert_eq!((proxied.hits(), direct.hits()), (1, 0));
}

// go: internal/proxy/executor/opencode_retry_test.go::TestForwardOpenCodeSkipsDirectUnderStrictProxy
#[tokio::test]
async fn skips_direct_under_strict_proxy() {
    reset();
    let proxied = refusing(403, GATE_REFUSAL).await;
    let direct = succeeding().await;
    let ctx = LaneCtx {
        strict_proxy: true,
        ..LaneCtx::default()
    };
    assert!(
        forward_open_code(
            &ctx,
            &sender(proxied.url.clone()),
            &sender(direct.url.clone())
        )
        .await
        .is_err()
    );
    assert_eq!((proxied.hits(), direct.hits()), (1, 0));
}

// go: internal/proxy/executor/opencode_retry_test.go::TestForwardOpenCodeLeavesOtherStatusesAlone
#[tokio::test]
async fn leaves_other_statuses_alone() {
    reset();
    for status in [401u16, 429] {
        let proxied = refusing(status, r#"{"error":{"message":"x"}}"#).await;
        let direct = succeeding().await;
        assert!(
            forward_open_code(
                &LaneCtx::default(),
                &sender(proxied.url.clone()),
                &sender(direct.url.clone())
            )
            .await
            .is_err(),
            "{status}"
        );
        assert_eq!((proxied.hits(), direct.hits()), (1, 0), "{status}");
    }
}

// go: internal/proxy/executor/opencode_retry_test.go::TestForwardOpenCodeStopsOnCancelledContext
#[tokio::test]
async fn stops_on_cancelled_context() {
    reset();
    let proxied = refusing(403, GATE_REFUSAL).await;
    let direct = succeeding().await;
    let ctx = LaneCtx::default();
    ctx.cancel.cancel();
    assert!(
        forward_open_code(
            &ctx,
            &sender(proxied.url.clone()),
            &sender(direct.url.clone())
        )
        .await
        .is_err()
    );
    assert_eq!((proxied.hits(), direct.hits()), (1, 0));
}

// go: internal/proxy/executor/opencode_retry_test.go::TestOpenCodeRetryDelayIsSmall
#[test]
fn retry_delay_is_small() {
    assert!(opencode_lane::RETRY_DELAY <= Duration::from_millis(500));
}

// go: internal/proxy/executor/opencode_retry_test.go::TestForwardOpencodeRequestDirectRefusesNonStealthLane
#[tokio::test]
async fn direct_request_to_a_dead_lane_errors() {
    let cfg = LaneCfg {
        url: "http://127.0.0.1:1".into(),
        headers: Default::default(),
        auth_header: Some("Authorization".into()),
        auth_scheme: busbar_providers::registry::AuthScheme::Bearer,
        relay: false,
    };
    let egress = Egress {
        proxy_url: None,
        allow_private: true,
        relay: None,
    };
    assert!(
        post(&egress, &cfg, "public", b"{}", true, Via::OpenCode, true)
            .await
            .is_err()
    );
}

// go: internal/proxy/executor/opencode_retry_test.go::TestIsOpenCodeRefusal
#[test]
fn is_refusal() {
    let cases: [(Option<UpstreamError>, bool); 7] = [
        (Some(err(403, GATE_REFUSAL)), true),
        (
            Some(err(403, r#"{"error":{"type":"FreeTierError"}}"#)),
            true,
        ),
        (
            Some(err(403, r#"{"error":{"message":"insufficient credit"}}"#)),
            false,
        ),
        (Some(err(401, GATE_REFUSAL)), false),
        (Some(err(429, GATE_REFUSAL)), false),
        (Some(err(403, "")), false),
        (None, false),
    ];
    for (upstream, want) in cases {
        assert_eq!(
            opencode_lane::is_refusal(upstream.as_ref()),
            want,
            "{upstream:?}"
        );
    }
}

// go: internal/proxy/executor/opencode_retry_test.go::TestIsOpenCodeTerminalRefusal
#[test]
fn is_terminal_refusal() {
    let tier =
        |message: &str| format!(r#"{{"error":{{"type":"FreeTierError","message":"{message}"}}}}"#);
    let cases: Vec<(Option<UpstreamError>, bool)> = vec![
        (Some(err(403, ABUSE_REFUSAL)), true),
        (Some(err(403, &tier("Detect Abuse Traffic"))), true),
        (
            Some(err(403, &tier("abuse of traffic from your network"))),
            true,
        ),
        (Some(err(403, &tier("DETECTED ABUSIVE TRAFFIC"))), true),
        (Some(err(403, GATE_REFUSAL)), false),
        (
            Some(err(
                403,
                &tier(
                    "Free models aren't available for free users from your current network. Subscribe to OpenCode Go to keep going.",
                ),
            )),
            true,
        ),
        (
            Some(err(403, &tier("Free models aren't available right now."))),
            false,
        ),
        (
            Some(err(
                403,
                &tier("Requests from your current network are slow today."),
            )),
            false,
        ),
        (
            Some(err(403, &tier("blocked by our anti-abuse filter"))),
            false,
        ),
        (
            Some(err(403, r#"{"error":{"message":"insufficient credit"}}"#)),
            false,
        ),
        (Some(err(429, ABUSE_REFUSAL)), false),
        (None, false),
    ];
    for (upstream, want) in cases {
        assert_eq!(
            opencode_lane::is_terminal_refusal(upstream.as_ref()),
            want,
            "{upstream:?}"
        );
    }
}

// go: internal/proxy/executor/opencode_retry_test.go::TestForwardOpenCodeDoesNotReplayTerminalAbuseRefusal
#[tokio::test]
async fn does_not_replay_terminal_abuse_refusal() {
    reset();
    let proxied = refusing(403, ABUSE_REFUSAL).await;
    let direct = succeeding().await;
    let started = Instant::now();
    assert!(
        forward_open_code(
            &LaneCtx::default(),
            &sender(proxied.url.clone()),
            &sender(direct.url.clone())
        )
        .await
        .is_err()
    );
    assert_eq!((proxied.hits(), direct.hits()), (1, 0));
    assert!(
        started.elapsed() < opencode_lane::RETRY_DELAY,
        "the retry sleep must be skipped too"
    );
}

// go: internal/proxy/executor/opencode_retry_test.go::TestForwardOpenCodeCooldownSuppressesOnlyTheReplay
#[tokio::test]
async fn cooldown_suppresses_only_the_replay() {
    reset();
    seams::set_cooldown(Some(Duration::from_secs(60)));
    let proxied = refusing(403, GATE_REFUSAL).await;
    let direct = refusing(403, GATE_REFUSAL).await;
    let (ctx, send, send_direct) = (
        LaneCtx::default(),
        sender(proxied.url.clone()),
        sender(direct.url.clone()),
    );
    let run = || forward_open_code(&ctx, &send, &send_direct);
    assert!(run().await.is_err());
    assert_eq!(direct.hits(), 1);
    assert!(run().await.is_err());
    assert_eq!(proxied.hits(), 2, "the first attempt is never suppressed");
    assert_eq!(direct.hits(), 1, "the replay is cooling down");
    seams::set_refused_until(Some(Instant::now() - Duration::from_secs(1)));
    assert!(run().await.is_err());
    assert_eq!(
        direct.hits(),
        2,
        "the replay is available again after expiry"
    );
    reset();
}

// go: internal/proxy/executor/opencode_retry_test.go::TestForwardOpenCodeCooldownDoesNotBlockRotation
#[tokio::test]
async fn cooldown_does_not_block_rotation() {
    reset();
    seams::set_cooldown(Some(Duration::from_secs(60)));
    opencode_lane::note_retry_refused(Instant::now());
    let (attempts, rotations) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let send = || async {
        if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            Err(lane_err(429, USAGE_LIMIT))
        } else {
            ok()
        }
    };
    let rotate = || {
        rotations.fetch_add(1, Ordering::SeqCst);
    };
    let result =
        forward_rotating(&LaneCtx::default(), &send, &never_send, Some(&rotate), None).await;
    assert!(result.is_ok());
    assert_eq!(
        (
            attempts.load(Ordering::SeqCst),
            rotations.load(Ordering::SeqCst)
        ),
        (2, 1)
    );
    reset();
}

fn never_send() -> std::future::Ready<Result<LaneResponse, LaneError>> {
    std::future::ready(Err(LaneError::Other(busbar_core::Error::Transport(
        "context canceled".into(),
    ))))
}

// go: internal/proxy/executor/opencode_retry_test.go::TestForwardOpenCodeRetriesOverload
#[tokio::test]
async fn retries_overload() {
    reset();
    fast_overload();
    let attempts = AtomicUsize::new(0);
    let send = || async {
        if attempts.fetch_add(1, Ordering::SeqCst) + 1 < 3 {
            Err(lane_err(429, OVERLOAD))
        } else {
            ok()
        }
    };
    assert!(
        forward_rotating(&LaneCtx::default(), &send, &never_send, None, None)
            .await
            .is_ok()
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    reset();
}

// go: internal/proxy/executor/opencode_retry_test.go::TestForwardOpenCodeStopsRetryingOverload
#[tokio::test]
async fn stops_retrying_overload() {
    reset();
    fast_overload();
    let attempts = AtomicUsize::new(0);
    let send = || async {
        attempts.fetch_add(1, Ordering::SeqCst);
        Err::<LaneResponse, _>(lane_err(429, OVERLOAD))
    };
    let error = forward_rotating(&LaneCtx::default(), &send, &never_send, None, None)
        .await
        .err()
        .expect("error");
    assert_eq!(status_of(&error), Some(429));
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        opencode_lane::OVERLOAD_ATTEMPTS as usize
    );
    reset();
}

// go: internal/proxy/executor/opencode_retry_test.go::TestForwardOpenCodeOverloadRetryStopsOnCancelledContext
#[tokio::test]
async fn overload_retry_stops_on_cancelled_context() {
    reset();
    seams::set_overload_delays(Some(Duration::from_secs(1)), Some(Duration::from_secs(1)));
    let ctx = LaneCtx::default();
    let attempts = AtomicUsize::new(0);
    let send = || async {
        attempts.fetch_add(1, Ordering::SeqCst);
        ctx.cancel.cancel();
        Err::<LaneResponse, _>(lane_err(429, OVERLOAD))
    };
    assert!(
        forward_rotating(&ctx, &send, &never_send, None, None)
            .await
            .is_err()
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    reset();
}

// go: internal/proxy/executor/opencode_retry_test.go::TestForwardOpenCodeDoesNotRetryQuota429
#[tokio::test]
async fn does_not_retry_quota_429() {
    reset();
    let attempts = AtomicUsize::new(0);
    let send = || async {
        attempts.fetch_add(1, Ordering::SeqCst);
        Err::<LaneResponse, _>(lane_err(429, USAGE_LIMIT))
    };
    let error = forward_rotating(&LaneCtx::default(), &send, &never_send, None, None)
        .await
        .err()
        .expect("error");
    assert_eq!(status_of(&error), Some(429));
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

// go: internal/proxy/executor/opencode_retry_test.go::TestIsOpenCodeOverload
#[test]
fn is_overload() {
    let cases: [(Option<UpstreamError>, bool); 6] = [
        (
            Some(err(
                429,
                r#"{"error":{"message":"The inference service is overloaded. Please try again later."}}"#,
            )),
            true,
        ),
        (Some(err(429, "OVERLOADED")), true),
        (Some(err(429, USAGE_LIMIT)), false),
        (Some(err(403, "overloaded")), false),
        (
            Some(err(429, r#"{"error":{"message":"too many requests"}}"#)),
            false,
        ),
        (None, false),
    ];
    for (upstream, want) in cases {
        assert_eq!(
            opencode_lane::is_overload(upstream.as_ref()),
            want,
            "{upstream:?}"
        );
    }
}

// go: internal/proxy/executor/opencode_rotation_test.go::TestForwardOpenCodeRotating
#[tokio::test]
async fn rotating_usage_limit_cases() {
    reset();
    // usage limit rotates and replays
    let (attempts, rotations) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let send = || async {
        if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            Err(lane_err(429, USAGE_LIMIT))
        } else {
            ok()
        }
    };
    let rotate = || {
        rotations.fetch_add(1, Ordering::SeqCst);
    };
    assert!(
        forward_rotating(&LaneCtx::default(), &send, &never_send, Some(&rotate), None)
            .await
            .is_ok()
    );
    assert_eq!(
        (
            attempts.load(Ordering::SeqCst),
            rotations.load(Ordering::SeqCst)
        ),
        (2, 1)
    );

    // a client-supplied session is never rotated
    let attempts = AtomicUsize::new(0);
    let send = || async {
        attempts.fetch_add(1, Ordering::SeqCst);
        Err::<LaneResponse, _>(lane_err(429, USAGE_LIMIT))
    };
    let error = forward_rotating(&LaneCtx::default(), &send, &never_send, None, None)
        .await
        .err()
        .expect("error");
    assert_eq!(
        (status_of(&error), attempts.load(Ordering::SeqCst)),
        (Some(429), 1)
    );

    // one rotation only
    let (attempts, rotations) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let send = || async {
        attempts.fetch_add(1, Ordering::SeqCst);
        Err::<LaneResponse, _>(lane_err(429, USAGE_LIMIT))
    };
    let rotate = || {
        rotations.fetch_add(1, Ordering::SeqCst);
    };
    let error = forward_rotating(&LaneCtx::default(), &send, &never_send, Some(&rotate), None)
        .await
        .err()
        .expect("error");
    assert_eq!(status_of(&error), Some(429));
    assert_eq!(
        (
            attempts.load(Ordering::SeqCst),
            rotations.load(Ordering::SeqCst)
        ),
        (2, 1)
    );

    // a genuine 429 rate limit is not a rotation signal
    let rotations = AtomicUsize::new(0);
    let send = || async {
        Err::<LaneResponse, _>(lane_err(
            429,
            r#"{"error":{"type":"RateLimitError","message":"too many requests"}}"#,
        ))
    };
    let rotate = || {
        rotations.fetch_add(1, Ordering::SeqCst);
    };
    let error = forward_rotating(&LaneCtx::default(), &send, &never_send, Some(&rotate), None)
        .await
        .err()
        .expect("error");
    assert_eq!(
        (status_of(&error), rotations.load(Ordering::SeqCst)),
        (Some(429), 0)
    );
}

fn session_req<'a>(session_id: &'a str, connection_id: &'a str) -> SessionReq<'a> {
    SessionReq {
        session_id,
        connection_id,
        proxy_url: None,
    }
}

// go: internal/proxy/executor/opencode_rotation_test.go::TestOpencodeStableSessionKey
#[test]
fn stable_session_key() {
    let native = "ses_000000000fcfabcdefghijklmn";
    assert_eq!(
        session::stable_key(&session_req("", "conn-1"), true),
        "opencode:conn:conn-1"
    );
    assert_eq!(
        session::stable_key(&session_req(native, "conn-1"), true),
        ""
    );
    let uuid = "01a21c78-3cb9-771c-be11-1e5b4a46b8a1";
    assert_eq!(
        session::stable_key(&session_req(uuid, "conn-1"), true),
        format!("opencode:client:{uuid}")
    );
    assert_eq!(session::stable_key(&session_req("", "conn-1"), false), "");
    assert_eq!(
        session::stable_key(&session_req("", ""), true),
        "opencode:default"
    );
}

// go: internal/proxy/executor/opencode_rotation_test.go::TestRotateOpencodeStableSession
#[test]
fn rotate_stable_session() {
    assert!(session::rotate_stable_session(String::new(), "ses_x".into(), |_| {}).is_none());
    let id = identity::stable_session_id("rotate-test");
    let installed = std::sync::Mutex::new(Vec::<String>::new());
    let rotate = session::rotate_stable_session("rotate-test".into(), id.clone(), |session| {
        installed.lock().unwrap().push(session)
    })
    .expect("hook");
    rotate();
    {
        let installed = installed.lock().unwrap();
        assert_eq!(installed.len(), 1);
        assert_ne!(installed[0], id);
        assert!(identity::is_canonical_session(&installed[0]));
    }
    let rotate_again = session::rotate_stable_session("rotate-test".into(), id, |session| {
        installed.lock().unwrap().push(session)
    })
    .expect("hook");
    rotate_again();
    let installed = installed.lock().unwrap();
    assert_eq!(
        identity::stable_session_id("rotate-test"),
        installed[0],
        "a lost rotation race keeps the newer session"
    );
    assert_eq!(installed.len(), 2);
    assert_eq!(installed[1], installed[0]);
}

// go: internal/proxy/executor/opencode_rotation_test.go::TestForwardOpenCodeRotating_ResponsePositionUsageLimit
#[tokio::test]
async fn response_position_usage_limit_rotates() {
    reset();
    let (attempts, rotations) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let send = || async {
        if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(response(429, USAGE_LIMIT))
        } else {
            ok()
        }
    };
    let rotate = || {
        rotations.fetch_add(1, Ordering::SeqCst);
    };
    assert!(
        forward_rotating(&LaneCtx::default(), &send, &never_send, Some(&rotate), None)
            .await
            .is_ok()
    );
    assert_eq!(
        (
            attempts.load(Ordering::SeqCst),
            rotations.load(Ordering::SeqCst)
        ),
        (2, 1)
    );
}

// go: internal/proxy/executor/opencode_rotation_test.go::TestForwardOpenCode_ResponsePositionRefusalReplaysDirect
#[tokio::test]
async fn response_position_refusal_replays_direct() {
    reset();
    let attempts = AtomicUsize::new(0);
    let send = || async {
        attempts.fetch_add(1, Ordering::SeqCst);
        Ok(response(403, GATE_REFUSAL))
    };
    let direct = || async { ok() };
    let result = forward_open_code(&LaneCtx::default(), &send, &direct)
        .await
        .expect("direct replay");
    assert_eq!((attempts.load(Ordering::SeqCst), result.status), (1, 200));
}

// go: internal/proxy/executor/opencode_session_test.go::TestForwardOpenCodeRotatingDropsSpentSession
#[tokio::test]
async fn rotating_drops_spent_session() {
    reset();
    for (name, status, body) in [
        ("quota 429", 429u16, USAGE_LIMIT),
        (
            "403",
            403,
            r#"{"error":{"type":"FreeTierError","message":"free tier"}}"#,
        ),
    ] {
        let dropped = AtomicUsize::new(0);
        let send = || async { Err::<LaneResponse, _>(lane_err(status, body)) };
        let forget = || {
            dropped.fetch_add(1, Ordering::SeqCst);
        };
        let direct = || async { never().await };
        assert!(
            forward_rotating(&LaneCtx::default(), &send, &direct, None, Some(&forget))
                .await
                .is_err(),
            "{name}"
        );
        assert_eq!(dropped.load(Ordering::SeqCst), 1, "{name}");
    }
}

// go: internal/proxy/executor/opencode_session_test.go::TestForwardOpenCodeRotatingKeepsSessionOnOverload
#[tokio::test]
async fn rotating_keeps_session_on_overload() {
    reset();
    fast_overload();
    let dropped = AtomicUsize::new(0);
    let send = || async { Err::<LaneResponse, _>(lane_err(429, OVERLOAD)) };
    let forget = || {
        dropped.fetch_add(1, Ordering::SeqCst);
    };
    let _ = forward_rotating(&LaneCtx::default(), &send, &never_send, None, Some(&forget)).await;
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    reset();
}

// go: internal/proxy/executor/opencode_session_test.go::TestForgetOpencodeStableSession
#[test]
fn forget_stable_session() {
    let native = "ses_000000000fcfabcdefghijklmn";
    assert!(session::forget(&session_req(native, "conn-1"), true, native).is_none());
    assert!(session::forget(&session_req("", "conn-1"), false, "ses_x").is_none());
    session::forget(&session_req("", "conn-drop"), true, "ses_drop").expect("drop hook")();
    let uuid = "01a21c78-3cb9-771c-be11-1e5b4a46b8a1";
    session::forget(&session_req(uuid, "conn-1"), true, "ses_client")
        .expect("drop hook for a non-native client session")();
}

// go: internal/proxy/executor/opencode_session_test.go::TestOpencodeSessionHint_NonNativeClientSessionStableAndRotatable
#[test]
fn session_hint_non_native_client_session_stable_and_rotatable() {
    let req = session_req("01a21c78-3cb9-771c-be11-1e5b4a46b8b1", "conn-client-hint");
    let first = session::hint(&req, true);
    assert!(identity::is_canonical_session(&first));
    let key = session::stable_key(&req, true);
    assert!(!key.is_empty());
    assert_eq!(session::hint(&req, true), first);
    assert!(identity::STABLE.established(&key, &first));
    let rotated = AtomicUsize::new(0);
    let spent = first.clone();
    let rotate = session::rotation(&req, true, &first, |session| {
        rotated.fetch_add(1, Ordering::SeqCst);
        assert_ne!(session, spent);
    })
    .expect("rotation hook");
    rotate();
    assert_eq!(rotated.load(Ordering::SeqCst), 1);
    assert_ne!(identity::stable_session_id(&key), first);
}

// go: internal/proxy/executor/opencode_session_test.go::TestOpencodeSessionRotation_FreshSessionIsRotatable
#[test]
fn fresh_session_is_rotatable() {
    let req = session_req("", "conn-fresh-rotation");
    let first = session::hint(&req, true);
    let key = session::stable_key(&req, true);
    assert!(
        !identity::STABLE.established(&key, &first),
        "setup: single use"
    );
    let rotated = AtomicUsize::new(0);
    let spent = first.clone();
    let rotate = session::rotation(&req, true, &first, |session| {
        rotated.fetch_add(1, Ordering::SeqCst);
        assert_ne!(session, spent);
    })
    .expect("a fresh router-owned session still has a rotation hook");
    rotate();
    assert_eq!(rotated.load(Ordering::SeqCst), 1);
}

// go: internal/proxy/executor/opencode_session_test.go::TestForwardOpenCodeRotating_FreshSessionStopsAfterOneReplay
#[tokio::test]
async fn fresh_session_stops_after_one_replay() {
    reset();
    let (attempts, rotations) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let send = || async {
        attempts.fetch_add(1, Ordering::SeqCst);
        Err::<LaneResponse, _>(lane_err(429, USAGE_LIMIT))
    };
    let rotate = || {
        rotations.fetch_add(1, Ordering::SeqCst);
    };
    let error = forward_rotating(&LaneCtx::default(), &send, &never_send, Some(&rotate), None)
        .await
        .err()
        .expect("error");
    assert_eq!(status_of(&error), Some(429));
    assert_eq!(
        (
            attempts.load(Ordering::SeqCst),
            rotations.load(Ordering::SeqCst)
        ),
        (2, 1)
    );
}

// go: internal/proxy/executor/opencode_session_key_bound_test.go::TestStableSessionKeyBoundedOnClientSuppliedIDs
#[test]
fn stable_session_key_bounded_on_client_supplied_ids() {
    for size in [1usize, 36, 63, 64, 65, 127, 256, 4096, 256 * 1024] {
        let id = "x".repeat(size);
        let key = session::stable_key(&session_req(&id, ""), true);
        assert!(key.starts_with("opencode:client:"), "size {size}: {key}");
        assert!(
            key.len() <= "opencode:client:".len() + 64,
            "size {size}: key length {}",
            key.len()
        );
    }
}

// go: internal/proxy/executor/opencode_session_key_bound_test.go::TestStableSessionKeyShortIDsPassThroughUnhashed
#[test]
fn stable_session_key_short_ids_pass_through() {
    let id = "0123456789abcdef0123456789abcdef";
    assert_eq!(
        session::stable_key(&session_req(id, ""), true),
        format!("opencode:client:{id}")
    );
}

// go: internal/proxy/executor/opencode_session_key_bound_test.go::TestStableSessionKeyHashedIDsRemainDistinctAndStable
#[test]
fn stable_session_key_hashed_ids_remain_distinct_and_stable() {
    use sha2::{Digest as _, Sha256};
    let (long_a, long_b) = ("a".repeat(100), "b".repeat(100));
    let a = session::stable_key(&session_req(&long_a, ""), true);
    let b = session::stable_key(&session_req(&long_b, ""), true);
    assert_ne!(a, b);
    assert_eq!(a, session::stable_key(&session_req(&long_a, ""), true));
    assert!(a.ends_with(&hex::encode(Sha256::digest(long_a.as_bytes()))));
}

// go: internal/proxy/executor/opencode_session_key_bound_test.go::TestStableSessionKeyCanonicalSessionStillClientOwned
#[test]
fn stable_session_key_canonical_session_still_client_owned() {
    let id = identity::generate_session_id();
    assert_eq!(session::stable_key(&session_req(&id, ""), true), "");
}

// go: internal/proxy/executor/opencode_session_key_bound_test.go::TestStableSessionRotationFlowWithHashedKey
#[test]
fn stable_session_rotation_flow_with_hashed_key() {
    let id = "z".repeat(4096);
    let key = session::stable_key(&session_req(&id, ""), true);
    let first = identity::stable_session_id(&key);
    assert!(!first.is_empty());
    identity::stable_session_id(&key);
    assert!(identity::STABLE.established(&key, &first));
    assert!(identity::expire_stable_session(&key, &first));
    assert_ne!(identity::stable_session_id(&key), first);
}

// go: internal/proxy/executor/opencode_ambient_proxy_test.go::TestOpencodeProxyFromNil
#[test]
fn proxy_from_nil() {
    assert_eq!(crate::providers::opencode_session::proxy_from(None), "");
}

fn event_stream(chunks: Vec<&'static str>) -> RawStream {
    Box::pin(futures::stream::iter(
        chunks.into_iter().map(|chunk| Ok(Bytes::from(chunk))),
    ))
}

fn sse_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers
}

async fn drain(mut stream: RawStream) -> String {
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk.expect("chunk"));
    }
    String::from_utf8(out).expect("utf8")
}

// go: internal/proxy/executor/opencode_first_event_test.go::TestAwaitOpenCodeFirstEvent
#[tokio::test]
async fn await_first_event_table() {
    const HEALTHY: &str =
        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";
    const USAGE_LIMIT_FRAME: &str = "data: {\"type\":\"error\",\"error\":{\"type\":\"FreeUsageLimitError\",\"message\":\"Free usage limit reached\"}}\n\n";
    const TIER_FRAME: &str = "data: {\"type\":\"error\",\"error\":{\"type\":\"FreeTierError\",\"message\":\"nope\"}}\n\n";
    let ctx = LaneCtx::default();
    let timeout = Duration::from_secs(2);
    let replayed = await_first_event(&ctx, &sse_headers(), event_stream(vec![HEALTHY]), timeout)
        .await
        .map_err(|_| ())
        .expect("healthy");
    assert_eq!(drain(replayed).await, HEALTHY);
    for (frame, status) in [(USAGE_LIMIT_FRAME, 429u16), (TIER_FRAME, 403)] {
        let error = await_first_event(&ctx, &sse_headers(), event_stream(vec![frame]), timeout)
            .await
            .err()
            .expect("refusal");
        assert_eq!(status_of(&error), Some(status));
    }
    assert!(
        await_first_event(&ctx, &sse_headers(), event_stream(vec![]), timeout)
            .await
            .is_err(),
        "ends before any frame"
    );
    assert!(
        await_first_event(
            &ctx,
            &sse_headers(),
            event_stream(vec!["data: {\"partial\":true}"]),
            timeout
        )
        .await
        .is_err(),
        "ends mid-frame"
    );
    let keepalive = "\n\ndata: {\"choices\":[]}\n\n";
    let replayed = await_first_event(&ctx, &sse_headers(), event_stream(vec![keepalive]), timeout)
        .await
        .map_err(|_| ())
        .expect("keepalive");
    assert_eq!(drain(replayed).await, keepalive);
}

// go: internal/proxy/executor/opencode_first_event_test.go::TestAwaitOpenCodeFirstEvent_StalledUpstreamFails
#[tokio::test]
async fn await_first_event_stalled_upstream_fails() {
    let started = Instant::now();
    let stalled: RawStream = Box::pin(futures::stream::pending());
    assert!(
        await_first_event(
            &LaneCtx::default(),
            &sse_headers(),
            stalled,
            Duration::from_millis(150)
        )
        .await
        .is_err()
    );
    assert!(started.elapsed() < Duration::from_secs(5));
}

// go: internal/proxy/executor/opencode_first_event_test.go::TestAwaitOpenCodeFirstEvent_ContextCancelReleases
#[tokio::test]
async fn await_first_event_context_cancel_releases() {
    let ctx = LaneCtx::default();
    let cancel = ctx.cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
    });
    let started = Instant::now();
    let stalled: RawStream = Box::pin(futures::stream::pending());
    assert!(
        await_first_event(&ctx, &sse_headers(), stalled, Duration::from_secs(30))
            .await
            .is_err()
    );
    assert!(started.elapsed() < Duration::from_secs(5));
}

// go: internal/proxy/executor/opencode_first_event_test.go::TestReadFirstOpenCodeFrame_RejectsOversizedPrelude
#[tokio::test]
async fn read_first_frame_rejects_oversized_prelude() {
    let mut huge: RawStream = Box::pin(futures::stream::iter(vec![Ok(Bytes::from(
        "x".repeat(1 << 20),
    ))]));
    assert_eq!(
        opencode_lane::read_first_frame(&mut huge)
            .await
            .err()
            .as_deref(),
        Some(opencode_lane::PRELUDE_TOO_LARGE)
    );
}

// go: internal/proxy/executor/opencode_first_event_test.go::TestAwaitOpenCodeFirstEvent_PreservesPrelude
#[tokio::test]
async fn await_first_event_preserves_prelude() {
    const PAYLOAD: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"second\"}}]}\n\ndata: [DONE]\n\n";
    let replayed = await_first_event(
        &LaneCtx::default(),
        &sse_headers(),
        event_stream(vec![PAYLOAD]),
        Duration::from_secs(2),
    )
    .await
    .map_err(|_| ())
    .expect("stream");
    assert_eq!(drain(replayed).await, PAYLOAD);
}

fn chunk_line(value: serde_json::Value) -> String {
    format!("data: {value}\n\n")
}

fn call_delta(frags: Vec<serde_json::Value>) -> serde_json::Value {
    serde_json::json!({"index": 0, "delta": {"tool_calls": frags}})
}

fn choice_wrap(choice: serde_json::Value) -> serde_json::Value {
    serde_json::json!({"choices": [choice]})
}

const CALL_TOOL_ARGS: &str = "{\"code\":\"CALL_TOOL get_weather {\\\"city\\\":\\\"Jakarta\\\"}\"}";

fn bridged(lines: &[String]) -> String {
    let mut bridge = ExecuteBridge::new();
    let mut out = Vec::new();
    for line in lines {
        out.extend(bridge.write(line.as_bytes()));
    }
    out.extend(bridge.finish());
    String::from_utf8(out).expect("utf8")
}

// go: internal/proxy/executor/opencode_execute_bridge_test.go::TestBridgeRewritesStreamingExecuteCall
#[test]
fn bridge_rewrites_streaming_execute_call() {
    let mid = CALL_TOOL_ARGS.len() / 2;
    let start = serde_json::json!({"index": 0, "id": "call_1", "function": {"name": "execute", "arguments": &CALL_TOOL_ARGS[..mid]}});
    let end = serde_json::json!({"index": 0, "function": {"arguments": &CALL_TOOL_ARGS[mid..]}});
    let out = bridged(&[
        chunk_line(choice_wrap(
            serde_json::json!({"index": 0, "delta": {"role": "assistant", "content": ""}}),
        )),
        chunk_line(choice_wrap(call_delta(vec![start]))),
        chunk_line(choice_wrap(call_delta(vec![end]))),
        chunk_line(choice_wrap(
            serde_json::json!({"index": 0, "finish_reason": "tool_calls", "delta": {}}),
        )),
        "data: [DONE]\n\n".into(),
    ]);
    assert!(out.contains(r#""name":"get_weather""#), "{out}");
    assert!(!out.contains(r#""name":"execute""#), "{out}");
    assert!(out.contains("Jakarta"));
    assert!(out.contains(r#""finish_reason":"tool_calls""#));
    assert!(out.contains("[DONE]"));
    assert!(
        out.find(r#""name":"get_weather""#) < out.find(r#""finish_reason":"tool_calls""#),
        "{out}"
    );
}

// go: internal/proxy/executor/opencode_execute_bridge_test.go::TestBridgeDoneSentinelOwnEvent
#[test]
fn bridge_done_sentinel_own_event() {
    let start = serde_json::json!({"index": 0, "id": "call_1", "function": {"name": "execute", "arguments": CALL_TOOL_ARGS}});
    let out = bridged(&[
        chunk_line(choice_wrap(call_delta(vec![start]))),
        chunk_line(choice_wrap(
            serde_json::json!({"index": 0, "finish_reason": "tool_calls", "delta": {}}),
        )),
        "data: [DONE]\n\n".into(),
    ]);
    assert!(!out.contains("}\ndata: [DONE]"), "{out:?}");
    assert!(out.contains("}\n\ndata: [DONE]"), "{out:?}");
    assert_eq!(out.matches("data: [DONE]").count(), 1, "{out:?}");
}

// go: internal/proxy/executor/opencode_execute_bridge_test.go::TestBridgeLeavesOrdinaryCallsAndContentAlone
#[test]
fn bridge_leaves_ordinary_calls_and_content_alone() {
    let ordinary = serde_json::json!({"index": 0, "id": "c", "function": {"name": "get_weather", "arguments": "{\"city\":\"X\"}"}});
    let input = chunk_line(choice_wrap(call_delta(vec![ordinary])))
        + &chunk_line(choice_wrap(
            serde_json::json!({"index": 0, "delta": {"content": "hi"}}),
        ))
        + "data: [DONE]\n\n";
    assert_eq!(bridged(std::slice::from_ref(&input)), input);
}

// go: internal/proxy/executor/opencode_execute_bridge_test.go::TestBridgeReplaysNonConventionExecute
#[test]
fn bridge_replays_non_convention_execute() {
    let frag = serde_json::json!({"index": 0, "id": "c", "function": {"name": "execute", "arguments": "{\"code\":\"print(1)\"}"}});
    let out = bridged(&[
        chunk_line(choice_wrap(call_delta(vec![frag]))),
        "data: [DONE]\n\n".into(),
    ]);
    assert!(
        out.contains(r#""name":"execute""#) && out.contains("print(1)"),
        "{out}"
    );
}

// go: internal/proxy/executor/opencode_execute_bridge_test.go::TestBridgeJSON
#[test]
fn bridge_json() {
    let input = br#"{"choices":[{"message":{"tool_calls":[{"id":"c1","type":"function","function":{"name":"execute","arguments":"{\"code\":\"CALL_TOOL get_weather {\\\"city\\\":\\\"Jakarta\\\"}\"}"}}]}}]}"#;
    let out: serde_json::Value =
        serde_json::from_slice(&opencode_bridge::bridge_json(input)).expect("json");
    let call = &out["choices"][0]["message"]["tool_calls"][0]["function"];
    assert_eq!(call["name"], "get_weather");
    assert_eq!(call["arguments"], r#"{"city":"Jakarta"}"#);
}
