use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::duplex;

fn map(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn error_code(error: &AuthLeaseError) -> &str {
    &error.code
}

fn some_result(result: ResponseResult) -> LeaseResponse {
    LeaseResponse {
        ok: true,
        error: None,
        result: Some(result),
    }
}

fn error_response(code: &str) -> LeaseResponse {
    LeaseResponse {
        ok: false,
        error: Some(ResponseError {
            code: code.into(),
            message: String::new(),
        }),
        result: None,
    }
}

fn write_capability(data_dir: &Path) {
    let run = data_dir.join("run");
    std::fs::create_dir_all(&run).unwrap();
    std::fs::write(run.join(CAPABILITY_FILE), "a".repeat(CAPABILITY_LEN)).unwrap();
}

/// Serves one frame per connection, the way the desktop broker does, over a real socket.
async fn start_broker(
    handler: impl Fn(LeaseRequest) -> LeaseResponse + Send + Sync + 'static,
) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("run")).unwrap();
    let listener =
        tokio::net::UnixListener::bind(dir.path().join("run").join(SOCKET_FILE)).unwrap();
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        while let Ok((mut conn, _)) = listener.accept().await {
            let handler = handler.clone();
            tokio::spawn(async move {
                let mut header = [0u8; 4];
                if conn.read_exact(&mut header).await.is_err() {
                    return;
                }
                let mut body = vec![0u8; u32::from_be_bytes(header) as usize];
                if conn.read_exact(&mut body).await.is_err() {
                    return;
                }
                let request: LeaseRequest = serde_json::from_slice(&body).unwrap_or_default();
                let frame = encode_frame(&handler(request)).unwrap();
                let _ = conn.write_all(&frame).await;
            });
        }
    });
    dir
}

async fn drain_request<R: AsyncRead + Unpin>(conn: &mut R) {
    let mut header = [0u8; 4];
    if conn.read_exact(&mut header).await.is_err() {
        return;
    }
    let mut body = vec![0u8; u32::from_be_bytes(header) as usize];
    let _ = conn.read_exact(&mut body).await;
}

fn status_request() -> LeaseRequest {
    LeaseRequest {
        version: 1,
        method: "status".into(),
        ..Default::default()
    }
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestResolveEndpointUnix
#[test]
fn go_resolve_endpoint_unix() {
    let endpoint = resolve_endpoint(Path::new("/home/u/.minimax")).unwrap();
    assert_eq!(endpoint.transport, Transport::Unix);
    assert_eq!(
        endpoint.address,
        Path::new("/home/u/.minimax/run").join(SOCKET_FILE)
    );
    assert_eq!(
        endpoint.capability_file,
        Path::new("/home/u/.minimax/run").join(CAPABILITY_FILE)
    );
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestResolveEndpointTrailingSeparator
#[test]
fn go_resolve_endpoint_trailing_separator() {
    let endpoint = resolve_endpoint(Path::new("/home/u/.minimax/")).unwrap();
    let address = endpoint.address.to_string_lossy().into_owned();
    assert!(
        !address.ends_with("//") && !address.contains(".minimax//"),
        "{address}"
    );
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestResolveEndpointRejectsRelative
#[test]
fn go_resolve_endpoint_rejects_relative() {
    assert!(resolve_endpoint(Path::new(".minimax")).is_err());
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestIsLeaseConnection
#[test]
fn go_is_lease_connection() {
    assert!(!is_lease_connection(None));
    assert!(!is_lease_connection(Some(&map(
        serde_json::json!({"fingerprintId": "f1"})
    ))));
    assert!(is_lease_connection(Some(&map(
        serde_json::json!({"authType": "mcode-lease"})
    ))));
    assert!(!is_lease_connection(Some(&map(
        serde_json::json!({"authType": "oauth"})
    ))));
    assert!(!is_lease_connection(Some(&map(
        serde_json::json!({"authType": 7})
    ))));
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestResolveDataDirPrecedence
#[test]
fn go_resolve_data_dir_precedence() {
    let base = tempfile::tempdir().unwrap();
    let override_dir = base.path().join("override");
    let from_env = base.path().join("env");
    std::fs::create_dir_all(&override_dir).unwrap();
    std::fs::create_dir_all(&from_env).unwrap();
    let env = from_env.to_str().unwrap();

    let psd = map(serde_json::json!({"mcodeDataDir": override_dir.to_str().unwrap()}));
    assert_eq!(
        resolve_data_dir_with_env(Some(&psd), Some(env)).unwrap(),
        override_dir
    );
    assert_eq!(
        resolve_data_dir_with_env(None, Some(env)).unwrap(),
        from_env
    );
    assert_eq!(
        resolve_data_dir_with_env(None, None).unwrap(),
        default_data_dir()
    );
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestResolveDataDirRejectsRelativeOverride
#[test]
fn go_resolve_data_dir_rejects_relative_override() {
    let psd = map(serde_json::json!({"mcodeDataDir": ".minimax"}));
    assert!(resolve_data_dir_with_env(Some(&psd), None).is_err());
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestReadCapabilityRejectsWrongShape
#[test]
fn go_read_capability_rejects_wrong_shape() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(CAPABILITY_FILE);
    for content in [
        "abc".to_owned(),
        "!".repeat(CAPABILITY_LEN),
        format!("{} ", "a".repeat(CAPABILITY_LEN - 1)),
    ] {
        std::fs::write(&path, &content).unwrap();
        let endpoint = Endpoint {
            transport: Transport::Unix,
            address: PathBuf::new(),
            capability_file: path.clone(),
        };
        assert!(
            read_capability(&endpoint).is_err(),
            "capability {content:?} accepted"
        );
    }
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestReadCapabilityAcceptsValid
#[test]
fn go_read_capability_accepts_valid() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(CAPABILITY_FILE);
    std::fs::write(&path, format!("{}\n", "a".repeat(CAPABILITY_LEN))).unwrap();
    let endpoint = Endpoint {
        transport: Transport::Unix,
        address: PathBuf::new(),
        capability_file: path,
    };
    assert_eq!(read_capability(&endpoint).unwrap().len(), CAPABILITY_LEN);
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestReadCapabilityMissingFile
#[test]
fn go_read_capability_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let endpoint = Endpoint {
        transport: Transport::Unix,
        address: PathBuf::new(),
        capability_file: dir.path().join("nope.cap"),
    };
    let error = read_capability(&endpoint).expect_err("missing capability file accepted");
    assert_eq!(error_code(&error), CODE_BROKER_UNAVAILABLE);
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestEncodeFrameBounds
#[test]
fn go_encode_frame_bounds() {
    // A null payload marshals to "null", which is in bounds.
    encode_frame(&Value::Null).expect("encode null");
    let big = serde_json::json!({"pad": "x".repeat(MAX_FRAME_BYTES + 10)});
    assert!(encode_frame(&big).is_err(), "oversized frame accepted");
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestEncodeFrameRoundTrip
#[test]
fn go_encode_frame_round_trip() {
    let frame = encode_frame(&LeaseRequest {
        version: 1,
        method: "status".into(),
        capability: "cap".into(),
        ..Default::default()
    })
    .unwrap();
    let prefix = u32::from_be_bytes(frame[..4].try_into().unwrap()) as usize;
    assert_eq!(prefix, frame.len() - 4);
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestLeaseErrCode
#[test]
fn go_lease_err_code() {
    let lease_error = lease_error(CODE_AUTH_REQUIRED, "");
    let foreign_error = std::io::Error::other("foreign");
    assert_eq!(AuthLeaseError::error_code(None), "");
    assert_eq!(AuthLeaseError::error_code(Some(&lease_error)), CODE_AUTH_REQUIRED);
    assert_eq!(AuthLeaseError::error_code(Some(&foreign_error)), "");
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestAssertOK
#[test]
fn go_assert_ok() {
    let ok = assert_ok(some_result(ResponseResult {
        status: "signed_in".into(),
        ..Default::default()
    }))
    .unwrap();
    assert_eq!(ok.result.unwrap().status, "signed_in");
    for code in [
        CODE_AUTH_REQUIRED,
        CODE_BROKER_UNAVAILABLE,
        CODE_PROTOCOL_MISMATCH,
        CODE_INTERNAL_ERROR,
    ] {
        let error = assert_ok(error_response(code)).err().unwrap();
        assert_eq!(error_code(&error), code, "code {code} not preserved");
    }
    // An unknown code degrades to INTERNAL_ERROR rather than leaking a broker string.
    let error = assert_ok(error_response("SOMETHING_NEW")).err().unwrap();
    assert_eq!(error_code(&error), CODE_INTERNAL_ERROR);
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestLeaseEndToEnd
#[tokio::test]
async fn go_lease_end_to_end() {
    let dir = start_broker(|request| {
        if request.method != "lease" {
            return error_response(CODE_INVALID_REQUEST);
        }
        some_result(ResponseResult {
            access_token: "tok-123".into(),
            expires_at_ms: now_ms() + 3_600_000,
            generation: 4,
            ..Default::default()
        })
    })
    .await;
    write_capability(dir.path());
    let got = lease(dir.path(), MAX_MIN_VALIDITY_MS).await.unwrap();
    assert_eq!(got.access_token, "tok-123");
    assert_eq!(got.generation, 4);
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestStatusEndToEnd
#[tokio::test]
async fn go_status_end_to_end() {
    let dir = start_broker(|request| {
        if request.method != "status" {
            return error_response(CODE_INVALID_REQUEST);
        }
        some_result(ResponseResult {
            status: "signed_in".into(),
            generation: 9,
            ..Default::default()
        })
    })
    .await;
    write_capability(dir.path());
    let got = status(dir.path()).await.unwrap();
    assert_eq!((got.status.as_str(), got.generation), ("signed_in", 9));
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestLeaseAuthRequiredCode
#[tokio::test]
async fn go_lease_auth_required_code() {
    let dir = start_broker(|_| error_response(CODE_AUTH_REQUIRED)).await;
    write_capability(dir.path());
    let error = lease(dir.path(), MAX_MIN_VALIDITY_MS).await.err().unwrap();
    assert_eq!(error_code(&error), CODE_AUTH_REQUIRED);
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestLeaseSocketMissing
#[tokio::test]
async fn go_lease_socket_missing() {
    let dir = tempfile::tempdir().unwrap();
    write_capability(dir.path());
    let error = lease(dir.path(), MAX_MIN_VALIDITY_MS)
        .await
        .expect_err("a missing socket was not reported");
    assert_eq!(error_code(&error), CODE_BROKER_UNAVAILABLE);
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestManagerSingleFlight
#[tokio::test]
async fn go_manager_single_flight() {
    let calls = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(tokio::sync::Notify::new());
    let (counter, gate) = (calls.clone(), release.clone());
    let manager = Arc::new(Manager::with_lease_fn(move |_, _| {
        let (counter, gate) = (counter.clone(), gate.clone());
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            gate.notified().await; // hold every caller behind one in-flight lease
            Ok(LeaseResult {
                access_token: "shared".into(),
                expires_at_ms: now_ms() + 3_600_000,
                generation: 0,
            })
        }
    }));
    let waiters: Vec<_> = (0..8)
        .map(|_| {
            let manager = manager.clone();
            tokio::spawn(async move { manager.get_token(Path::new("/any")).await })
        })
        .collect();
    // Let the waiters pile up behind the one lease so a missing single flight fails the test.
    tokio::time::sleep(Duration::from_millis(50)).await;
    release.notify_waiters();
    for waiter in waiters {
        assert_eq!(waiter.await.unwrap().unwrap().access_token, "shared");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1, "single flight broken");
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestManagerSingleFlightSharesFailure
#[tokio::test]
async fn go_manager_single_flight_shares_failure() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let manager = Manager::with_lease_fn(move |_, _| {
        counter.fetch_add(1, Ordering::SeqCst);
        async { Err(lease_error(CODE_BROKER_UNAVAILABLE, "")) }
    });
    let error = manager.get_token(Path::new("/any")).await.err().unwrap();
    assert_eq!(error_code(&error), CODE_BROKER_UNAVAILABLE);
    assert!(manager.cached().is_none(), "a failed lease was cached");
    let _ = manager.get_token(Path::new("/any")).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "failure must not be sticky"
    );
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestManagerCacheMargin
#[tokio::test]
async fn go_manager_cache_margin() {
    let manager = Manager::default();
    manager.set_cached(Some(LeaseResult {
        access_token: "fresh".into(),
        expires_at_ms: now_ms() + 120_000,
        generation: 0,
    }));
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        manager.get_token(dir.path()).await.unwrap().access_token,
        "fresh",
        "cached token not reused"
    );
    manager.set_cached(Some(LeaseResult {
        access_token: "stale".into(),
        expires_at_ms: now_ms() + 30_000,
        generation: 0,
    }));
    // Past the margin the manager must lease again; with no broker that fails, which proves
    // the stale token was not served.
    assert!(manager.get_token(dir.path()).await.is_err());
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestManagerInvalidate
#[test]
fn go_manager_invalidate() {
    let manager = Manager::default();
    manager.set_cached(Some(LeaseResult {
        access_token: "x".into(),
        expires_at_ms: 0,
        generation: 0,
    }));
    manager.invalidate();
    assert!(manager.cached().is_none());
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestLeaseClampsMinValidity
#[tokio::test]
async fn go_lease_clamps_min_validity() {
    // A negative or oversized value must never reach the wire; observe what the broker receives.
    let seen = Arc::new(Mutex::new(Vec::<i64>::new()));
    let log = seen.clone();
    let dir = start_broker(move |request| {
        log.lock().push(request.min_validity);
        some_result(ResponseResult {
            access_token: "t".into(),
            ..Default::default()
        })
    })
    .await;
    write_capability(dir.path());
    for requested in [-5, MAX_MIN_VALIDITY_MS * 4] {
        lease(dir.path(), requested).await.unwrap();
    }
    assert_eq!(*seen.lock(), [0, MAX_MIN_VALIDITY_MS]);
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestExchangeFrameRoundTrip
#[tokio::test]
async fn go_exchange_frame_round_trip() {
    let (mut client, mut server) = duplex(1024);
    tokio::spawn(async move {
        let mut header = [0u8; 4];
        server.read_exact(&mut header).await.unwrap();
        let mut body = vec![0u8; u32::from_be_bytes(header) as usize];
        server.read_exact(&mut body).await.unwrap();
        let request: LeaseRequest = serde_json::from_slice(&body).unwrap();
        let response = if request.version == PROTOCOL_VERSION {
            some_result(ResponseResult {
                access_token: "pipe-token".into(),
                generation: 2,
                ..Default::default()
            })
        } else {
            error_response(CODE_PROTOCOL_MISMATCH)
        };
        server
            .write_all(&encode_frame(&response).unwrap())
            .await
            .unwrap();
    });
    let response = exchange_frame(
        &mut client,
        &LeaseRequest {
            version: PROTOCOL_VERSION,
            request_id: "9r-lease-test".into(),
            capability: "a".repeat(CAPABILITY_LEN),
            method: "lease".into(),
            min_validity: MAX_MIN_VALIDITY_MS,
        },
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert!(response.ok);
    assert_eq!(response.result.unwrap().access_token, "pipe-token");
}

async fn exchange_with_reply(reply: Vec<u8>) -> Result<LeaseResponse, AuthLeaseError> {
    let (mut client, mut server) = duplex(1024);
    tokio::spawn(async move {
        drain_request(&mut server).await;
        let _ = server.write_all(&reply).await;
    });
    exchange_frame(&mut client, &status_request(), Duration::from_secs(5)).await
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestExchangeFrameZeroLengthIsProtocolMismatch
#[tokio::test]
async fn go_exchange_frame_zero_length_is_protocol_mismatch() {
    let error = exchange_with_reply(vec![0u8; 4]).await.err().unwrap();
    assert_eq!(error_code(&error), CODE_PROTOCOL_MISMATCH);
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestExchangeFrameNonJSONIsProtocolMismatch
#[tokio::test]
async fn go_exchange_frame_non_json_is_protocol_mismatch() {
    let body = b"not json";
    let mut reply = (body.len() as u32).to_be_bytes().to_vec();
    reply.extend_from_slice(body);
    let error = exchange_with_reply(reply).await.err().unwrap();
    assert_eq!(error_code(&error), CODE_PROTOCOL_MISMATCH);
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestExchangeFrameOversizedLengthIsProtocolMismatch
#[tokio::test]
async fn go_exchange_frame_oversized_length_is_protocol_mismatch() {
    let reply = ((MAX_FRAME_BYTES + 1) as u32).to_be_bytes().to_vec();
    let error = exchange_with_reply(reply).await.err().unwrap();
    assert_eq!(error_code(&error), CODE_PROTOCOL_MISMATCH);
}

// go: internal/proxy/executor/mcodelease/mcodelease_test.go::TestExchangeFrameHonoursCancelledContext
#[tokio::test]
async fn go_exchange_frame_honours_cancelled_context() {
    let (mut client, mut server) = duplex(1024);
    tokio::spawn(async move {
        drain_request(&mut server).await;
        tokio::time::sleep(Duration::from_secs(2)).await; // never answers
        drop(server);
    });
    // Cancellation is dropping the future: it must return at the caller's deadline,
    // not wait out the 10s transport timeout.
    let started = std::time::Instant::now();
    let outcome = tokio::time::timeout(
        Duration::from_millis(100),
        exchange_frame(&mut client, &status_request(), Duration::from_secs(10)),
    )
    .await;
    assert!(
        outcome.is_err(),
        "the exchange must still be pending at the deadline"
    );
    assert!(started.elapsed() < Duration::from_secs(1));
}

// Go `ForwardMinimaxCode`: a desktop sign-in sends the brokered bearer, and a 401 drops the cached token.
#[tokio::test]
async fn minimax_code_chat_sends_the_leased_bearer_and_refreshes_it_after_a_401() {
    use crate::providers::test_support::{MockResp, spawn_mock};
    let leases = Arc::new(AtomicUsize::new(0));
    let counter = leases.clone();
    let dir = start_broker(move |_| {
        let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
        some_result(ResponseResult {
            access_token: format!("tok-{n}"),
            expires_at_ms: now_ms() + 3_600_000,
            generation: 1,
            ..Default::default()
        })
    })
    .await;
    write_capability(dir.path());
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let recorder = seen.clone();
    let base = spawn_mock(move |request| {
        let bearer = request
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let first = {
            let mut seen = recorder.lock().unwrap();
            seen.push(bearer);
            seen.len() == 1
        };
        if first {
            MockResp::json(401, r#"{"error":{"message":"expired"}}"#)
        } else {
            MockResp::json(
                200,
                r#"{"id":"m","type":"message","role":"assistant","model":"MiniMax-M2","content":[{"type":"text","text":"hi"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#,
            )
        }
    })
    .await;
    let request = || crate::ExecRequest {
        provider: "minimax-code".into(),
        model: "MiniMax-M2".into(),
        upstream: crate::Upstream {
            url: base.clone(),
            format: busbar_providers::registry::ProviderFormat::Claude,
            auth_header: None,
            auth_scheme: busbar_providers::registry::AuthScheme::Bearer,
            headers: Vec::new(),
        },
        credential: String::new(),
        body: serde_json::json!({"model":"MiniMax-M2","max_tokens":16,"messages":[{"role":"user","content":"hi"}]}),
        stream: false,
        client_format: busbar_core::ClientFormat::Claude,
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: false,
        connection_id: "conn".into(),
        auth_type: "mcode-lease".into(),
        api_key_id: String::new(),
        session_id: String::new(),
        conn_data: map(serde_json::json!({
            "allowPrivateNetworking": true,
            "baseUrl": base,
            "mcodeDataDir": dir.path().to_string_lossy(),
        })),
        proxy_url: None,
        started: std::time::Instant::now(),
    };
    use crate::Executor;
    let executor = crate::providers::minimax_code::MinimaxCodeExecutor;
    assert_eq!(executor.execute(request()).await.unwrap().status, 401);
    assert_eq!(executor.execute(request()).await.unwrap().status, 200);
    assert_eq!(*seen.lock().unwrap(), ["Bearer tok-1", "Bearer tok-2"]);
}
