//! Go `mimofree.go` tests which exercise pure request-shaping helpers.

use super::{clamp_free_reasoning, fingerprint, prepare_body, session_id};
use serde_json::json;

// go: internal/handlers/chat/mimo_marker_test.go::TestInjectMimoMarker
// go: internal/handlers/chat/mimofree_test.go::TestInjectMimoMarker_ClampsEffort
// go: internal/handlers/chat/mimofree_test.go::TestInjectMimoMarker_NoEffortIsLeftAlone
// go: internal/handlers/chat/mimofree_test.go::TestInjectMimoMarker_StillInjectsMarker
#[test]
fn mimo_body_marker_effort_and_invalid_body_match_go_cases() {
    const MARKER: &str = "You are MiMoCode, an interactive CLI tool that helps users with software engineering tasks.";
    let mut no_system = json!({"messages":[{"role":"user","content":"hello"}]});
    prepare_body(&mut no_system, "mimo-v2.5-pro");
    assert_eq!(no_system["messages"].as_array().unwrap().len(), 2);
    assert_eq!(no_system["messages"][0]["role"], "system");
    assert_eq!(no_system["messages"][0]["content"], MARKER);

    let mut already_marked = json!({"messages":[{"role":"system","content":MARKER},{"role":"user","content":"hi"}]});
    prepare_body(&mut already_marked, "mimo-v2.5-pro");
    assert_eq!(already_marked["messages"].as_array().unwrap().len(), 2);
    assert_eq!(already_marked["messages"][0]["content"].as_str().unwrap().matches(MARKER).count(), 1);

    let mut existing_system = json!({"messages":[{"role":"system","content":"you are helpful"},{"role":"user","content":"hi"}]});
    prepare_body(&mut existing_system, "mimo-v2.5-pro");
    assert_eq!(existing_system["messages"].as_array().unwrap().len(), 3);
    assert_eq!(existing_system["messages"][0]["content"], MARKER);
    assert_eq!(existing_system["messages"][1]["role"], "system");
    assert_eq!(existing_system["messages"][1]["content"], "you are helpful");

    for (model, effort, expected) in [
        ("mimo-v2.5-pro", "max", "high"),
        ("mimo-v2.6-flash", "xhigh", "high"),
        ("mimo-v2.5-free", "max", "max"),
        ("mimo-v2.5-pro", "high", "high"),
    ] {
        let mut body = json!({"model":model,"messages":[],"reasoning_effort":effort});
        prepare_body(&mut body, model);
        assert_eq!(body["reasoning_effort"], expected, "{model} {effort}");
    }
    let mut no_effort = json!({"model":"mimo-v2.5-pro","messages":[{"role":"user","content":"hi"}]});
    prepare_body(&mut no_effort, "mimo-v2.5-pro");
    assert!(no_effort.get("reasoning_effort").is_none());

    let unchanged = json!({"reasoning_effort":"max"});
    let mut invalid = unchanged.clone();
    prepare_body(&mut invalid, "mimo-v2.5-pro");
    assert_eq!(invalid, unchanged);
}

// go: internal/handlers/chat/mimo_test.go::TestGenerateMimoFingerprint
#[test]
fn mimo_fingerprint_is_stable_sha256_hex() {
    let first = fingerprint();
    assert_eq!(first.len(), 64);
    assert!(first.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    assert_eq!(first, fingerprint());
}

// go: internal/handlers/chat/mimofree_test.go::TestClampMimoFreeReasoning
#[test]
fn mimo_free_reasoning_keeps_reasoning_enabled_and_other_requests_unchanged() {
    let mut body = json!({"model":"mimo-v2.6","messages":[],"reasoning_effort":"none"});
    clamp_free_reasoning(&mut body, "mimo-v2.6");
    assert_eq!(body["reasoning_effort"], "minimal", "the free lane forbids disabling");
    let mut high = json!({"model":"mimo-v2.6","messages":[],"reasoning_effort":"high"});
    clamp_free_reasoning(&mut high, "mimo-v2.6");
    assert_eq!(high["reasoning_effort"], "high", "another level is untouched");
    let mut absent = json!({"model":"mimo-v2.6","messages":[]});
    clamp_free_reasoning(&mut absent, "mimo-v2.6");
    assert!(absent.get("reasoning_effort").is_none(), "no ask stays no ask");
}

// go: internal/handlers/chat/mimo_marker_test.go::TestGetMimoSessionID
#[test]
fn mimo_session_id_has_stable_prefixed_shape() {
    let first = session_id();
    let second = session_id();
    assert!(first.starts_with("ses_"));
    assert_eq!(first.len(), 4 + 24);
    assert_eq!(first, second);
}
