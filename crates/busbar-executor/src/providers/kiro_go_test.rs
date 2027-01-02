use super::normalize;
use serde_json::json;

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
