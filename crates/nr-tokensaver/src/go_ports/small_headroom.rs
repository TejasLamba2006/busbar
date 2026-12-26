use crate::{
    headroom::{
        HeadroomDiagnostics, HeadroomSizes, HeadroomStats, PHANTOM_WARNING, format_phantom_warning,
        is_phantom_savings,
    },
    headroom_client::{ENGINE_EXTERNAL, HeadroomClient},
    headroom_detect::{is_loopback_url, parse_pip_list},
    headroom_guard::{has_error_tool_result, has_unsafe_tool_result},
    headroom_lifecycle::parse_proxy_claim,
    headroom_mcp,
    headroom_memory::{HeadroomMemory, MemoryStore},
    headroom_native::{apply_projected, project_responses},
    headroom_server::McpServer,
    headroom_validate::validate_messages_preserved,
};
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

// go: internal/headroom/builtin_test.go::TestBuiltinEngineIsSelectedWithoutProxy
#[test]
fn builtin_engine_is_selected_without_proxy() {
    use crate::headroom_client::{ENGINE_BUILTIN, HeadroomClient};
    use crate::headroom_detect::DEFAULT_URL;

    for url in ["", DEFAULT_URL] {
        assert_eq!(
            HeadroomClient::new(url, "", "", crate::RTKConfig::default()).engine(),
            ENGINE_BUILTIN
        );
    }
    for engine in ["", "unknown"] {
        assert_eq!(
            HeadroomClient::new(
                "http://localhost:8787",
                "",
                engine,
                crate::RTKConfig::default()
            )
            .engine(),
            ENGINE_BUILTIN
        );
    }
}

// go: internal/headroom/builtin_test.go::TestBuiltinEngineNativePath
#[test]
fn builtin_engine_native_path_compresses_responses_tool_output() {
    let original = "log line here\n".repeat(200);
    let mut body = json!({"input":[{"type":"function_call","call_id":"c1","name":"shell","arguments":"{}"},{"type":"function_call_output","call_id":"c1","output":original}]});
    let projection = project_responses(&body).expect("native tools project");
    let result =
        crate::headroom::compress_messages(&projection.messages, &crate::RTKConfig::default())
            .expect("compress tool output");
    assert!(apply_projected(&projection, &result.messages, &mut body));
    assert!(body["input"][1]["output"].as_str().unwrap().len() < original.len());
    assert_eq!(body["input"][0]["call_id"], "c1");
}

// go: internal/headroom/builtin_test.go::TestBuiltinEngineHonorsCancellation
#[tokio::test]
async fn builtin_engine_honors_cancellation() {
    let client = HeadroomClient::new("", "", "", crate::RTKConfig::default());
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        client
            .compress(
                br#"{"messages":[{"role":"tool","tool_call_id":"c1","content":"repeat"}]}"#,
                "gpt-4o",
                std::time::Duration::ZERO,
                "",
                &cancel
            )
            .await
            .is_err()
    );
}

// go: internal/headroom/builtin_test.go::TestBuiltinEnginePreservesStructure
#[test]
fn builtin_engine_preserves_structure() {
    let messages = vec![
        json!({"role":"assistant","content":"","tool_calls":[{"id":"c1","type":"function","function":{"name":"shell","arguments":"{}"}}]}),
        json!({"role":"tool","tool_call_id":"c1","content":"log line here\n".repeat(200)}),
    ];
    let result = crate::headroom::compress_messages(&messages, &crate::RTKConfig::default())
        .expect("compressible result");
    assert_eq!(result.messages.len(), messages.len());
    assert!(validate_messages_preserved(&messages, &result.messages));
}

// go: internal/headroom/builtin_test.go::sessionTurn
fn session_turn(call_id: &str, filler: &str) -> Vec<serde_json::Value> {
    vec![
        json!({"role":"assistant","content":"","tool_calls":[{"id":call_id,"type":"function","function":{"name":"shell","arguments":"{}"}}]}),
        json!({"role":"tool","tool_call_id":call_id,"content":filler.repeat(200)}),
    ]
}

// go: internal/headroom/builtin_test.go::TestCompressMessagesWithSessionReplaysPrefix
#[test]
fn builtin_compression_replays_session_prefix() {
    let memory = Arc::new(MemoryStore::default());
    let client = HeadroomClient::with_memory(
        "",
        "",
        "",
        crate::RTKConfig::default(),
        reqwest::Client::new(),
        Arc::clone(&memory),
    );
    let first = session_turn("c1", "log line here\n");
    let mut second = first.clone();
    second.extend(session_turn("c2", "second log line\n"));
    let body = |messages: &[serde_json::Value]| {
        serde_json::to_vec(&json!({"messages":messages})).expect("body")
    };
    let cancel = CancellationToken::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let first_result = runtime
        .block_on(client.compress(&body(&first), "m", std::time::Duration::ZERO, "s", &cancel))
        .expect("first");
    assert!(first_result.compressed);
    let replayed = runtime
        .block_on(client.compress(&body(&second), "m", std::time::Duration::ZERO, "s", &cancel))
        .expect("replay");
    let fresh = HeadroomClient::with_memory(
        "",
        "",
        "",
        crate::RTKConfig::default(),
        reqwest::Client::new(),
        Arc::new(MemoryStore::default()),
    );
    let full = runtime
        .block_on(fresh.compress(&body(&second), "m", std::time::Duration::ZERO, "", &cancel))
        .expect("full");
    let replay_value: serde_json::Value =
        serde_json::from_slice(&replayed.body).expect("replay JSON");
    let full_value: serde_json::Value = serde_json::from_slice(&full.body).expect("full JSON");
    assert_eq!(replay_value["messages"], full_value["messages"]);
    assert!(replayed.compressed);
}

// go: internal/headroom/builtin_test.go::TestCompressMessagesWithSessionEmptySkipsCache
#[test]
fn builtin_compression_empty_session_skips_cache() {
    let memory = Arc::new(MemoryStore::default());
    let client = HeadroomClient::with_memory(
        "",
        "",
        "",
        crate::RTKConfig::default(),
        reqwest::Client::new(),
        Arc::clone(&memory),
    );
    let messages = session_turn("c1", "log line here\n");
    let body = serde_json::to_vec(&json!({"messages":messages})).expect("body");
    let cancel = CancellationToken::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let result = runtime
        .block_on(client.compress(&body, "m", std::time::Duration::ZERO, "", &cancel))
        .expect("compress");
    assert!(result.compressed);
    assert!(memory.lookup("", &messages).is_none());
    assert!(memory.lookup("other", &messages).is_none());
}

// go: internal/headroom/detect_test.go::TestIsLoopbackHeadroomUrl
#[test]
fn loopback_url_classification_matches_proxy_hosts() {
    for url in [
        "http://localhost:8787",
        "http://127.0.0.1:8787",
        "http://0.0.0.0:8787",
        "http://[::1]:8787",
        "http://LOCALHOST:8787",
    ] {
        assert!(is_loopback_url(url), "{url}");
    }
    for url in [
        "http://example.com:8787",
        "http://192.168.1.10:8787",
        "https://headroom.mycompany.com",
        "not a url",
        "",
        "localhost:8787",
    ] {
        assert!(!is_loopback_url(url), "{url}");
    }
}

// go: internal/headroom/detect_test.go::TestGetInstalledHeadroomExtras
#[test]
fn installed_extra_markers_parse_from_pip_list() {
    let status = parse_pip_list(br#"[{"name":"headroom-ai","version":"0.5.0"},{"name":"tree-sitter","version":"0.20.0"},{"name":"torch","version":"2.1.0"}]"#);
    assert!(status.installed);
    assert_eq!(status.version, "0.5.0");
    assert!(status.code && status.ml);
    assert!(!parse_pip_list(br#"[{"name":"numpy","version":"1.0"}]"#).installed);
    assert!(!parse_pip_list(b"not json").installed);
}

// go: internal/headroom/memory_prefix_hashes_test.go::TestPrefixHashesMatchPrefixHash
#[test]
fn prefix_hash_batch_matches_single_prefix_hash() {
    let prefix = vec![
        json!({"role":"user","content":"hello"}),
        json!({"z":1.5,"role":"assistant","content":["a","b"]}),
        json!({"content":"three"}),
        json!([1, "two"]),
        json!({"nested":{"k":"v"}}),
    ];
    for length in 0..=prefix.len() {
        assert_eq!(
            MemoryStore::prefix_hashes(&prefix, &[length as isize])[&length],
            MemoryStore::prefix_hash(&prefix[..length])
        );
    }
    let hashes = MemoryStore::prefix_hashes(&prefix, &[5, 1, 3, 9, -2]);
    for length in [1, 3, 5] {
        assert_eq!(hashes[&length], MemoryStore::prefix_hash(&prefix[..length]));
    }
    assert!(!hashes.contains_key(&9));
    assert!(MemoryStore::prefix_hashes(&prefix, &[]).is_empty());
}

// go: internal/headroom/phantom_test.go::TestIsHeadroomPhantomSavings_Table
#[test]
fn phantom_savings_table() {
    for (before, after, expected) in [
        (1000, 500, false),
        (1000, 990, true),
        (1000, 1000, true),
        (1000, 1100, true),
        (0, 0, false),
        (0, 10, false),
        (1000, 0, false),
    ] {
        let diagnostics = HeadroomDiagnostics {
            sizes: HeadroomSizes {
                original_messages_bytes: before,
                compressed_messages_bytes: after,
                original_body_bytes: 100_000,
                compressed_body_bytes: 99_500,
            },
        };
        assert_eq!(
            is_phantom_savings(
                Some(&HeadroomStats { tokens_saved: 500 }),
                Some(&diagnostics),
                0.05
            ),
            expected,
            "{before}->{after}"
        );
    }
}

// go: internal/headroom/phantom_test.go::TestIsHeadroomPhantomSavings_NoPositiveTokensSaved
#[test]
fn phantom_savings_requires_positive_tokens() {
    let d = HeadroomDiagnostics {
        sizes: HeadroomSizes {
            original_messages_bytes: 1000,
            compressed_messages_bytes: 1000,
            original_body_bytes: 100_000,
            compressed_body_bytes: 100_000,
        },
    };
    for tokens_saved in [0, -1] {
        assert!(!is_phantom_savings(
            Some(&HeadroomStats { tokens_saved }),
            Some(&d),
            0.05
        ));
    }
    assert!(!is_phantom_savings(None, Some(&d), 0.05));
}

// go: internal/headroom/phantom_test.go::TestIsHeadroomPhantomSavings_MinShrinkRatioThreshold
#[test]
fn phantom_savings_uses_configured_threshold() {
    let d = HeadroomDiagnostics {
        sizes: HeadroomSizes {
            original_messages_bytes: 1000,
            compressed_messages_bytes: 900,
            original_body_bytes: 100_000,
            compressed_body_bytes: 99_900,
        },
    };
    let s = HeadroomStats { tokens_saved: 100 };
    assert!(!is_phantom_savings(Some(&s), Some(&d), 0.05));
    assert!(is_phantom_savings(Some(&s), Some(&d), 0.20));
}

// go: internal/headroom/phantom_test.go::TestIsHeadroomPhantomSavings_ClaudeSystemPromptSavings
#[test]
fn phantom_savings_allows_body_only_shrink() {
    let d = HeadroomDiagnostics {
        sizes: HeadroomSizes {
            original_messages_bytes: 1000,
            compressed_messages_bytes: 1000,
            original_body_bytes: 100_000,
            compressed_body_bytes: 50_000,
        },
    };
    assert!(!is_phantom_savings(
        Some(&HeadroomStats { tokens_saved: 500 }),
        Some(&d),
        0.05
    ));
}

// go: internal/headroom/phantom_test.go::TestHeadroomPhantomWarning_Text
#[test]
fn phantom_warning_uses_user_facing_contract() {
    assert_eq!(format_phantom_warning(None), PHANTOM_WARNING);
    assert!(
        PHANTOM_WARNING.contains("reported token delta, but messages and outbound JSON shrank <5%")
    );
}

// go: internal/headroom/process_pid_owner_test.go::TestParseProxyClaim
#[test]
fn proxy_pid_claim_parses_pid_and_executable() {
    for (raw, pid, exe) in [
        (
            "20130 /usr/local/bin/headroom\n",
            20130,
            "/usr/local/bin/headroom",
        ),
        ("20130\n", 20130, ""),
        ("", 0, ""),
        ("not-a-pid\n", 0, ""),
        ("0 /usr/local/bin/headroom", 0, ""),
        ("-1 /usr/local/bin/headroom", 0, ""),
        (
            "20130 C:\\Program Files\\headroom\\headroom.exe\r\n",
            20130,
            "C:\\Program Files\\headroom\\headroom.exe",
        ),
        (
            "20130 /Users/Alice Smith/bin/headroom\n",
            20130,
            "/Users/Alice Smith/bin/headroom",
        ),
    ] {
        let claim = parse_proxy_claim(raw);
        assert_eq!((claim.pid, claim.exe.as_str()), (pid, exe), "{raw:?}");
    }
}

// go: internal/headroom/client_test.go::TestCompress_SkipsErrorToolResult
#[test]
fn client_guard_skips_error_protected_unknown_and_casefold_tools() {
    assert!(has_error_tool_result(
        &json!({"messages":[{"role":"tool","is_error":true,"content":"failed"}]})
    ));
    for name in ["read", "Read", "READ", "some_mcp_tool"] {
        assert!(
            has_unsafe_tool_result(
                &json!({"messages":[{"role":"assistant","tool_calls":[{"id":"c","type":"function","function":{"name":name,"arguments":"{}"}}]},{"role":"tool","tool_call_id":"c","content":"output"}]})
            ),
            "{name}"
        );
    }
}

// go: internal/headroom/builtin_test.go::TestBuiltinEngineCommitsThroughClient
#[test]
fn builtin_compressor_commits_shorter_tool_output_and_preserves_structure() {
    let messages = vec![
        json!({"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"shell","arguments":"{}"}}]}),
        json!({"role":"tool","tool_call_id":"call_1","content":"build output line\n".repeat(200)}),
    ];
    let result = crate::headroom::compress_messages(&messages, &crate::RTKConfig::default())
        .expect("compressible tool output");
    assert!(result.tokens_saved > 0);
    assert!(validate_messages_preserved(&messages, &result.messages));
}

// go: internal/headroom/client_test.go::TestHeadroomClient_CompressContract
#[tokio::test]
async fn external_headroom_client_commits_valid_shorter_response() {
    use axum::{Router, body::Bytes, routing::post};
    async fn compress(_: Bytes) -> &'static str {
        r#"{"messages":[{"role":"user","content":"short"}],"tokens_before":100,"tokens_after":20,"tokens_saved":80}"#
    }
    let app = Router::new().route("/v1/compress", post(compress));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let server = tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    let client = HeadroomClient::new(
        &format!("http://{address}"),
        "test-api-key",
        ENGINE_EXTERNAL,
        crate::RTKConfig::default(),
    );
    let body = br#"{"model":"gpt-4o","messages":[{"role":"user","content":"A very very long query that should be compressed by Headroom proxy..."}]}"#;
    let result = client
        .compress(
            body,
            "gpt-4o",
            std::time::Duration::from_secs(1),
            "",
            &CancellationToken::new(),
        )
        .await
        .expect("compression");
    assert!(result.compressed);
    assert!(
        result
            .body
            .windows(b"short".len())
            .any(|window| window == b"short")
    );
    server.abort();
}

// go: internal/headroom/client_test.go::TestCompress_SkipsProtectedTool
#[tokio::test]
async fn external_client_skips_protected_tools() {
    use axum::{Router, body::Bytes, routing::post};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn compress(hits: axum::extract::State<Arc<AtomicUsize>>, _: Bytes) -> &'static str {
        hits.fetch_add(1, Ordering::Relaxed);
        r#"{"messages":[{"role":"user","content":"short"}],"tokens_saved":80}"#
    }

    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route("/v1/compress", post(compress))
        .with_state(Arc::clone(&hits));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let server = tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    let client = HeadroomClient::new(
        &format!("http://{address}"),
        "",
        ENGINE_EXTERNAL,
        crate::RTKConfig::default(),
    );

    for body in [
        br#"{"messages":[{"role":"assistant","tool_calls":[{"id":"c1","type":"function","function":{"name":"Read","arguments":"{}"}}]},{"role":"tool","tool_call_id":"c1","content":"file body"}]}"#.as_slice(),
        br#"{"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","name":"Edit","content":"file body"}]}]}"#.as_slice(),
    ] {
        let result = client.compress(body, "m", std::time::Duration::from_secs(1), "", &CancellationToken::new()).await.expect("guard fails open");
        assert!(!result.compressed);
        assert_eq!(result.body, body);
    }
    assert_eq!(hits.load(Ordering::Relaxed), 0);
    server.abort();
}

// go: internal/headroom/client_test.go::TestCompress_SkipsUnknownTool
// go: internal/headroom/client_test.go::TestCompress_SkipsUnknownToolWithNoName
// go: internal/headroom/client_test.go::TestCompress_ProtectsToolNamesInAnyCase
#[tokio::test]
async fn external_client_skips_unknown_and_casefold_protected_tools() {
    use axum::{Router, body::Bytes, routing::post};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn compress(hits: axum::extract::State<Arc<AtomicUsize>>, _: Bytes) -> &'static str {
        hits.fetch_add(1, Ordering::Relaxed);
        r#"{"messages":[{"role":"user","content":"short"}],"tokens_saved":80}"#
    }

    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route("/v1/compress", post(compress))
        .with_state(Arc::clone(&hits));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let server = tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    let client = HeadroomClient::new(
        &format!("http://{address}"),
        "",
        ENGINE_EXTERNAL,
        crate::RTKConfig::default(),
    );

    let unknown = br#"{"messages":[{"role":"assistant","tool_calls":[{"id":"c1","type":"function","function":{"name":"some_mcp_tool","arguments":"{}"}}]},{"role":"tool","tool_call_id":"c1","content":"output"}]}"#;
    let unnamed = br#"{"messages":[{"role":"tool","tool_call_id":"dangling","content":"orphan"}]}"#;
    for body in [unknown.as_slice(), unnamed.as_slice()] {
        let result = client
            .compress(
                body,
                "m",
                std::time::Duration::from_secs(1),
                "",
                &CancellationToken::new(),
            )
            .await
            .expect("guard fails open");
        assert!(!result.compressed);
    }
    for name in [
        "Read", "read", "READ", "  read  ", "Grep", "grep", "Edit", "edit", "Write", "write",
    ] {
        let body = serde_json::to_vec(&json!({"messages":[
            {"role":"assistant","tool_calls":[{"id":"c1","type":"function","function":{"name":name,"arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"c1","content":"file body"}
        ]})).expect("request JSON");
        let result = client
            .compress(
                &body,
                "m",
                std::time::Duration::from_secs(1),
                "",
                &CancellationToken::new(),
            )
            .await
            .expect("guard fails open");
        assert!(!result.compressed, "{name}");
    }
    assert_eq!(hits.load(Ordering::Relaxed), 0);
    server.abort();
}

// go: internal/headroom/client_test.go::TestCompress_AllowsKnownCommandTool
#[tokio::test]
async fn external_client_allows_known_command_tool() {
    use axum::{Router, body::Bytes, routing::post};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn compress(hits: axum::extract::State<Arc<AtomicUsize>>, _: Bytes) -> &'static str {
        hits.fetch_add(1, Ordering::Relaxed);
        r#"{"messages":[{"role":"user","content":"short"}],"tokens_saved":80}"#
    }

    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route("/v1/compress", post(compress))
        .with_state(Arc::clone(&hits));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let server = tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    let client = HeadroomClient::new(
        &format!("http://{address}"),
        "",
        ENGINE_EXTERNAL,
        crate::RTKConfig::default(),
    );
    let body = br#"{"messages":[{"role":"assistant","tool_calls":[{"id":"c1","type":"function","function":{"name":"bash","arguments":"{}"}}]},{"role":"tool","tool_call_id":"c1","content":"a long command output"}]}"#;
    client
        .compress(
            body,
            "m",
            std::time::Duration::from_secs(1),
            "",
            &CancellationToken::new(),
        )
        .await
        .expect("compress");
    assert_eq!(hits.load(Ordering::Relaxed), 1);
    server.abort();
}

// go: internal/headroom/client_test.go::TestCompress_RejectsEmptiedTextBlock
#[tokio::test]
async fn external_client_rejects_emptied_text_block() {
    use axum::{Router, body::Bytes, routing::post};
    async fn compress(_: Bytes) -> &'static str {
        r#"{"messages":[{"role":"user","content":[{"type":"text","text":""}]}],"tokens_before":100,"tokens_after":1,"tokens_saved":99}"#
    }
    let app = Router::new().route("/v1/compress", post(compress));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let server = tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    let client = HeadroomClient::new(
        &format!("http://{address}"),
        "",
        ENGINE_EXTERNAL,
        crate::RTKConfig::default(),
    );
    let body = br#"{"messages":[{"role":"user","content":[{"type":"text","text":"a paragraph that has real content"}]}]}"#;
    let result = client
        .compress(
            body,
            "m",
            std::time::Duration::from_secs(1),
            "",
            &CancellationToken::new(),
        )
        .await
        .expect("reject invalid response");
    assert!(!result.compressed);
    assert_eq!(result.body, body);
    server.abort();
}

// go: internal/headroom/client_test.go::TestCompress_RejectsPhantomSaving
#[tokio::test]
async fn external_client_rejects_non_shrinking_response() {
    use axum::{Router, body::Bytes, routing::post};
    async fn compress(_: Bytes) -> &'static str {
        r#"{"messages":[{"role":"user","content":"unchanged content"}],"tokens_saved":990}"#
    }
    let app = Router::new().route("/v1/compress", post(compress));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = HeadroomClient::new(
        &format!("http://{addr}"),
        "",
        ENGINE_EXTERNAL,
        crate::RTKConfig::default(),
    );
    let body = br#"{"messages":[{"role":"user","content":"unchanged content"}]}"#;
    let result = client
        .compress(
            body,
            "m",
            std::time::Duration::from_secs(1),
            "",
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!result.compressed);
    assert_eq!(result.body, body);
    server.abort();
}

// go: internal/headroom/client_test.go::TestCompress_AcceptsRealSaving
#[tokio::test]
async fn external_client_fails_open_on_empty_response_and_cancellation() {
    let client = HeadroomClient::new("", "", ENGINE_EXTERNAL, crate::RTKConfig::default());
    let body = b"bad json";
    assert!(
        !client
            .compress(
                body,
                "m",
                std::time::Duration::ZERO,
                "",
                &CancellationToken::new()
            )
            .await
            .unwrap()
            .compressed
    );
    let token = CancellationToken::new();
    token.cancel();
    assert!(
        client
            .compress(body, "m", std::time::Duration::ZERO, "", &token)
            .await
            .is_err()
    );
}

// go: internal/headroom/session_id_test.go::TestHeadroomClient_ForwardsSessionID
#[tokio::test]
async fn headroom_client_forwards_session_id() {
    use axum::{Router, body::Bytes, extract::State, routing::post};
    use std::sync::{Arc, Mutex};

    async fn compress(
        State(session): State<Arc<Mutex<String>>>,
        headers: axum::http::HeaderMap,
        _: Bytes,
    ) -> &'static str {
        *session.lock().expect("session lock") = headers
            .get("x-headroom-session-id")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        r#"{"messages":[{"role":"user","content":"short"}],"tokens_saved":80}"#
    }

    let seen = Arc::new(Mutex::new(String::new()));
    let app = Router::new()
        .route("/v1/compress", post(compress))
        .with_state(Arc::clone(&seen));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let server = tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    let client = HeadroomClient::new(
        &format!("http://{address}"),
        "",
        ENGINE_EXTERNAL,
        crate::RTKConfig::default(),
    );
    let result = client
        .compress(
            br#"{"messages":[{"role":"user","content":"some long prompt that needs compression"}],"model":"gpt-4"}"#,
            "gpt-4",
            std::time::Duration::from_secs(2),
            "session-xyz-123",
            &CancellationToken::new(),
        )
        .await
        .expect("compress");
    assert!(result.compressed);
    assert_eq!(*seen.lock().expect("session result"), "session-xyz-123");
    server.abort();
}

// go: internal/headroom/mcp_test.go::TestMCPCompress
#[test]
fn mcp_compress_returns_compressed_messages() {
    let messages =
        vec![json!({"role":"tool","tool_call_id":"c1","content":"test output line\n".repeat(200)})];
    let args = json!({"session_id":"s1","messages":messages});
    let body = json!({"jsonrpc":"2.0","id":"c1","method":"tools/call","params":{"name":"headroom_compress","arguments":args}}).to_string();
    let response =
        McpServer::new(None, Arc::new(MemoryStore::default())).handle("POST", body.as_bytes());
    assert_eq!(response.id, Some(json!("c1")));
    let result = response.result.expect("result");
    let text = result["content"][0]["text"].as_str().expect("text");
    let payload: serde_json::Value = serde_json::from_str(text).expect("compression JSON");
    assert_eq!(payload["compressed"], true);
    assert!(payload["tokens_saved"].as_u64().unwrap() > 0);
    assert_eq!(payload["messages"].as_array().unwrap().len(), 1);
}

// go: internal/headroom/mcp_test.go::TestMCPCompressFailOpen
#[test]
fn mcp_compress_fails_open_without_compressible_result() {
    let body = br#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"headroom_compress","arguments":{"session_id":"s1","messages":[{"role":"user","content":"short"}]}}}"#;
    let response = McpServer::new(None, Arc::new(MemoryStore::default())).handle("POST", body);
    assert!(response.error.is_none());
    let result = response.result.expect("result");
    let text = result["content"][0]["text"].as_str().expect("text");
    let payload: serde_json::Value = serde_json::from_str(text).expect("compression JSON");
    assert_eq!(payload["compressed"], false);
}

// go: internal/headroom/mcp_test.go::TestMCPStats
#[test]
fn mcp_stats_track_compressions_and_resource_snapshot() {
    let server = McpServer::new(None, Arc::new(MemoryStore::default()));
    let messages =
        json!([{"role":"tool","tool_call_id":"c1","content":"test output line\n".repeat(200)}]);
    let call = json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"headroom_compress","arguments":{"session_id":"s1","messages":messages}}}).to_string();
    server.handle("POST", call.as_bytes());
    let response = server.handle(
        "POST",
        br#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"headroom_stats"}}"#,
    );
    let result = response.result.expect("stats result");
    let text = result["content"][0]["text"].as_str().expect("stats text");
    let stats: serde_json::Value = serde_json::from_str(text).expect("stats JSON");
    assert_eq!(stats["compressions"], 1);
    assert!(stats["tokens_saved"].as_u64().unwrap() > 0);
    let response = server.handle("POST", br#"{"jsonrpc":"2.0","id":9,"method":"resources/read","params":{"uri":"headroom://stats"}}"#);
    let content = &response.result.expect("resource result")["contents"][0];
    assert_eq!(content["uri"], "headroom://stats");
    let resource: serde_json::Value =
        serde_json::from_str(content["text"].as_str().unwrap()).expect("resource stats");
    assert_eq!(resource["compressions"], 1);
}

// go: internal/headroom/client_native_test.go::TestHeadroomClient_NativeToolOutputCompression
#[test]
fn native_response_projection_commits_short_text_only() {
    let source = json!({"input":[{"type":"function_call","call_id":"c1","name":"shell","arguments":"{}"},{"type":"function_call_output","call_id":"c1","output":"long plain text result"}]});
    let projection = project_responses(&source).unwrap();
    let id = projection.messages[0]["tool_call_id"].as_str().unwrap();
    let replacement = [json!({"role":"tool","tool_call_id":id,"content":"short"})];
    let mut output = source.clone();
    assert!(apply_projected(&projection, &replacement, &mut output));
    assert_eq!(output["input"][1]["output"], "short");
}

// go: internal/headroom/mcp_test.go::TestMCPToolsList
#[test]
fn mcp_tools_list_includes_supported_tools() {
    let server = McpServer::new(None, Arc::new(MemoryStore::default()));
    let response = server.handle("POST", br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#);
    let result = response.result.unwrap();
    let tools = result["tools"].as_array().unwrap().clone();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["name"], "headroom_compress");
    assert_eq!(tools[1]["name"], "headroom_stats");
}

// go: internal/headroom/mcp_test.go::TestMCPErrors
#[test]
fn mcp_errors_report_unknown_method_and_tool() {
    let server = McpServer::new(None, Arc::new(MemoryStore::default()));
    assert_eq!(
        server
            .handle("POST", br#"{"jsonrpc":"2.0","id":1,"method":"bogus"}"#)
            .error
            .unwrap()
            .code,
        -32601
    );
    assert_eq!(
        server
            .handle(
                "POST",
                br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"missing"}}"#
            )
            .error
            .unwrap()
            .code,
        -32602
    );
}

// go: internal/headroom/mcp_test.go::TestMCPParseError
#[test]
fn mcp_parse_error_is_reported() {
    assert_eq!(
        McpServer::new(None, Arc::new(MemoryStore::default()))
            .handle("POST", b"{")
            .error
            .unwrap()
            .code,
        -32700
    );
}

// go: internal/headroom/mcp_test.go::TestMCPInitialize
#[test]
fn mcp_initialize_reports_protocol_version() {
    let response = McpServer::new(None, Arc::new(MemoryStore::default())).handle(
        "POST",
        br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
    );
    assert_eq!(
        response.result.unwrap()["protocolVersion"],
        headroom_mcp::PROTOCOL_VERSION
    );
}
