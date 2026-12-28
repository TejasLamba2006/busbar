use super::normalize;
use serde_json::json;
use sha2::Digest as _;
use super::request;

// go: internal/proxy/kiroidentity/kiroidentity_test.go::TestIDEVersion
#[test]
fn kiro_ide_version_matches_supported_client() {
    assert_eq!(super::IDE_VERSION, "1.4.154");
}

// go: internal/proxy/kiroidentity/kiroidentity_test.go::TestHeadersExact
#[test]
fn kiro_identity_headers_match_exact_client_strings() {
    let id = format!("{:x}", sha2::Sha256::digest(b"test-seed"));
    let suffix = format!("KiroIDE-1.4.154-{id}");
    for (client, expected_ua) in [
        ("streaming", format!("aws-sdk-js/1.0.0 ua/2.1 os/windows#10.0.26200 lang/js md/nodejs#22.21.1 api/codewhispererstreaming#1.0.0 m/E {suffix}")),
        ("runtime", format!("aws-sdk-js/1.0.0 ua/2.1 os/windows#10.0.26200 lang/js md/nodejs#22.21.1 api/codewhispererruntime#1.0.0 m/N,E {suffix}")),
    ] {
        let (ua, amz_ua) = request::identity_headers("test-seed", client);
        assert_eq!(ua, expected_ua, "{client} User-Agent");
        assert_eq!(amz_ua, format!("aws-sdk-js/1.0.0 {suffix}"), "{client} x-amz-user-agent");
    }
}

// go: internal/proxy/kiroidentity/kiroidentity_test.go::TestHeadersCarryVersionForAnyClient
#[test]
fn kiro_identity_headers_keep_version_for_unknown_client() {
    let (ua, amz_ua) = request::identity_headers("seed", "unknown-client");
    assert!(ua.contains("KiroIDE-1.4.154-"), "{ua}");
    assert!(amz_ua.contains("KiroIDE-1.4.154-"), "{amz_ua}");
}

// go: internal/proxy/kiroidentity/kiroidentity_test.go::TestMachineIDStableAndDistinct
#[test]
fn kiro_machine_id_is_stable_and_distinct() {
    let first = request::identity_headers("same-seed", "streaming").0;
    let again = request::identity_headers("same-seed", "streaming").0;
    let other = request::identity_headers("other-seed", "streaming").0;
    let machine_id = first.rsplit_once("KiroIDE-1.4.154-").unwrap().1;
    assert_eq!(first, again);
    assert_eq!(machine_id.len(), 64);
    assert_ne!(machine_id, other.rsplit_once("KiroIDE-1.4.154-").unwrap().1);
}

// go: internal/proxy/executor/kiro_normalize_test.go::TestKiroUpstreamBody_NormalizesAnthropicSnapshotId
#[test]
fn go_kiro_upstream_body_normalizes_snapshot_model() {
    let input =
        json!({"model":"claude-sonnet-4-5-20250929","messages":[{"role":"user","content":"hi"}]});
    let model = normalize::clean_model(input["model"].as_str().unwrap());
    let normalized = normalize::normalize_model(&model);
    assert_eq!(normalized, "claude-sonnet-4.5");
    let mut output = busbar_translator::gemini::kiro::openai_to_kiro(
        &input,
        &busbar_translator::gemini::kiro::KiroTranslateOptions {
            model: normalized,
            ..Default::default()
        },
    )
    .expect("Kiro request translation");
    normalize::clean_body(&mut output);
    let encoded = serde_json::to_string(&output).expect("Kiro request JSON");
    assert!(output.get("conversationState").is_some());
    assert!(encoded.contains("\"modelId\":\"claude-sonnet-4.5\""));
    assert!(!encoded.contains("20250929"));
}
