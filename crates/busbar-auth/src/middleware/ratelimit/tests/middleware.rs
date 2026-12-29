//! `require_rate_limit` end to end: refusals, queueing, TPM reservation and body handling.

use super::*;
use crate::middleware::test_support::auth_state;
use axum::extract::Extension;
use futures::StreamExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::time::timeout;

struct StubUsage {
    tokens: i64,
    error: Option<&'static str>,
}

impl TokenUsageReader for StubUsage {
    fn api_key_token_usage(&self, _raw_key: &str) -> Result<i64, String> {
        self.error
            .map_or(Ok(self.tokens), |error| Err(error.to_owned()))
    }
}

#[derive(Default)]
struct CountingUsage(AtomicUsize);

impl TokenUsageReader for CountingUsage {
    fn api_key_token_usage(&self, _raw_key: &str) -> Result<i64, String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(0)
    }
}

fn with_usage(
    limiter: &Arc<RateLimiter>,
    usage: impl TokenUsageReader + 'static,
) -> RateLimitState {
    RateLimitState {
        usage: Some(Arc::new(usage)),
        ..state(limiter)
    }
}

fn quota_key(id: &str, quota: i64) -> ApiKey {
    api_key(id, "sk-abcdefghijklmnop", json!({"tokenQuota": quota}))
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestRequireRateLimitQueuesConcurrentRequests
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_requests_queue_for_the_only_slot() {
    let limiter = RateLimiter::new(MINUTE);
    let (entered, mut started) = mpsc::unbounded_channel();
    let gate = Gate::new();
    let router = app(state(&limiter), blocking_handler(entered, gate.clone()));
    let key = api_key(
        "kq",
        "",
        json!({"rateLimitConcurrency": 1, "queueTimeoutMs": 3000}),
    );
    let requests: Vec<_> = (0..2)
        .map(|_| {
            let (router, key) = (router.clone(), key.clone());
            tokio::spawn(async move { send(&router, &key).await.status() })
        })
        .collect();
    started
        .recv()
        .await
        .expect("first request never reached the handler");
    assert!(
        timeout(ms(50), started.recv()).await.is_err(),
        "second request reached the handler while the first held the only slot"
    );
    gate.open();
    for request in requests {
        assert_eq!(request.await.unwrap(), StatusCode::OK);
    }
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestRequireRateLimitQueueTimeoutReturns429
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_timeout_returns_429_with_retry_after() {
    let limiter = RateLimiter::new(MINUTE);
    let (entered, mut started) = mpsc::unbounded_channel();
    let gate = Gate::new();
    let router = app(state(&limiter), blocking_handler(entered, gate.clone()));
    let key = api_key(
        "kb",
        "",
        json!({"rateLimitConcurrency": 1, "queueTimeoutMs": 30}),
    );
    let holder = {
        let (router, key) = (router.clone(), key.clone());
        tokio::spawn(async move { send(&router, &key).await.status() })
    };
    started
        .recv()
        .await
        .expect("the first request holds the slot");
    let refused = send(&router, &key).await;
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(
        !header(&refused, "retry-after").is_empty(),
        "429 is missing a Retry-After header"
    );
    gate.open();
    assert_eq!(holder.await.unwrap(), StatusCode::OK);
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestTokenQuotaRefusesExhaustedKey
#[tokio::test]
async fn token_quota_refuses_exhausted_key() {
    let limiter = RateLimiter::new(MINUTE);
    let router = app(
        with_usage(
            &limiter,
            StubUsage {
                tokens: 5000,
                error: None,
            },
        ),
        ok,
    );
    let response = send(&router, &quota_key("quota", 5000)).await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(header(&response, "x-token-quota-limit"), "5000");
    assert_eq!(header(&response, "x-token-quota-used"), "5000");
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestTokenQuotaAllowsKeyUnderBudget
#[tokio::test]
async fn token_quota_allows_key_under_budget() {
    let limiter = RateLimiter::new(MINUTE);
    let router = app(
        with_usage(
            &limiter,
            StubUsage {
                tokens: 4999,
                error: None,
            },
        ),
        ok,
    );
    assert_eq!(
        send(&router, &quota_key("quota2", 5000)).await.status(),
        StatusCode::OK
    );
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestTokenQuotaFailsOpenOnReadError
#[tokio::test]
async fn token_quota_fails_open_on_read_error() {
    let limiter = RateLimiter::new(MINUTE);
    let router = app(
        with_usage(
            &limiter,
            StubUsage {
                tokens: 0,
                error: Some("db down"),
            },
        ),
        ok,
    );
    assert_eq!(
        send(&router, &quota_key("quota3", 1)).await.status(),
        StatusCode::OK
    );
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestTokenQuotaUnsetSkipsRead
#[tokio::test]
async fn token_quota_unset_skips_the_read() {
    let limiter = RateLimiter::new(MINUTE);
    let usage = Arc::new(CountingUsage::default());
    let state = RateLimitState {
        usage: Some(usage.clone()),
        ..state(&limiter)
    };
    let router = app(state, ok);
    let key = api_key("noquota", "sk-abcdefghijklmnop", json!({}));
    assert_eq!(send(&router, &key).await.status(), StatusCode::OK);
    assert_eq!(
        usage.0.load(Ordering::SeqCst),
        0,
        "usage read for a key with no quota"
    );
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestRequireRateLimitQueuesOnRPMLimit
#[tokio::test]
async fn rpm_limit_queues_until_the_window_rolls() {
    let limiter = RateLimiter::new(ms(150));
    let router = app(state(&limiter), ok);
    let key = api_key(
        "rpmq",
        "",
        json!({"rateLimitRPM": 1, "queueTimeoutMs": 2000}),
    );
    assert_eq!(send(&router, &key).await.status(), StatusCode::OK);
    let start = std::time::Instant::now();
    assert_eq!(
        send(&router, &key).await.status(),
        StatusCode::OK,
        "queued for the RPM window"
    );
    assert!(
        start.elapsed() >= ms(50),
        "it should have waited for the window"
    );
}

// go: internal/middleware/ratelimit_queue_quota_test.go::TestRequireRateLimitRPMQueueTimeout429
#[tokio::test]
async fn rpm_queue_timeout_returns_429() {
    let limiter = RateLimiter::new(MINUTE);
    let router = app(state(&limiter), ok);
    let key = api_key("rpmt", "", json!({"rateLimitRPM": 1, "queueTimeoutMs": 30}));
    assert_eq!(send(&router, &key).await.status(), StatusCode::OK);
    let refused = send(&router, &key).await;
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(
        !header(&refused, "retry-after").is_empty(),
        "429 missing Retry-After"
    );
}

#[tokio::test]
async fn a_full_rpm_window_says_when_it_opens_again() {
    let limiter = RateLimiter::new(MINUTE);
    let router = app(state(&limiter), ok);
    let key = api_key("rpmr", "", json!({"rateLimitRPM": 1}));
    assert_eq!(send(&router, &key).await.status(), StatusCode::OK);
    let refused = send(&router, &key).await;
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    let wait: u64 = header(&refused, "retry-after").parse().unwrap();
    assert!((55..=60).contains(&wait), "retry-after {wait}");
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestQueueDepthCapThroughMiddleware
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_depth_cap_through_middleware() {
    let limiter = RateLimiter::new(MINUTE);
    limiter.lock().max_queue_depth = 1;
    let (entered, mut started) = mpsc::unbounded_channel();
    let gate = Gate::new();
    let router = app(state(&limiter), blocking_handler(entered, gate.clone()));
    let key = api_key(
        "depthmw",
        "",
        json!({"rateLimitConcurrency": 1, "queueTimeoutMs": 5000}),
    );
    let spawn_request = || {
        let (router, key) = (router.clone(), key.clone());
        tokio::spawn(async move { send(&router, &key).await.status() })
    };
    let first = spawn_request();
    started.recv().await.expect("holder entered");
    let second = spawn_request();
    wait_for_queue_len(&limiter, "depthmw", 1).await;
    let start = std::time::Instant::now();
    assert_eq!(
        send(&router, &key).await.status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert!(start.elapsed() <= ms(500), "a full queue must refuse fast");
    gate.open();
    assert_eq!(first.await.unwrap(), StatusCode::OK);
    assert_eq!(second.await.unwrap(), StatusCode::OK);
}

fn tpm_queue_key(id: &str) -> ApiKey {
    api_key(
        id,
        "",
        json!({"rateLimitTPM": 100_000, "rateLimitConcurrency": 1, "queueTimeoutMs": 30}),
    )
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestMiddlewareRefundsTPMOnQueueRefusal
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tpm_is_refunded_when_the_queue_refuses() {
    let limiter = RateLimiter::new(MINUTE);
    let key = tpm_queue_key("mw-refund");
    let (entered, mut started) = mpsc::unbounded_channel();
    let gate = Gate::new();
    let blocking = app(state(&limiter), blocking_handler(entered, gate.clone()));
    let holder = {
        let (router, key) = (blocking.clone(), key.clone());
        tokio::spawn(async move {
            send_body(&router, &key, &json_body("holder"))
                .await
                .status()
        })
    };
    started.recv().await.expect("holder entered");
    let after_holder = bucket_tokens(&limiter, "mw-refund");
    let plain = app(state(&limiter), ok);
    let refused = send_body(&plain, &key, &json_body("queued-refused")).await;
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    let after_refund = bucket_tokens(&limiter, "mw-refund");
    assert!(
        after_refund >= after_holder - 1.0,
        "bucket after a queue-refused request = {after_refund}, want >= {after_holder} (the TPM charge must be refunded)"
    );
    gate.open();
    assert_eq!(holder.await.unwrap(), StatusCode::OK);
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestMiddlewareDoesNotRefundOnTPMRefusal
#[tokio::test]
async fn tpm_refusal_does_not_refund() {
    let limiter = RateLimiter::new(MINUTE);
    for index in 0..9 {
        assert!(
            limiter.check_tpm("mw-tpm-refuse", 1000, 100, std::time::Instant::now()),
            "drain charge {index}"
        );
    }
    let before = bucket_tokens(&limiter, "mw-tpm-refuse");
    let router = app(state(&limiter), ok);
    let key = api_key("mw-tpm-refuse", "", json!({"rateLimitTPM": 1000}));
    let refused = send_body(&router, &key, &json_body(&"x".repeat(2000))).await;
    assert_eq!(
        refused.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "TPM refusal"
    );
    let after = bucket_tokens(&limiter, "mw-tpm-refuse");
    assert!(
        after <= before + 1.0,
        "bucket rose from {before} to {after} after a TPM refusal"
    );
}

// go: internal/middleware/ratelimit_review_fixes_test.go::TestMiddlewareQueueRefusalLeavesNoTPMCharge
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_refusal_leaves_no_tpm_charge() {
    let limiter = RateLimiter::new(Duration::from_secs(3600));
    let key = tpm_queue_key("mw-nocharge");
    let (entered, mut started) = mpsc::unbounded_channel();
    let gate = Gate::new();
    let blocking = app(state(&limiter), blocking_handler(entered, gate.clone()));
    let holder = {
        let (router, key) = (blocking.clone(), key.clone());
        tokio::spawn(async move {
            send_body(&router, &key, &json_body("holder"))
                .await
                .status()
        })
    };
    started.recv().await.expect("holder entered");
    let after_holder = bucket_tokens(&limiter, "mw-nocharge");
    let plain = app(state(&limiter), ok);
    for index in 0..5 {
        let refused = send_body(&plain, &key, &json_body(&"refused ".repeat(200))).await;
        assert_eq!(
            refused.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "request {index}"
        );
    }
    let after = bucket_tokens(&limiter, "mw-nocharge");
    assert!(
        after >= after_holder - 50.0,
        "bucket = {after} after 5 queue refusals, want ~{after_holder}"
    );
    gate.open();
    assert_eq!(holder.await.unwrap(), StatusCode::OK);
}

// go: internal/middleware/ratelimit_tokens_test.go::TestRequireRateLimitChargesRealTokens
#[tokio::test]
async fn a_large_prompt_is_charged_against_tpm() {
    let limiter = RateLimiter::new(MINUTE);
    let router = app(state(&limiter), ok);
    let key = api_key(
        "k1",
        "",
        json!({"rateLimitRPM": 0, "rateLimitTPM": 40, "rateLimitConcurrency": 0}),
    );
    assert_eq!(
        send_body(&router, &key, &json_body("hi")).await.status(),
        StatusCode::OK
    );
    let large = send_body(&router, &key, &json_body(&"word ".repeat(500))).await;
    assert_eq!(large.status(), StatusCode::TOO_MANY_REQUESTS);
}

// go: internal/middleware/ratelimit_tokens_test.go::TestRequireRateLimitLeavesBodyReadable
#[tokio::test]
async fn the_handler_still_reads_the_body() {
    let limiter = RateLimiter::new(MINUTE);
    let body = json_body("hello");
    let router = app(state(&limiter), |request: Request<Body>| async move {
        let bytes = axum::body::to_bytes(request.into_body(), 1 << 20)
            .await
            .expect("handler body");
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let key = api_key("k2", "", json!({"rateLimitTPM": 1000}));
    let response = send_body(&router, &key, &body).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body_text(response).await, body);
}

// go: internal/middleware/ratelimit_tokens_test.go::TestRequireRateLimitDoesNotBufferWhenTPMUnset
#[tokio::test]
async fn the_body_is_not_read_without_a_tpm_limit() {
    let limiter = RateLimiter::new(MINUTE);
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&reads);
    let stream = futures::stream::iter([Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"{}"))])
        .inspect(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        });
    let mut request = Request::post("/v1/chat/completions")
        .header("content-length", "40")
        .body(Body::from_stream(stream))
        .unwrap();
    request.extensions_mut().insert(AuthenticatedApiKey(api_key(
        "k3",
        "",
        json!({"rateLimitRPM": 10}),
    )));
    let router = app(state(&limiter), ok);
    assert_eq!(
        router.oneshot(request).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        reads.load(Ordering::SeqCst),
        0,
        "limiter read the body with no TPM limit configured"
    );
}

// go: internal/middleware/ratelimit_quota_boundary_test.go::TestQuotaAndTPMCoexistOnOneRequest
#[tokio::test]
async fn quota_and_tpm_coexist_on_one_request() {
    let limiter = RateLimiter::new(MINUTE);
    let router = app(
        with_usage(
            &limiter,
            StubUsage {
                tokens: 0,
                error: None,
            },
        ),
        ok,
    );
    let key = api_key(
        "both",
        "sk-both-abcdefghijklmnop",
        json!({"rateLimitTPM": 1000, "tokenQuota": 1_000_000}),
    );
    let response = send_body(&router, &key, &json_body("hello")).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "quota under budget, TPM has room"
    );
}

// go: internal/middleware/ratelimit_quota_boundary_test.go::TestQuotaBoundaryExactlyAtCap
#[tokio::test]
async fn quota_boundary_is_exactly_at_the_cap() {
    for (used, want, label) in [
        (999, StatusCode::OK, ""),
        (1000, StatusCode::TOO_MANY_REQUESTS, "1000/1000"),
        (5000, StatusCode::TOO_MANY_REQUESTS, "5000/1000"),
    ] {
        let limiter = RateLimiter::new(MINUTE);
        let router = app(
            with_usage(
                &limiter,
                StubUsage {
                    tokens: used,
                    error: None,
                },
            ),
            ok,
        );
        let response = send(&router, &quota_key("bound", 1000)).await;
        assert_eq!(response.status(), want, "used={used}");
        if !label.is_empty() {
            assert!(
                body_text(response).await.contains(label),
                "used={used}: body lacks {label}"
            );
        }
    }
}

// go: internal/middleware/ratelimit_quota_boundary_test.go::TestQuotaSkippedWhenKeySecretEmpty
#[tokio::test]
async fn quota_is_skipped_when_the_key_secret_is_empty() {
    let limiter = RateLimiter::new(MINUTE);
    let usage = Arc::new(CountingUsage::default());
    let router = app(
        RateLimitState {
            usage: Some(usage.clone()),
            ..state(&limiter)
        },
        ok,
    );
    let key = api_key("hashed", "", json!({"tokenQuota": 1}));
    assert_eq!(
        send(&router, &key).await.status(),
        StatusCode::OK,
        "no secret to match, quota cannot apply"
    );
    assert_eq!(usage.0.load(Ordering::SeqCst), 0);
}

// go: internal/middleware/ratelimit_quota_boundary_test.go::TestHugeQuotaDoesNotOverflow
#[tokio::test]
async fn a_huge_quota_does_not_overflow() {
    let limiter = RateLimiter::new(MINUTE);
    let router = app(
        with_usage(
            &limiter,
            StubUsage {
                tokens: 1,
                error: None,
            },
        ),
        ok,
    );
    let key = api_key(
        "huge",
        "sk-huge-abcdefghijklmnop",
        json!({"tokenQuota": i64::MAX}),
    );
    assert_eq!(
        send(&router, &key).await.status(),
        StatusCode::OK,
        "1 token against a MaxInt quota"
    );
}

// go: internal/middleware/ratelimit_settle_test.go::TestRequireRateLimitExposesReservationToHandler
#[tokio::test]
async fn the_handler_sees_the_tpm_reservation() {
    let limiter = RateLimiter::new(MINUTE);
    let router = app(
        state(&limiter),
        |reserved: Option<Extension<ReservedTokens>>| async move {
            reserved.map_or_else(
                || "none".to_owned(),
                |Extension(reserved)| reserved.0.to_string(),
            )
        },
    );
    let key = api_key("resv", "", json!({"rateLimitTPM": 100_000}));
    let response = send_body(&router, &key, &json_body(&"word ".repeat(200))).await;
    assert_eq!(response.status(), StatusCode::OK);
    let reserved = body_text(response).await;
    assert_ne!(reserved, "none", "handler saw no TPM reservation");
    assert!(
        reserved.parse::<i64>().unwrap() > 0,
        "reservation = {reserved}, want a positive prompt estimate"
    );
}

// go: internal/middleware/ratelimit_eviction_isolation_test.go::TestMiddlewareIsolationBetweenKeys
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_blocked_key_does_not_block_another() {
    let limiter = RateLimiter::new(MINUTE);
    let (entered, mut started) = mpsc::unbounded_channel();
    let gate = Gate::new();
    let opener = gate.clone();
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let handler_order = Arc::clone(&order);
    let router = app(state(&limiter), move |headers: axum::http::HeaderMap| {
        let (entered, gate, order) = (entered.clone(), gate.clone(), Arc::clone(&handler_order));
        async move {
            let key = headers
                .get("x-test-key")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            if key == "A" {
                let _ = entered.send(());
                gate.wait().await;
            }
            order.lock().unwrap().push(key);
            StatusCode::OK
        }
    });
    let holder_a = {
        let (router, key) = (
            router.clone(),
            api_key(
                "A",
                "",
                json!({"rateLimitConcurrency": 1, "queueTimeoutMs": 2000}),
            ),
        );
        tokio::spawn(async move {
            let mut request = request(&key, "");
            request
                .headers_mut()
                .insert("x-test-key", "A".parse().unwrap());
            router.oneshot(request).await.unwrap().status()
        })
    };
    started.recv().await.expect("A holds its only slot");
    let key_b = api_key(
        "B",
        "",
        json!({"rateLimitConcurrency": 1, "queueTimeoutMs": 2000}),
    );
    let mut request_b = request(&key_b, "");
    request_b
        .headers_mut()
        .insert("x-test-key", "B".parse().unwrap());
    assert_eq!(
        router.clone().oneshot(request_b).await.unwrap().status(),
        StatusCode::OK,
        "B while A is blocked"
    );
    assert_eq!(
        order.lock().unwrap().first().map(String::as_str),
        Some("B"),
        "A must not block B"
    );
    opener.open();
    assert_eq!(holder_a.await.unwrap(), StatusCode::OK);
}

// go: internal/middleware/ratelimit_quota_integration_test.go::TestQuotaEnforcedEndToEnd
#[tokio::test]
async fn quota_is_enforced_against_the_real_usage_ledger() {
    use busbar_db::{repo::CreateApiKeyParams, usage::UsageHistoryWrite};
    let (auth, _dir) = auth_state();
    let secret = "sk-e2e-quota-abcdefghijklmnop";
    auth.repo
        .create_api_key(CreateApiKeyParams {
            id: "ke2e".into(),
            key: secret.into(),
            name: Some("e2e".into()),
            machine_id: Some("m".into()),
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .unwrap();
    let limiter = RateLimiter::new(MINUTE);
    let usage: Arc<dyn TokenUsageReader> = auth.repo.clone();
    let router = app(
        RateLimitState {
            usage: Some(usage),
            ..state(&limiter)
        },
        ok,
    );
    let key = api_key("ke2e", secret, json!({"tokenQuota": 1000}));
    assert_eq!(
        send(&router, &key).await.status(),
        StatusCode::OK,
        "under budget"
    );
    auth.repo
        .insert_usage_history(&UsageHistoryWrite {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            connection_id: "c1".into(),
            api_key: secret.into(),
            endpoint: "/v1/chat/completions".into(),
            prompt_tokens: 700,
            completion_tokens: 400,
            status: "success".into(),
            tokens: "{}".into(),
            meta: "{}".into(),
            ..UsageHistoryWrite::default()
        })
        .unwrap();
    assert_eq!(auth.repo.get_api_key_token_usage(secret).unwrap(), 1100);
    let refused = send(&router, &key).await;
    assert_eq!(
        refused.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "over budget"
    );
    assert_eq!(header(&refused, "x-token-quota-limit"), "1000");
    assert_eq!(header(&refused, "x-token-quota-used"), "1100");
}

// go: internal/middleware/ratelimit_quota_integration_test.go::TestQuotaAndRPMOrdering
#[tokio::test]
async fn quota_is_checked_before_rpm() {
    use busbar_db::{repo::CreateApiKeyParams, usage::UsageHistoryWrite};
    let (auth, _dir) = auth_state();
    let secret = "sk-order-test-abcdefghijklmnop";
    auth.repo
        .create_api_key(CreateApiKeyParams {
            id: "kord".into(),
            key: secret.into(),
            name: Some("ord".into()),
            machine_id: Some("m".into()),
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .unwrap();
    auth.repo
        .set_api_key_rate_windows("kord", 1, 0, 0, 0, 0)
        .unwrap();
    auth.repo
        .insert_usage_history(&UsageHistoryWrite {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            connection_id: "c1".into(),
            api_key: secret.into(),
            endpoint: "/v1/chat/completions".into(),
            prompt_tokens: 5000,
            completion_tokens: 5000,
            status: "success".into(),
            tokens: "{}".into(),
            meta: "{}".into(),
            ..UsageHistoryWrite::default()
        })
        .unwrap();
    auth.repo.set_api_key_budget("kord", 1000, 0).unwrap();
    let key = auth
        .repo
        .get_api_key_by_id("kord")
        .unwrap()
        .expect("key row");
    assert_eq!(
        key.extra.get("tokenQuota").and_then(Value::as_i64),
        Some(1000),
        "TokenQuota not persisted"
    );
    let limiter = RateLimiter::new(MINUTE);
    let usage: Arc<dyn TokenUsageReader> = auth.repo.clone();
    let router = app(
        RateLimitState {
            usage: Some(usage),
            ..state(&limiter)
        },
        ok,
    );
    for index in 0..2 {
        assert_eq!(
            send(&router, &key).await.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "request {index}: quota must precede RPM"
        );
    }
}
