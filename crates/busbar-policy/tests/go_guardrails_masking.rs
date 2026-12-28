use busbar_policy::guardrails::{
    Action, Engine, Masker, Masking, MaskingUnavailable, PLACEHOLDER_PREFIX, PLACEHOLDER_SUFFIX,
    PolicyRow, PolicyStore, PolicyStoreError, ResolveError, RestoreWriter, Switch, Target,
    hold_partial_placeholder, mask_json, masking, resolve_for_request, unmask_json,
};
use serde_json::{Value, json};
use std::sync::Arc;

const SECRET: &str = "someone@example.com";

/// An engine that runs every detector group, the shape a real policy uses.
fn masking_engine() -> Engine {
    let e = Engine::new(&["pii", "secrets"], Action::Mask);
    assert!(e.enabled(), "the test engine is not enabled");
    e
}

struct MaskAllStore;

impl PolicyStore for MaskAllStore {
    fn list_guardrail_policies(
        &self,
        _: &str,
        _: &str,
    ) -> Result<Vec<PolicyRow>, PolicyStoreError> {
        Ok(vec![PolicyRow {
            config: r#"{"detectors":["pii"],"action":"mask"}"#.into(),
        }])
    }
}

fn switch(on: bool) -> Switch {
    Arc::new(move || on)
}

// go: internal/guardrails/masking_test.go::TestMaskerRoundTripsAValue
#[test]
fn masker_round_trips_a_value() {
    let mut m = Masker::new(masking_engine());
    let out = m.mask(&format!("the contact is {SECRET} ok"));
    assert!(!out.contains(SECRET), "the value reached the wire: {out}");
    assert!(out.contains(PLACEHOLDER_PREFIX) && out.contains(PLACEHOLDER_SUFFIX));
    assert!(m.unmask(&out).contains(SECRET));
}

// go: internal/guardrails/masking_test.go::TestMaskerIsStableForTheSameValue
#[test]
fn masker_is_stable_for_the_same_value() {
    let mut m = Masker::new(masking_engine());
    let both = m.mask(&format!("a {SECRET} b {SECRET}"));
    let ph = m.mask(SECRET);
    assert_ne!(ph, SECRET, "the value was not masked at all");
    assert_eq!(both.matches(&ph).count(), 2, "{both}");
    let second = Masker::new(masking_engine()).mask(SECRET);
    assert_eq!(
        second, ph,
        "a rebuilt Masker must write the same placeholder"
    );
}

// go: internal/guardrails/masking_test.go::TestMaskerLeavesCleanTextAlone
#[test]
fn masker_leaves_clean_text_alone() {
    let mut m = Masker::new(masking_engine());
    let clean = "please refactor the auth handler in internal/auth";
    assert_eq!(m.mask(clean), clean);
    assert!(m.records().is_empty());
}

// go: internal/guardrails/masking_test.go::TestMaskerRecordsNeverCarryTheValue
#[test]
fn masker_records_never_carry_the_value() {
    let mut m = Masker::new(masking_engine());
    m.mask(&format!("contact {SECRET}"));
    let recs = m.records();
    assert_eq!(recs.len(), 1);
    assert!(!recs[0].to_string().contains(SECRET));
    assert!(!recs[0].first_rune.contains(SECRET));
    assert_eq!(recs[0].length, SECRET.len());
    assert!(
        !recs[0].first_rune.is_empty(),
        "a long value recorded no head"
    );
}

// go: internal/guardrails/masking_test.go::TestMaskerUnmaskRestoresInsideToolCallArguments
#[test]
fn masker_unmask_restores_inside_tool_call_arguments() {
    let mut m = Masker::new(masking_engine());
    let masked = m.mask(SECRET);
    let args = format!(r#"{{"command":"echo {masked}"}}"#);
    assert!(m.unmask(&args).contains(SECRET));
}

// go: internal/guardrails/masking_test.go::TestMaskerUnmaskRestoresAShorterValueCompletely
#[test]
fn masker_short_value_records_no_head() {
    let mut m = Masker::new(masking_engine());
    m.mask("ab@cd.io");
    for r in m.records() {
        assert!(!(r.length <= 4 && !r.first_rune.is_empty()), "{r}");
    }
}

// go: internal/guardrails/masking_test.go::TestMaskerDisabledEngineMasksNothing
#[test]
fn masker_disabled_engine_masks_nothing() {
    let text = format!("anything {SECRET}");
    let mut off = Masker::new(Engine::new(&[], Action::Mask));
    assert!(
        !off.enabled(),
        "a Masker with no detectors reported enabled"
    );
    assert_eq!(off.mask(&text), text);
    // The Go nil-receiver case maps to "no Masker at all": masking cannot run.
    assert_eq!(
        mask_json(json!({"a": "b"}), None).unwrap_err(),
        MaskingUnavailable
    );
}

// go: internal/guardrails/masking_test.go::TestNewEngineAcceptsADetectorName
#[test]
fn new_engine_accepts_a_detector_name() {
    let by_name = Engine::new(&["email"], Action::Mask);
    assert!(by_name.enabled());
    let text = "contact someone@example.com";
    assert!(!by_name.scan(text).findings.is_empty());
    let by_group = Engine::new(&["pii"], Action::Mask);
    assert!(!by_group.scan(text).findings.is_empty());
    assert_eq!(
        by_name.scan(text).findings.len(),
        by_group.scan(text).findings.len()
    );
}

// go: internal/guardrails/masking_test.go::TestMaskJSONRoundTripsTheWholeBody
#[test]
fn mask_json_round_trips_the_whole_body() {
    let mut m = Masker::new(masking_engine());
    let payload = json!({
        "model": "gpt-test",
        "messages": [
            {"role": "user", "content": format!("write to {SECRET}")},
            {"role": "assistant", "content": "done"},
        ],
        "nested": {"deep": [format!("also {SECRET}")]},
    });
    let masked = mask_json(payload, Some(&mut m)).unwrap();
    let blob = serde_json::to_string(&masked).unwrap();
    assert!(!blob.contains(SECRET), "the value reached the wire: {blob}");
    assert_eq!(masked["model"], "gpt-test");
    assert!(blob.contains("{{"));
    let back: Value = serde_json::from_str(&blob).unwrap();
    let blob2 = serde_json::to_string(&unmask_json(back, Some(&m))).unwrap();
    assert!(
        blob2.contains(SECRET),
        "the value was not restored: {blob2}"
    );
    assert!(blob2.contains("write to") && blob2.contains("also "));
}

// go: internal/guardrails/masking_test.go::TestMaskJSONFailsClosedWithoutAMasker
#[test]
fn mask_json_fails_closed_without_a_masker() {
    assert_eq!(
        mask_json(json!({"a": "b"}), None).unwrap_err(),
        MaskingUnavailable
    );
    let mut off = Masker::new(Engine::new(&[], Action::Mask));
    assert!(mask_json(json!({"a": "b"}), Some(&mut off)).is_err());
}

// go: internal/guardrails/masking_test.go::TestUnmaskJSONWithNothingMaskedLeavesTheBodyAlone
#[test]
fn unmask_json_with_nothing_masked_leaves_the_body_alone() {
    let payload = json!({"choices": [{"text": "hello"}]});
    assert_eq!(unmask_json(payload.clone(), None), payload);
    let m = Masker::new(masking_engine());
    assert_eq!(unmask_json(payload.clone(), Some(&m)), payload);
}

// go: internal/guardrails/masking_test.go::TestRestoreWriterPutsBackAWholePlaceholder
#[test]
fn restore_writer_puts_back_a_whole_placeholder() {
    let mut m = Masker::new(masking_engine());
    let masked = m.mask(SECRET);
    let mut w = RestoreWriter::new(m);
    let mut body = w.write(masked.as_bytes());
    body.extend(w.close());
    assert_eq!(String::from_utf8(body).unwrap(), SECRET);
}

// go: internal/guardrails/masking_test.go::TestRestoreWriterRestoresAcrossChunks
#[test]
fn restore_writer_restores_across_chunks() {
    let mut m = Masker::new(masking_engine());
    let masked = m.mask(SECRET);
    let mut w = RestoreWriter::new(m);
    let mut body = Vec::new();
    for chunk in masked.as_bytes().chunks(4) {
        body.extend(w.write(chunk));
    }
    body.extend(w.close());
    assert_eq!(String::from_utf8(body).unwrap(), SECRET);
}

// go: internal/guardrails/masking_test.go::TestRestoreWriterNeverEmitsAPartialPlaceholder
#[test]
fn restore_writer_never_emits_a_partial_placeholder() {
    let mut m = Masker::new(masking_engine());
    let masked = m.mask(SECRET);
    let mut w = RestoreWriter::new(m);
    let mut body = w.write(&masked.as_bytes()[..6]);
    assert!(
        body.is_empty(),
        "a partial placeholder was emitted: {body:?}"
    );
    body.extend(w.write(&masked.as_bytes()[6..]));
    body.extend(w.close());
    assert_eq!(String::from_utf8(body).unwrap(), SECRET);
}

// go: internal/guardrails/masking_test.go::TestMaskingMiddlewareFailsClosedWithoutAnEngine
#[test]
fn masking_middleware_fails_closed_without_an_engine() {
    let on = switch(true);
    let out = masking(
        None,
        Some(&on),
        None,
        &Target::default(),
        br#"{"model":"m"}"#,
    );
    assert!(matches!(out, Masking::Unavailable));
}

// go: internal/guardrails/masking_test.go::TestMaskingMiddlewarePassesThroughWhenOff
#[test]
fn masking_middleware_passes_through_when_off() {
    let off = switch(false);
    let out = masking(
        None,
        Some(&off),
        None,
        &Target::default(),
        br#"{"model":"m"}"#,
    );
    assert!(matches!(out, Masking::Off));
}

// go: internal/guardrails/masking_test.go::TestHoldPartialPlaceholderPinsTheBound
#[test]
fn hold_partial_placeholder_pins_the_bound() {
    assert_eq!(hold_partial_placeholder(b"hello world"), 0);
    assert_ne!(hold_partial_placeholder(b"open {{API_KEY_abc"), 0);
    assert_eq!(hold_partial_placeholder(b"{{A_B}} and more text"), 0);
    let mut big = vec![b'x'; 200];
    big.extend_from_slice(b"{{API");
    assert!(hold_partial_placeholder(&big) <= 32);
}

// go: internal/guardrails/masking_test.go::TestResolveForRequestWithNoStoreDoesNotPanic
#[test]
fn resolve_for_request_with_no_store_is_an_error() {
    let res = resolve_for_request(None, None, &Target::default());
    assert_eq!(res.unwrap_err(), ResolveError::NoPolicyStore);
}

// go: internal/guardrails/masking_middleware_held_tail_test.go::TestMaskingMiddlewareReleasesTheHeldTail
#[test]
fn masking_middleware_releases_the_held_tail() {
    let on = switch(true);
    let out = masking(
        Some(&MaskAllStore),
        Some(&on),
        None,
        &Target::default(),
        br#"{"model":"m"}"#,
    );
    let Masking::Masked { mut restore, .. } = out else {
        panic!("masking did not run");
    };
    let mut body = restore.write(b"data: value {{not-a-placeholder");
    body.extend(restore.close());
    let got = String::from_utf8(body).unwrap();
    assert!(got.contains("not-a-placeholder"), "held tail lost: {got:?}");
    assert!(!got.ends_with("{{"));
}
