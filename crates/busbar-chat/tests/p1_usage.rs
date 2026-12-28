mod common;

use common::fixture;
use busbar_chat::usage_evidence::{
    Field, Source, UsageEvidence, derive_usage_evidence, repair_trailing_input,
};
use busbar_core::Usage;
use serde_json::{Value, json};

fn sources(evidence: UsageEvidence) -> Value {
    let raw = format!("{{{}}}", evidence.json_members());
    serde_json::from_str(&raw).expect("usage evidence JSON")
}

// go: internal/handlers/chat/usage_trailing_test.go::TestUsableTokenCounter
#[test]
fn usage_counter_evidence_distinguishes_unknown_from_estimated() {
    for (input, expected) in [
        (0, Source::Unknown),
        (1, Source::Reported),
        (7, Source::Reported),
    ] {
        let mut usage = Usage {
            prompt_tokens: input,
            completion_tokens: 0,
            ..Usage::default()
        };
        let evidence = derive_usage_evidence(&mut usage, b"", "");
        assert_eq!(evidence.input.source, expected);
        assert_eq!(evidence.output.source, Source::Unknown);
    }
}

// go: internal/handlers/chat/usage_trailing_test.go::TestUsageEvidenceJSONRoundTrip
#[test]
fn usage_evidence_json_round_trips_and_joins_other_usage_fields() {
    let evidence = UsageEvidence {
        input: Field {
            source: Source::Estimated,
            method: "body_estimate",
        },
        output: Field {
            source: Source::Reported,
            method: "",
        },
        cache_read: Field {
            source: Source::Unknown,
            method: "",
        },
        cache_creation: Field {
            source: Source::Reported,
            method: "",
        },
    };
    let raw = format!(
        "{{\"prompt_tokens\":5,\"completion_tokens\":2,{}}}",
        evidence.json_members()
    );
    let stored: Value = serde_json::from_str(&raw).expect("joined JSON");
    assert_eq!(stored["usage_evidence"]["input"]["source"], "estimated");
    assert_eq!(
        stored["usage_evidence"]["cacheCreation"]["source"],
        "reported"
    );
    assert_eq!(stored["estimated"], true);
}

// go: internal/handlers/chat/usage_trailing_test.go::TestEstimateUsageEvidence
#[test]
fn usage_evidence_estimates_only_missing_counts() {
    let mut usage = Usage {
        prompt_tokens: 12,
        ..Usage::default()
    };
    let evidence = derive_usage_evidence(&mut usage, b"12345678", "response text");
    assert_eq!((usage.prompt_tokens, usage.completion_tokens), (12, 3));
    let stored = sources(evidence);
    assert_eq!(stored["usage_evidence"]["input"]["source"], "reported");
    assert_eq!(stored["usage_evidence"]["output"]["source"], "estimated");
    assert_eq!(
        stored["usage_evidence"]["output"]["method"],
        "response_estimate"
    );
    assert_eq!(stored["estimated"], true);
}

// go: internal/handlers/chat/usage_trailing_repair_test.go::TestDeriveUsageEvidenceWithNothingToEstimateKeepsZero
#[test]
fn usage_evidence_keeps_unestimable_zero_counts_unknown() {
    let mut usage = Usage::default();
    let evidence = derive_usage_evidence(&mut usage, b"", "");
    assert_eq!(usage.prompt_tokens, 0);
    assert_eq!(usage.completion_tokens, 0);
    assert_eq!(evidence.input.source, Source::Unknown);
    assert_eq!(evidence.output.source, Source::Unknown);
}

// go: internal/handlers/chat/usage_trailing_repair_test.go::TestRepairTrailingInputFillsOnlyWhatIsMissing
#[test]
fn trailing_usage_input_repair_fills_only_missing_prompt_tokens() {
    let mut missing = Usage {
        completion_tokens: 4,
        ..Usage::default()
    };
    assert!(repair_trailing_input(&mut missing, b"abcdefgh"));
    assert_eq!(missing.prompt_tokens, 2);
    let mut reported = Usage {
        prompt_tokens: 9,
        ..Usage::default()
    };
    assert!(!repair_trailing_input(&mut reported, b"abcdefgh"));
    assert_eq!(reported.prompt_tokens, 9);
}

// go: internal/handlers/chat/usage_trailing_repair_test.go::TestRepairTrailingInputDeclinesWithoutABody
#[test]
fn trailing_usage_input_repair_leaves_missing_count_without_body() {
    let mut usage = Usage::default();
    assert!(!repair_trailing_input(&mut usage, b""));
    assert_eq!(usage.prompt_tokens, 0);
}

// go: internal/handlers/chat/usage_test.go::TestMaskAPIKeyPure
#[test]
fn usage_api_key_masking_matches_stored_display_shape() {
    use busbar_chat::usage_log::mask_api_key;
    assert_eq!(mask_api_key("abc"), "***");
    assert_eq!(mask_api_key("12345678"), "***");
    assert_eq!(
        mask_api_key("sk-1234567890abcdef12345678"),
        "sk-12345***5678"
    );
    assert_eq!(mask_api_key("  "), "***");
}

// go: internal/handlers/chat/usage_test.go::TestParseDailyDataPure
#[test]
fn malformed_or_empty_daily_usage_reads_as_empty_bucket() {
    use busbar_chat::usage_log::DailyUsageRow;
    let f = fixture();
    for data in ["", "not json", "null"] {
        f.exec(
            "INSERT INTO usageDaily (dateKey, data) VALUES ('p1-invalid', ?) ON CONFLICT(dateKey) DO UPDATE SET data = excluded.data",
            vec![data.to_owned()],
        );
        let raw = f
            .repo
            .get_usage_daily("p1-invalid")
            .expect("read")
            .expect("stored row");
        let row: DailyUsageRow = serde_json::from_str(&raw).unwrap_or_default();
        assert_eq!(row.requests, 0, "{data:?}");
    }
}

// go: internal/handlers/chat/usage_test.go::TestExtractRequestMessages
#[test]
fn logged_messages_keep_role_text_and_bounded_tail() {
    use busbar_chat::usage_log::{MAX_LOGGED_MESSAGES, extract_messages_for_logging};
    let body = json!({"messages":[{"role":"user","content":"hello"},{"role":"assistant","content":[{"type":"text","text":"first"},{"type":"text","text":"second"}]}]});
    let messages = extract_messages_for_logging(body.to_string().as_bytes());
    assert_eq!(messages.len(), 2);
    assert_eq!(
        (messages[0].role.as_str(), messages[0].content.as_str()),
        ("user", "hello")
    );
    assert_eq!(messages[1].content, "first second");
    let many = json!({"messages":(0..MAX_LOGGED_MESSAGES+2).map(|i| json!({"role":"user","content":i.to_string()})).collect::<Vec<_>>()});
    let limited = extract_messages_for_logging(many.to_string().as_bytes());
    assert_eq!(limited.len(), MAX_LOGGED_MESSAGES);
    assert_eq!(limited[0].content, "2");
}
