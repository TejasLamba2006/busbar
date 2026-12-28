//! Batch of ported Go tests.

use busbar_chat::usage_log::{DetailTokens, LogContext, UsageLogInfo};
use busbar_chat::resolution::resolve_model_for_request;
use busbar_db::repo::{CreateApiKeyParams, RequestMemo};
use busbar_core::Usage;
use busbar_policy::constants::MAX_MESSAGE_CONTENT_LEN;
use serde_json::{Value, json};
use sha2::Digest;

use crate::common::{Fixture, Reply, call, chat, fixture, spawn_mock};

/// Assembled from two literals so the file never carries a whole credential shape.
fn pasted_key() -> String {
    ["sk-", "ant-api03-1234567890abcdefghijklmnop"].concat()
}

/// Deterministic base64 stand-in for image bytes: a full-period LCG over the alphabet, so every
/// 64-character window is distinct and a recurring probe cannot fake a leak (Go
/// `syntheticImageBase64`).
fn synthetic_image_base64(len: usize) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut state = 0x9e37_79b9_u32;
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            char::from(ALPHABET[(state >> 26) as usize])
        })
        .collect()
}

/// Whether a stored payload carries base64 beyond the 64-character head an image reference may
/// keep (Go `storedPayloadLeaksBase64`): every string holding a reference is decoded and compared
/// against the original image.
fn image_ref_leaks(payload: &Value, b64: &str) -> bool {
    match payload {
        Value::String(text) => {
            let Some(anchor) = text.find("\"_omniroute_image_ref\"") else { return false };
            let Some(start) = text[..anchor].rfind('{') else { return false };
            let Ok(reference) = serde_json::from_str::<Value>(&text[start..]) else { return false };
            let head = reference["head"].as_str().unwrap_or_default();
            if head.len() > 64 {
                return true;
            }
            // Only the characters after the data-url prefix may appear; anything past them leaks.
            let kept = head.len().saturating_sub("data:image/png;base64,".len());
            text[start..].contains(&b64[kept..])
        }
        Value::Array(items) => items.iter().any(|item| image_ref_leaks(item, b64)),
        Value::Object(map) => map.values().any(|item| image_ref_leaks(item, b64)),
        _ => false,
    }
}

/// One real logging pass over a request body: the `requestDetails` row text the Recent Requests tab
/// would persist (Go `storedDetailData`).
fn stored_detail(messages: Value) -> String {
    let f = fixture();
    let request = json!({"model": "gpt-test", "messages": messages});
    let info = UsageLogInfo {
        provider: "openai".into(),
        model: "gpt-test".into(),
        connection_id: "conn-1".into(),
        endpoint: "/v1/chat/completions".into(),
        ..UsageLogInfo::default()
    };
    let usage = Usage { prompt_tokens: 7, completion_tokens: 3, ..Usage::default() };
    f.state.log_usage(&LogContext::default(), &info, &usage, 42, request.to_string().as_bytes(), "", 0);
    f.scalar_text("SELECT CAST(data AS TEXT) FROM requestDetails WHERE status = 'success'")
        .expect("stored request detail")
}

/// A user message carrying a pasted credential, as the logging tests send it.
fn pasted_key_request() -> String {
    json!({"model":"gpt-test","messages":[{"role":"user","content":format!("Authorization: {}", pasted_key())}]}).to_string()
}

fn log_info() -> UsageLogInfo {
    UsageLogInfo {
        provider: "openai".into(),
        model: "gpt-test".into(),
        connection_id: "conn-1".into(),
        endpoint: "/v1/chat/completions".into(),
        ..UsageLogInfo::default()
    }
}

fn bad_gateway() -> busbar_core::Error {
    busbar_core::Error::Upstream { status: 502, body: r#"{"error":{"message":"boom"}}"#.into() }
}

/// A gateway whose requests carry the key the server's middleware would have authenticated.
fn keyed_app(f: &Fixture) -> axum::Router {
    f.repo
        .create_api_key(CreateApiKeyParams {
            id: "1".into(),
            key: "test-api-key".into(),
            name: Some("Test Key".into()),
            machine_id: None,
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("create key");
    let key = f.repo.get_api_key_by_id("1").expect("read key").expect("key row");
    f.app().layer(axum::Extension(busbar_auth::AuthenticatedApiKey(key)))
}

// go: internal/handlers/chat/request_detail_tokens_test.go::TestRequestDetailTokensKeepsTheStoredShape
#[test]
fn request_detail_tokens_keep_the_stored_shape() {
    // The stored bytes, not a parsed view of them: the member order is part of the shape.
    let base = serde_json::to_string(&DetailTokens { prompt_tokens: 12_000, completion_tokens: 3_500, ..DetailTokens::default() }).expect("base tokens");
    assert_eq!(base, concat!(
        r#"{"prompt_tokens":12000,"completion_tokens":3500,"cached_tokens":0,"#,
        r#""cache_creation_input_tokens":0,"reasoning_tokens":0}"#
    ));
    let full = serde_json::to_string(&DetailTokens {
        prompt_tokens: 10, completion_tokens: 2, cached_tokens: 1,
        cache_creation_input_tokens: 3, reasoning_tokens: 4,
        cache_creation_5m_input_tokens: 5, cache_creation_1h_input_tokens: 6,
        original_input_tokens: 7, compressed_input_tokens: 8, saved_tokens: 9,
        saved_percent: 10,
    }).expect("full tokens");
    assert_eq!(full, concat!(
        r#"{"prompt_tokens":10,"completion_tokens":2,"cached_tokens":1,"#,
        r#""cache_creation_input_tokens":3,"reasoning_tokens":4,"#,
        r#""cache_creation_5m_input_tokens":5,"cache_creation_1h_input_tokens":6,"#,
        r#""original_input_tokens":7,"compressed_input_tokens":8,"saved_tokens":9,"#,
        r#""saved_percent":10}"#
    ));
    // The optional keys vanish at zero: a "cleanup" of the skip rule would fill every stored row.
    for key in ["cache_creation_5m_input_tokens", "cache_creation_1h_input_tokens", "original_input_tokens", "compressed_input_tokens", "saved_tokens", "saved_percent"] {
        assert!(!base.contains(key), "zero optional key {key} stayed: {base}");
    }
}

// go: internal/handlers/chat/request_detail_image_compaction_test.go::TestStoredDetailCompactsOversizedImage
#[test]
fn stored_request_detail_compacts_an_image_block_and_keeps_adjacent_text() {
    let b64 = synthetic_image_base64(MAX_MESSAGE_CONTENT_LEN + 2000);
    let data = stored_detail(json!([{"role":"user","content":[
        {"type":"text","text":"look at this"},
        {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{b64}")}}
    ]}]));
    assert!(data.contains("_omniroute_image_ref"), "stored detail carries no image reference: {data}");
    let row: Value = serde_json::from_str(&data).expect("stored detail JSON");
    assert!(!image_ref_leaks(&row, &b64), "stored detail retained raw base64 image bytes: {data}");
    // The reference describes the whole image, not the fragment the message truncation leaves.
    let text = row["request"]["messages"][0]["content"].as_str().expect("message content");
    let anchor = text.find("\"_omniroute_image_ref\"").expect("message content carries no image reference");
    let start = text[..anchor].rfind('{').expect("reference start");
    let reference: Value = serde_json::from_str(&text[start..]).expect("image reference JSON");
    assert_eq!(reference["base64Bytes"], b64.len());
    assert_eq!(reference["sha256"], &hex::encode(sha2::Sha256::digest(b64.as_bytes()))[..16]);
    assert!(data.contains("look at this"), "stored detail lost the text block beside the image: {data}");
}

// go: internal/handlers/chat/request_detail_image_compaction_test.go::TestStoredDetailKeepsOrdinaryTruncation
#[test]
fn stored_detail_keeps_ordinary_truncation_and_small_images_inline() {
    let small = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB";
    let pdf = format!("data:application/pdf;base64,{}", synthetic_image_base64(MAX_MESSAGE_CONTENT_LEN + 1000));
    let data = stored_detail(json!([
        {"role":"user","content":"z".repeat(MAX_MESSAGE_CONTENT_LEN + 1000)},
        {"role":"user","content":pdf},
        {"role":"user","content":small},
    ]));
    assert!(!data.contains("_omniroute_image_ref"), "a non-image oversize value was compacted: {data}");
    assert!(data.contains(&"z".repeat(MAX_MESSAGE_CONTENT_LEN)), "ordinary text lost its truncation: {data}");
    assert!(!data.contains(&"z".repeat(MAX_MESSAGE_CONTENT_LEN + 1)), "ordinary text was not truncated: {data}");
    assert!(data.contains(small), "small inline image was altered: {data}");
}

// go: internal/handlers/chat/request_detail_image_compaction_test.go::TestStoredDetailMasksCredentialBesideImage
#[test]
fn stored_detail_masks_credentials_without_losing_compacted_image_reference() {
    let b64 = synthetic_image_base64(MAX_MESSAGE_CONTENT_LEN + 2000);
    let secret = pasted_key();
    let data = stored_detail(json!([
        {"role":"user","content":format!("Authorization: {secret}")},
        {"role":"user","content":[{"type":"image_url","image_url":{"url":format!("data:image/png;base64,{b64}")}}]},
    ]));
    assert!(!data.contains(&secret), "stored detail kept the pasted credential in the clear: {data}");
    assert!(data.contains("[REDACTED]"), "stored detail carries no mask where the credential was: {data}");
    assert!(data.contains("_omniroute_image_ref"), "stored detail lost the image reference: {data}");
    let row: Value = serde_json::from_str(&data).expect("stored detail JSON");
    assert!(!image_ref_leaks(&row, &b64), "stored detail retained raw base64 image bytes: {data}");
}

// go: internal/handlers/chat/request_detail_redaction_test.go::TestSuccessDetailMasksPastedCredential
#[test]
fn success_detail_masks_pasted_credential() {
    let f = fixture();
    let usage = Usage { prompt_tokens: 7, completion_tokens: 3, ..Usage::default() };
    f.state.log_usage(&LogContext::default(), &log_info(), &usage, 42, pasted_key_request().as_bytes(), "", 0);
    let data = f.scalar_text("SELECT CAST(data AS TEXT) FROM requestDetails WHERE status = 'success'").expect("success detail");
    assert!(!data.contains(&pasted_key()), "success requestDetails stored the pasted credential in the clear: {data}");
    assert!(data.contains("[REDACTED]"), "success requestDetails carries no mask where the credential was: {data}");
}

// go: internal/handlers/chat/request_detail_redaction_test.go::TestFailureDetailMasksPastedCredential
#[test]
fn failure_detail_masks_pasted_credential() {
    let f = fixture();
    let usage = Usage { prompt_tokens: 7, ..Usage::default() };
    f.state.log_failure(&LogContext::default(), &log_info(), &usage, &bad_gateway(), 42, pasted_key_request().as_bytes(), "");
    let data = f.scalar_text("SELECT CAST(data AS TEXT) FROM requestDetails WHERE status = 'error'").expect("failure detail");
    assert!(!data.contains(&pasted_key()), "failure requestDetails stored the pasted credential in the clear: {data}");
    assert!(data.contains("[REDACTED]"), "failure requestDetails carries no mask where the credential was: {data}");
}

// go: internal/handlers/chat/request_detail_redaction_test.go::TestSuccessDetailSkippedUnderErrorsOnly
#[test]
fn success_detail_skipped_under_errors_only() {
    let f = fixture();
    f.raw_settings(r#"{"observabilityMode":"errors_only"}"#);
    let usage = Usage { prompt_tokens: 7, completion_tokens: 3, ..Usage::default() };
    f.state.log_usage(&LogContext::default(), &log_info(), &usage, 42, pasted_key_request().as_bytes(), "", 0);
    assert_eq!(f.scalar_int("SELECT COUNT(*) FROM requestDetails"), 0, "errors_only success wrote a detail row");
}

// go: internal/handlers/chat/request_detail_redaction_test.go::TestFailureDetailSkippedWhenObservabilityOff
#[test]
fn failure_detail_skipped_when_observability_off() {
    let f = fixture();
    f.raw_settings(r#"{"observabilityMode":"off"}"#);
    let usage = Usage { prompt_tokens: 7, ..Usage::default() };
    f.state.log_failure(&LogContext::default(), &log_info(), &usage, &bad_gateway(), 42, pasted_key_request().as_bytes(), "");
    assert_eq!(f.scalar_int("SELECT COUNT(*) FROM requestDetails"), 0, "observability off wrote a detail row");
}

// go: internal/handlers/chat/request_reads_test.go::TestResolveModelForRequestMemoHit
#[test]
fn a_second_resolution_on_the_same_request_is_a_memo_hit_and_a_copy() {
    let f = fixture();
    f.insert_conn("deepseek", "c08-memo-hit", 0, "{}");
    f.combo("c08-request-memo", &["deepseek/deepseek-chat"], "fallback");
    let memo = RequestMemo::new();
    let first = resolve_model_for_request(&f.state, "deepseek/deepseek-chat", &memo).expect("first resolution");
    let scans = f.db.reads(busbar_db::ReadKind::ProviderNodes);
    let second = resolve_model_for_request(&f.state, "deepseek/deepseek-chat", &memo).expect("memoized resolution");
    assert_eq!(f.db.reads(busbar_db::ReadKind::ProviderNodes) - scans, 0, "a memoized resolution re-scanned providerNodes");
    assert_eq!((&second.provider, &second.model), (&first.provider, &first.model));
    // A caller replacing a field must not poison the next caller of the same request.
    let mut combo = resolve_model_for_request(&f.state, "c08-request-memo", &memo).expect("combo resolution");
    combo.combo_models[0] = "tampered/model".into();
    let again = resolve_model_for_request(&f.state, "c08-request-memo", &memo).expect("memoized combo");
    assert_eq!(again.combo_models, ["deepseek/deepseek-chat"]);
    // The next request resolves again instead of reading this one's memo.
    resolve_model_for_request(&f.state, "deepseek/deepseek-chat", &RequestMemo::new()).expect("fresh request");
    assert_eq!(f.db.reads(busbar_db::ReadKind::ProviderNodes) - scans, 1, "a fresh request must scan once");
}

/// What one request paid in database reads (the Go test's counting driver).
struct Reads {
    settings: u64,
    nodes: u64,
    lists: u64,
    availability: u64,
}

/// One chat request through a gateway whose caller carries a key (Go `runOneChatRequestModel`),
/// counted until the usage writer drained.
async fn one_request(model: &str, combo: bool) -> Reads {
    let upstream = spawn_mock(|_, _| Reply::ok("done")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "c08-reads-deepseek", 0, &upstream.url);
    if combo {
        f.combo("my-combo", &["deepseek/deepseek-chat"], "fallback");
    }
    let app = keyed_app(&f);
    f.flush();
    let read = |kind| f.db.reads(kind);
    let before = [
        read(busbar_db::ReadKind::SettingsRow),
        read(busbar_db::ReadKind::ProviderNodes),
        read(busbar_db::ReadKind::ProviderConnections),
        read(busbar_db::ReadKind::ProviderAvailability),
    ];
    let (status, _, body) = call(&app, "/chat/completions", &chat(model)).await;
    assert_eq!(status, 200, "{model}: {body}");
    f.flush();
    Reads {
        settings: read(busbar_db::ReadKind::SettingsRow) - before[0],
        nodes: read(busbar_db::ReadKind::ProviderNodes) - before[1],
        lists: read(busbar_db::ReadKind::ProviderConnections) - before[2],
        availability: read(busbar_db::ReadKind::ProviderAvailability) - before[3],
    }
}

// go: internal/handlers/chat/request_reads_test.go::TestRequestReadsSettingsRowOncePerRequest
// go: internal/handlers/chat/request_settings_test.go::TestRequestPathHelpersShareOneSettingsRead
#[tokio::test]
async fn one_chat_request_reads_the_settings_row_once() {
    let reads = one_request("deepseek/deepseek-chat", false).await;
    assert_eq!(reads.settings, 1, "one request read the settings row more than once");
}

// go: internal/handlers/chat/request_reads_test.go::TestRequestReadsResolvesModelOncePerRequest
#[tokio::test]
async fn one_chat_request_scans_provider_nodes_once() {
    let reads = one_request("deepseek/deepseek-chat", false).await;
    assert_eq!(reads.nodes, 1, "the access gate and the dispatcher must share one resolution");
}

// go: internal/handlers/chat/request_reads_test.go::TestRequestReadsComboSettingsRowOncePerRequest
#[tokio::test]
async fn one_combo_request_reads_the_settings_row_once() {
    let reads = one_request("my-combo", true).await;
    assert_eq!(reads.settings, 1, "one combo request read the settings row more than once");
}

// go: internal/handlers/chat/request_reads_test.go::TestRequestReadsConnectionListOncePerProvider
#[tokio::test]
async fn one_request_reads_each_providers_connection_list_once() {
    // A bare model walks the probes (openai, anthropic, then the seeded deepseek); a prefixed one
    // resolves straight to its provider. Exact counts, not bounds.
    for (model, lists) in [("deepseek/deepseek-chat", 1), ("gpt-4o-mini", 3), ("openai", 3)] {
        let reads = one_request(model, false).await;
        assert_eq!(reads.lists, lists, "{model}: connection list reads");
        assert_eq!(reads.availability, 1, "{model}: availability probes");
    }
}

// go: internal/handlers/chat/request_reads_test.go::TestProviderConnectionsForRequestMemoizes
#[test]
fn request_connections_memoize_provider_and_active_filter() {
    let f = fixture();
    f.insert_conn("memo-provider", "memo-one", 0, "{}");
    let memo = RequestMemo::new();
    let before = f.db.reads(busbar_db::ReadKind::ProviderConnections);
    assert_eq!(f.repo.provider_connections_for_request(&memo, "memo-provider", true).expect("active read").len(), 1);
    assert_eq!(f.repo.provider_connections_for_request(&memo, "memo-provider", true).expect("memo read").len(), 1);
    assert_eq!(f.db.reads(busbar_db::ReadKind::ProviderConnections) - before, 1);
    assert_eq!(f.repo.provider_connections_for_request(&memo, "memo-provider", false).expect("all connections").len(), 1);
    assert_eq!(f.db.reads(busbar_db::ReadKind::ProviderConnections) - before, 2);
}

// go: internal/handlers/chat/request_reads_test.go::TestProviderConnectionsForRequestHandsOutCopies
#[test]
fn request_connections_memo_hands_out_independent_copies() {
    let f = fixture();
    f.insert_conn("memo-copy-provider", "memo-copy", 0, "{}");
    let memo = RequestMemo::new();
    let mut first = f.repo.provider_connections_for_request(&memo, "memo-copy-provider", true).expect("first read");
    first[0].last_used_at = Some("2099-01-01T00:00:00Z".into());
    first[0].consecutive_use_count = Some(7);
    let second = f.repo.provider_connections_for_request(&memo, "memo-copy-provider", true).expect("second read");
    assert_ne!(second[0].last_used_at.as_deref(), Some("2099-01-01T00:00:00Z"));
    assert_ne!(second[0].consecutive_use_count, Some(7));
}

// go: internal/handlers/chat/request_reads_test.go::TestProviderConnectionsMemoDoesNotOutliveRequest
#[test]
fn request_connections_memo_does_not_outlive_request() {
    let f = fixture();
    f.insert_conn("memo-fresh-provider", "memo-old", 0, "{}");
    let before = f.db.reads(busbar_db::ReadKind::ProviderConnections);
    assert_eq!(f.repo.provider_connections_for_request(&RequestMemo::new(), "memo-fresh-provider", true).expect("first request").len(), 1);
    f.insert_conn("memo-fresh-provider", "memo-new", 1, "{}");
    assert_eq!(f.repo.provider_connections_for_request(&RequestMemo::new(), "memo-fresh-provider", true).expect("fresh request").len(), 2);
    assert_eq!(f.db.reads(busbar_db::ReadKind::ProviderConnections) - before, 2);
}

// go: internal/handlers/chat/request_reads_test.go::TestWithRequestConnectionsIsIdempotent
#[test]
fn cloned_request_memo_keeps_connection_cache() {
    let f = fixture();
    f.insert_conn("memo-clone-provider", "memo-clone", 0, "{}");
    let memo = RequestMemo::new();
    let before = f.db.reads(busbar_db::ReadKind::ProviderConnections);
    f.repo.provider_connections_for_request(&memo, "memo-clone-provider", true).expect("first read");
    f.repo.provider_connections_for_request(&memo.clone(), "memo-clone-provider", true).expect("cloned memo read");
    assert_eq!(f.db.reads(busbar_db::ReadKind::ProviderConnections) - before, 1);
}

// go: internal/handlers/chat/request_settings_test.go::TestSettingsHolderDoesNotOutliveTheRequest
// go: internal/handlers/chat/request_reads_test.go::TestRequestMemosDoNotOutliveTheRequest
#[test]
fn settings_for_request_sees_updates_after_new_request() {
    let f = fixture();
    f.raw_settings(r#"{"requireLogin":true}"#);
    let before = f.db.reads(busbar_db::ReadKind::SettingsRow);
    assert!(f.repo.settings_for_request(&RequestMemo::new()).expect("first request settings").require_login);
    f.raw_settings(r#"{"requireLogin":false}"#);
    assert!(!f.repo.settings_for_request(&RequestMemo::new()).expect("next request settings").require_login);
    assert_eq!(f.db.reads(busbar_db::ReadKind::SettingsRow) - before, 2);
}
#[test]
fn typed_and_raw_request_settings_share_one_read() {
    let f = fixture();
    let memo = RequestMemo::new();
    let before = f.db.reads(busbar_db::ReadKind::SettingsRow);
    f.repo.settings_for_request(&memo).expect("typed settings");
    f.repo.settings_raw_for_request(&memo).expect("raw settings");
    assert_eq!(f.db.reads(busbar_db::ReadKind::SettingsRow) - before, 1);
}

// go: internal/handlers/chat/request_reads_test.go::TestWithRequestSettingsIsIdempotent
#[test]
fn cloned_request_memo_keeps_settings_cache() {
    let f = fixture();
    f.raw_settings(r#"{"requireLogin":true}"#);
    let memo = RequestMemo::new();
    let before = f.db.reads(busbar_db::ReadKind::SettingsRow);
    assert!(f.repo.settings_for_request(&memo).expect("settings").require_login);
    assert!(f.repo.settings_for_request(&memo.clone()).expect("cloned settings").require_login);
    assert_eq!(f.db.reads(busbar_db::ReadKind::SettingsRow) - before, 1);
}

// go: internal/handlers/chat/settings_shared_reader_test.go::TestSettingsForRequestHandsOutTheSharedValue
#[test]
fn request_settings_are_handed_out_as_the_shared_value_not_a_copy() {
    let f = fixture();
    let memo = RequestMemo::new();
    let first = f.repo.settings_for_request(&memo).expect("settings");
    let second = f.repo.settings_for_request(&memo.clone()).expect("settings again");
    assert!(std::sync::Arc::ptr_eq(&first, &second), "every reader pays a deep copy it never writes to");
}

// go: internal/handlers/chat/request_settings_test.go::TestSettingsForRequestSurvivesAnUnreadableRow
#[test]
fn request_settings_return_none_when_storage_is_unreadable() {
    let f = fixture();
    f.db.with(|conn| {
        conn.execute("DROP TABLE settings", []).map_err(|error| busbar_core::Error::Internal(error.to_string()))?;
        Ok(())
    }).expect("drop settings table");
    assert!(f.repo.settings_for_request(&RequestMemo::new()).is_none());
    assert_eq!(f.state.total_request_timeout(&RequestMemo::new()), None);
    assert!(busbar_chat::usage_log::should_log_request_detail(None, false));
}

// go: internal/handlers/chat/request_reads_test.go::TestProviderAvailableForRequestMemoizes
#[test]
fn request_provider_availability_is_cached_per_provider_and_model() {
    let f = fixture();
    f.insert_conn("availability-c08", "availability-lock", 0, r#"{"modelLock_locked":"2099-01-01T00:00:00Z"}"#);
    let memo = RequestMemo::new();
    let before = f.db.reads(busbar_db::ReadKind::ProviderAvailability);
    let first = f.repo.provider_available_for_request(&memo, "availability-c08", "locked");
    let second = f.repo.provider_available_for_request(&memo, "availability-c08", "locked");
    assert!(!first);
    assert_eq!(second, first);
    assert_eq!(f.db.reads(busbar_db::ReadKind::ProviderAvailability) - before, 1);
    assert!(f.repo.provider_available_for_request(&memo, "availability-c08", "unlocked"));
    assert_eq!(f.db.reads(busbar_db::ReadKind::ProviderAvailability) - before, 2);
}
// go: internal/handlers/chat/request_reads_test.go::TestProviderConnectionsForRequestConcurrentDistinctKeysNoRace
#[test]
fn concurrent_distinct_connection_memo_misses_are_independent() {
    let f = fixture();
    let memo = RequestMemo::new();
    let before = f.db.reads(busbar_db::ReadKind::ProviderConnections);
    let start = std::sync::Arc::new(std::sync::Barrier::new(64));
    let threads = (0..64).map(|index| {
        let repo = f.repo.clone();
        let memo = memo.clone();
        let start = start.clone();
        std::thread::spawn(move || {
            start.wait();
            let provider = format!("concurrent-provider-{index}");
            repo.provider_connections_for_request(&memo, &provider, true)
                .expect("concurrent connection read")
        })
    }).collect::<Vec<_>>();
    for thread in threads {
        assert!(thread.join().expect("worker thread").is_empty());
    }
    assert_eq!(f.db.reads(busbar_db::ReadKind::ProviderConnections) - before, 64);
}




