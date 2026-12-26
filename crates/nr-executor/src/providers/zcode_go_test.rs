use super::*;

// --- zcode_envelope_test.go ---------------------------------------------------------------

// go: internal/proxy/executor/zcode_envelope_test.go::TestZcodeEnvelopeError_mapsDrainCodesToAccountScopedStatuses
#[test]
fn go_zcode_envelope_error_maps_drain_codes_to_account_scoped_statuses() {
    for (name, body, want) in [
        (
            "quota exhausted 1005",
            r#"{"code":1005,"msg":"exceed quota limit","logid":"x"}"#,
            429,
        ),
        (
            "grant spent 1113",
            r#"{"code":1113,"msg":"Insufficient balance or no resource package"}"#,
            429,
        ),
        (
            "model concurrency 3009",
            r#"{"code":3009,"msg":"model concurrency limit exceeded"}"#,
            429,
        ),
        (
            "account concurrency 3008",
            r#"{"code":3008,"msg":"user concurrency limit exceeded"}"#,
            429,
        ),
        (
            "identity gate 3012",
            r#"{"code":3012,"msg":"request has been blocked due to unusual activity."}"#,
            403,
        ),
    ] {
        let (status, is_error) = envelope_error(200, body.as_bytes());
        assert!(is_error, "{name}: envelope not detected as an error");
        assert_eq!(status, want, "{name}");
    }
}

// go: internal/proxy/executor/zcode_envelope_test.go::TestZcodeEnvelopeError_passesThroughRealResponses
#[test]
fn go_zcode_envelope_error_passes_through_real_responses() {
    let body = r#"{"id":"msg_1","type":"message","content":[{"type":"text","text":"PONG"}]}"#;
    let (status, is_error) = envelope_error(200, body.as_bytes());
    assert!(
        !is_error,
        "a real completion was reported as an error (status {status})"
    );
    // A 429 stays an error for the caller, and the concurrency code is what the retry consumes.
    let concurrency = r#"{"code":3009,"msg":"model concurrency limit exceeded"}"#;
    assert!(envelope_error(429, concurrency.as_bytes()).1);
    assert!(is_concurrency_envelope(concurrency.as_bytes()));
    assert!(!is_concurrency_envelope(br#"{"code":3008}"#));
}

// go: internal/proxy/executor/zcode_envelope_test.go::TestZcodeEnvelopeError_reportsBareAckAsUpstreamFailure
#[test]
fn go_zcode_envelope_error_reports_bare_ack_as_upstream_failure() {
    let ack = br#"{"code":0,"msg":"","logid":"20261127164602aaf9208f5089c6fe9ba4"}"#;
    let (status, is_error) = envelope_error(200, ack);
    assert!(is_error, "bare ACK was not reported as an error");
    assert_eq!(status, 502);
    assert!(is_bare_ack(ack));
    let rendered: Value =
        serde_json::from_slice(&ack_error_body(ack)).expect("rendered error body is JSON");
    assert_eq!(rendered["error"]["code"], 502);
    assert!(
        rendered["error"]["message"]
            .as_str()
            .unwrap()
            .contains("without returning a completion"),
        "{rendered}"
    );
    assert!(
        !rendered["upstream_body"]["logid"]
            .as_str()
            .unwrap_or_default()
            .is_empty()
    );
}

// go: internal/proxy/executor/zcode_envelope_test.go::TestZcodeIsBareAck_excludesRealResponses
#[test]
fn go_zcode_is_bare_ack_excludes_real_responses() {
    for body in [
        r#"{"id":"msg_1","type":"message","content":[{"type":"text","text":"PONG"}]}"#,
        r#"{"code":1005,"msg":"exceed quota limit","logid":"x"}"#,
        r#"{"code":0,"msg":"success","logid":"x","data":{"answer":"hi"}}"#,
        r#"{"code":0,"msg":"","logid":"x","content":[{"type":"text","text":"hi"}]}"#,
        r#"{"code":0,"msg":""}"#,
        "not json",
    ] {
        assert!(
            !is_bare_ack(body.as_bytes()),
            "real response misclassified as a bare ACK: {body}"
        );
    }
    assert!(
        is_bare_ack(br#"{"code":"0","msg":"","logid":"x"}"#),
        "string-shaped code 0 must also be a bare ACK"
    );
}

// go: internal/proxy/executor/zcode_envelope_test.go::TestZcodePlanRequestHeadersArePinnedToCurrentClient
#[test]
fn go_zcode_plan_request_headers_are_pinned_to_current_client() {
    assert_eq!(APP_VERSION, "4.2.1");
    assert_eq!(app_ver(), "4.2.1");
    assert_eq!(sdk_user_agent(), "ZCode/4.2.1");
    let headers = llm_headers("s", "r", "tr", "q", "dev-mid-1");
    assert_eq!(headers["x-zcode-app-version"], "4.2.1");
    assert_eq!(headers["user-agent"], "ZCode/4.2.1");
    assert_eq!(headers["x-device-mid"], "dev-mid-1");
    // A literal "unknown" os version is a value no client emits: absent without an override.
    assert!(
        !headers.contains_key("x-os-version"),
        "{:?}",
        headers.get("x-os-version")
    );
}

// go: internal/proxy/executor/zcode_envelope_test.go::TestZcodePlatformAndOSCategoryMapping
#[test]
fn go_zcode_platform_and_os_category_mapping() {
    for (os, arch, platform, category) in [
        ("windows", "amd64", "win32-x64", "windows"),
        ("windows", "386", "win32-ia32", "windows"),
        ("darwin", "arm64", "darwin-arm64", "macos"),
        ("darwin", "amd64", "darwin-x64", "macos"),
        ("linux", "amd64", "linux-x64", "linux"),
    ] {
        assert_eq!(platform_for(os, arch), platform, "{os}/{arch}");
        assert_eq!(os_category_for(os), category, "{os}");
    }
}

// --- zcode_identity_test.go ---------------------------------------------------------------------

// go: internal/proxy/executor/zcode_identity_test.go::TestZcodeIdentityAssetParses
#[test]
fn go_zcode_identity_asset_parses() {
    assert_eq!(
        identity_error(),
        None,
        "embedded identity asset did not decode"
    );
    let asset = identity_values();
    for (name, value) in [
        ("cliPrefix", &asset.cli_prefix),
        ("stablePrefix", &asset.stable_prefix),
        ("anthropicVersion", &asset.anthropic_version),
        ("sdkUserAgent", &asset.sdk_user_agent),
    ] {
        assert!(!value.trim().is_empty(), "{name}: field decoded empty");
    }
    // The stable prefix starts with a newline by design; the gateway compares it byte-exact.
    assert!(asset.stable_prefix.starts_with('\n'));
}

// go: internal/proxy/executor/zcode_identity_test.go::TestZcodeIdentityDecodeIsCached
#[test]
fn go_zcode_identity_decode_is_cached() {
    assert_eq!(identity_error(), None);
    assert_eq!(
        identity_error(),
        None,
        "second decode reported an error after a successful first"
    );
    assert_eq!(identity_values(), identity_values());
}

// go: internal/proxy/executor/zcode_identity_test.go::TestZcodeSystemBlocksCarryAssetPrefixes
#[test]
fn go_zcode_system_blocks_carry_asset_prefixes() {
    let asset = identity_values();
    let blocks = system_blocks(Some(&json!("client system text")));
    assert_eq!(blocks.len(), 3);
    let want = [
        asset.cli_prefix.as_str(),
        asset.stable_prefix.as_str(),
        "\n\nclient system text",
    ];
    for (index, text) in want.iter().enumerate() {
        assert_eq!(
            blocks[index]["text"], *text,
            "block {index} text does not match the expected prefix"
        );
    }
    for index in [1, 2] {
        assert!(
            blocks[index].get("cache_control").is_some(),
            "block {index} carries no cache_control"
        );
    }
    assert!(
        blocks[0].get("cache_control").is_none(),
        "block 0 must not carry cache_control"
    );
}

// go: internal/proxy/executor/zcode_identity_test.go::TestZcodeIdentityAssetIgnoresUnknownKeys
#[test]
fn go_zcode_identity_asset_ignores_unknown_keys() {
    let asset: IdentityAsset = serde_json::from_str(
        r#"{"cliPrefix":"a","stablePrefix":"\nb","newFieldFromAFutureCapture":"x"}"#,
    )
    .expect("decode rejected an unknown key");
    assert_eq!(
        (asset.cli_prefix.as_str(), asset.stable_prefix.as_str()),
        ("a", "\nb")
    );
}

// --- zcode_stealth_test.go ------------------------------------------------------------------------

// go: internal/proxy/executor/zcode_stealth_test.go::TestZcodeUsesStealth
#[test]
fn go_zcode_uses_stealth() {
    assert!(
        uses_stealth(
            "https://zcode.z.ai/api/v1/zcode-plan/anthropic/v1/messages",
            false
        ),
        "plan gateway https"
    );
    assert!(
        !uses_stealth("http://127.0.0.1:18099/messages", false),
        "local mock http"
    );
    assert!(
        !uses_stealth(
            "https://zcode.z.ai/api/v1/zcode-plan/anthropic/v1/messages",
            true
        ),
        "relay owns the dial"
    );
}

#[test]
fn zcode_headers_go_out_lower_cased_and_sorted() {
    let headers: HashMap<String, String> = [
        ("X-ZCode-Agent", "glm"),
        ("user-agent", "ZCode/4.2.1"),
        ("Authorization", "Bearer x"),
        ("anthropic-beta", "b"),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value.to_owned()))
    .collect();
    let names: Vec<String> = header_pairs(&headers).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["anthropic-beta", "authorization", "user-agent", "x-zcode-agent"]);
}

// --- zcode.go behaviour not covered by a Go unit test ------------------------------------------------

#[test]
fn zcode_session_id_is_stable_per_conversation_and_seed() {
    let a = session_id("conversation", "seed-a");
    assert_eq!(a, session_id("conversation", "seed-a"));
    assert_ne!(a, session_id("conversation", "seed-b"));
    assert!(
        a.starts_with("session_") && a.len() == "session_".len() + 32,
        "{a}"
    );
    assert_ne!(
        session_id("", ""),
        session_id("", ""),
        "no conversation key mints a random session"
    );
}
