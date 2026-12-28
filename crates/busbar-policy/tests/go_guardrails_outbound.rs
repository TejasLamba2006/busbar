use busbar_policy::guardrails::{
    Action, Audit, Blocked, Decision, Engine, MaskAllow, Outbound, Policy, RequestTaps,
    ResponseSchema, ResponseSink, StreamFormat, Target, scan_response_body,
};
use parking_lot::Mutex;
use std::io;
use std::sync::Arc;

/// Records what reached the client, like `httptest.ResponseRecorder`.
#[derive(Default)]
struct Recorder {
    body: Vec<u8>,
    code: Option<u16>,
}

impl Recorder {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

impl ResponseSink for Recorder {
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.body.extend_from_slice(bytes);
        Ok(())
    }
    fn error(&mut self, status: u16, message: &str) {
        self.code = Some(status);
        self.body.extend_from_slice(message.as_bytes());
    }
}

type Seen = Arc<Mutex<Vec<(Decision, Target)>>>;

fn sink() -> (Audit, Seen) {
    let seen: Seen = Arc::default();
    let s = seen.clone();
    (
        Arc::new(move |d, t| s.lock().push((d.clone(), t.clone()))),
        seen,
    )
}

fn out(engine: Engine, format: StreamFormat, audit: Option<Audit>) -> Outbound<Recorder> {
    Outbound::new_for(Recorder::default(), engine, audit, format, None).expect("engine is enabled")
}

/// One OpenAI streaming delta event.
fn chunk(content: &str) -> String {
    format!(
        "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"{content}\"}},\"finish_reason\":null}}]}}\n\n"
    )
}

fn claude_text_delta(text: &str) -> String {
    format!(
        "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"{text}\"}}}}\n\n"
    )
}

fn claude_thinking_delta(thinking: &str) -> String {
    format!(
        "event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"thinking_delta\",\"thinking\":\"{thinking}\"}}}}\n\n"
    )
}

// go: internal/guardrails/outbound_test.go::TestScanResponseBodyMasksAndBlocks
#[test]
fn scan_response_body_masks_and_blocks() {
    let mail = r#"{"choices":[{"message":{"content":"mail billing@acme-corp.com"}}]}"#;
    let clean = r#"{"choices":[{"message":{"content":"commit 9f2c4e7a1b8d3f6a"}}]}"#;
    // (action, body, has_email, want_blocked, want_masked)
    for (action, body, has_email, blocked, masked) in [
        (Action::Mask, mail, true, false, true),
        (Action::Block, mail, true, true, false),
        (Action::Mask, clean, false, false, false),
    ] {
        let engine = Engine::new(&["pii"], action);
        let (out, d) = scan_response_body(&engine, body.as_bytes(), None);
        assert_eq!(d.blocked(), blocked, "{body}");
        assert_eq!(d.was_mutated(), masked, "{body}");
        let out = String::from_utf8(out).unwrap();
        if has_email && !blocked {
            assert!(
                !out.contains("billing@acme-corp.com"),
                "email survived: {out}"
            );
        }
        if !has_email {
            assert_eq!(out, body, "clean body was rewritten");
        }
    }
}

// go: internal/guardrails/outbound_test.go::TestNewOutboundReturnsNilWhenDisabled
#[test]
fn new_outbound_returns_none_when_disabled() {
    for engine in [
        Engine::new(&[], Action::Mask),
        Engine::new(&["pii"], Action::Allow),
    ] {
        assert!(
            Outbound::new_for(
                Recorder::default(),
                engine,
                None,
                StreamFormat::OpenAi,
                None
            )
            .is_none()
        );
    }
}

// go: internal/guardrails/outbound_test.go::TestOutboundMasksAcrossFrameBoundary
#[test]
fn outbound_masks_across_frame_boundary() {
    let mut o = out(
        Engine::new(&["pii"], Action::Mask),
        StreamFormat::OpenAi,
        None,
    );
    o.write(chunk("Send it to billing@acme-").as_bytes())
        .unwrap();
    o.write(chunk("corp.com now.").as_bytes()).unwrap();
    o.close();
    let got = o.sink().text();
    for leak in ["billing@acme-", "corp.com", "billing@acme-corp.com"] {
        assert!(
            !got.contains(leak),
            "split address survived ({leak:?}): {got}"
        );
    }
    assert!(got.contains("[REDACTED]"), "{got}");
    assert!(got.contains("Send it to") && got.contains("now."), "{got}");
}

// go: internal/guardrails/outbound_test.go::TestOutboundMasksAcrossManyFrames
#[test]
fn outbound_masks_across_many_frames() {
    let mut o = out(
        Engine::new(&["pii"], Action::Mask),
        StreamFormat::OpenAi,
        None,
    );
    for c in [
        "the invoice went to ",
        "billing",
        "@acme-corp",
        ".com last tuesday",
    ] {
        o.write(chunk(c).as_bytes()).unwrap();
    }
    o.close();
    let got = o.sink().text();
    assert!(
        !got.contains("@acme-corp") && !got.contains("billing"),
        "{got}"
    );
    assert!(got.contains("last tuesday"), "{got}");
}

// go: internal/guardrails/outbound_test.go::TestOutboundStreamsBeforeClose
#[test]
fn outbound_streams_before_close() {
    let mut o = out(
        Engine::new(&["pii"], Action::Mask),
        StreamFormat::OpenAi,
        None,
    );
    let line = format!("ordinary output line {} ", "x".repeat(20));
    for i in 0..200 {
        o.write(chunk(&line).as_bytes()).unwrap();
        assert!(
            !(i == 100 && o.sink().body.is_empty()),
            "nothing reached the client mid-stream: the tap buffers the whole response"
        );
    }
    assert!(!o.sink().body.is_empty());
}

// go: internal/guardrails/outbound_test.go::TestOutboundBlocksAndStops
#[test]
fn outbound_blocks_and_stops() {
    let mut o = out(
        Engine::new(&["pii"], Action::Block),
        StreamFormat::OpenAi,
        None,
    );
    o.write(chunk("here it is: billing@acme-corp.com ").as_bytes())
        .unwrap();
    o.write(chunk("SECRET-UPSTREAM-PAYLOAD").as_bytes())
        .unwrap();
    o.close();
    assert!(o.blocked());
    let got = o.sink().text();
    assert!(!got.contains("SECRET-UPSTREAM-PAYLOAD"), "{got}");
    assert!(!got.contains("billing@acme-corp.com"), "{got}");
}

// go: internal/guardrails/outbound_test.go::TestOutboundBlockTerminatesCommittedStream
#[test]
fn outbound_block_terminates_committed_stream() {
    for (format, want) in [
        (
            StreamFormat::OpenAi,
            vec!["\"finish_reason\":\"stop\"", "data: [DONE]"],
        ),
        (StreamFormat::Claude, vec!["\"type\":\"message_stop\""]),
        (StreamFormat::Responses, vec!["response.failed"]),
    ] {
        let mut o = out(Engine::new(&["pii"], Action::Block), format, None);
        // SSE headers go out before the first token, so the status line is spent.
        o.write_header();
        o.write(chunk("here it is: billing@acme-corp.com ").as_bytes())
            .unwrap();
        assert!(o.blocked(), "block did not latch on a committed stream");
        let got = o.sink().text();
        assert!(!got.contains("billing@acme-corp.com"), "{got}");
        for w in want {
            assert!(
                got.contains(w),
                "stream was not terminated with {w:?}: {got}"
            );
        }
        o.close();
        assert!(o.sink().text().matches("data: [DONE]").count() <= 1);
    }
}

// go: internal/guardrails/outbound_test.go::TestOutboundBlockBeforeStatusUsesRealStatus
#[test]
fn outbound_block_before_status_uses_real_status() {
    let mut o = out(
        Engine::new(&["pii"], Action::Block),
        StreamFormat::OpenAi,
        None,
    );
    o.write(chunk("billing@acme-corp.com").as_bytes()).unwrap();
    assert_eq!(o.sink().code, Some(502));
    assert!(!o.sink().text().contains("billing@acme-corp.com"));
}

// go: internal/guardrails/outbound_test.go::TestOutboundPassesCleanStreamThrough
#[test]
fn outbound_passes_clean_stream_through() {
    let mut o = out(
        Engine::new(&["pii", "injection"], Action::Mask),
        StreamFormat::OpenAi,
        None,
    );
    for c in [
        "commit 9f2c4e7a1b8d3f6a",
        " on 127.0.0.1:8080",
        " with uuid 1b4e28ba-2fa1-11d2-883f-0016d3cca427",
    ] {
        o.write(chunk(c).as_bytes()).unwrap();
    }
    o.write(b"data: [DONE]\n\n").unwrap();
    o.close();
    let got = o.sink().text();
    for want in [
        "9f2c4e7a1b8d3f6a",
        "127.0.0.1:8080",
        "1b4e28ba-2fa1-11d2-883f-0016d3cca427",
    ] {
        assert!(
            got.contains(want),
            "clean value {want:?} was altered: {got}"
        );
    }
}

// go: internal/guardrails/outbound_test.go::TestOutboundRelaysFramingIntact
#[test]
fn outbound_relays_framing_intact() {
    let mut o = out(
        Engine::new(&["pii", "injection"], Action::Mask),
        StreamFormat::OpenAi,
        None,
    );
    let want = chunk("ordinary output line").repeat(100)
        + "data: {\"id\":\"chatcmpl-stream\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":13,\"total_tokens\":18}}\n\n"
        + "data: [DONE]\n\n";
    o.write(want.as_bytes()).unwrap();
    o.close();
    assert_eq!(o.sink().text(), want, "clean stream was altered");
}

// go: internal/guardrails/outbound_test.go::TestOutboundMasksAnthropicContentBlockDelta
#[test]
fn outbound_masks_anthropic_content_block_delta() {
    let mut o = out(
        Engine::new(&["pii"], Action::Mask),
        StreamFormat::Claude,
        None,
    );
    o.write(claude_text_delta("Send it to billing@acme-").as_bytes())
        .unwrap();
    o.write(claude_text_delta("corp.com now.").as_bytes())
        .unwrap();
    o.write(b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n")
        .unwrap();
    o.close();
    let got = o.sink().text();
    for leak in ["billing@acme-", "corp.com", "billing@acme-corp.com"] {
        assert!(
            !got.contains(leak),
            "split address survived text_delta ({leak:?}): {got}"
        );
    }
    assert!(got.contains("[REDACTED]"), "{got}");
    assert!(got.contains("Send it to") && got.contains("now."), "{got}");

    let mut o = out(
        Engine::new(&["pii"], Action::Mask),
        StreamFormat::Claude,
        None,
    );
    o.write(claude_thinking_delta("User email billing@acme-").as_bytes())
        .unwrap();
    o.write(claude_thinking_delta("corp.com stored.").as_bytes())
        .unwrap();
    o.close();
    let got = o.sink().text();
    assert!(
        !got.contains("billing@acme-") && !got.contains("corp.com"),
        "{got}"
    );
    assert!(got.contains("[REDACTED]"), "{got}");
}

// go: internal/guardrails/outbound_test.go::TestOutboundBlocksAnthropicContentBlockDelta
#[test]
fn outbound_blocks_anthropic_content_block_delta() {
    let mut o = out(
        Engine::new(&["pii"], Action::Block),
        StreamFormat::Claude,
        None,
    );
    o.write_header();
    o.write(claude_text_delta("here it is: billing@acme-corp.com ").as_bytes())
        .unwrap();
    o.write(claude_text_delta("SECRET-UPSTREAM-PAYLOAD").as_bytes())
        .unwrap();
    o.close();
    assert!(o.blocked());
    let got = o.sink().text();
    assert!(!got.contains("billing@acme-corp.com") && !got.contains("SECRET-UPSTREAM-PAYLOAD"));
    assert!(got.contains("\"type\":\"message_stop\""), "{got}");
}

// ---- audit_trail_test.go ----

const PII_BODY: &str = r#"{"choices":[{"message":{"content":"mail billing@acme-corp.com"}}]}"#;

fn policy_with_sink(action: Action) -> (RequestTaps, Seen) {
    let (audit, seen) = sink();
    let mut p = Policy::new(Engine::new(&["pii"], action));
    p.audit = Some(audit);
    p.target = Target {
        api_key_id: "key-1".into(),
        model: "gpt-test".into(),
        ..Target::default()
    };
    (RequestTaps::new().with_policy(Some(p)), seen)
}

// go: internal/guardrails/audit_trail_test.go::TestApplyBufferedReportsALogOnlyFinding
#[test]
fn apply_buffered_reports_a_log_only_finding() {
    for action in [Action::LogOnly, Action::Warn, Action::Mask, Action::Block] {
        let (taps, seen) = policy_with_sink(action);
        let res = taps.apply_buffered(PII_BODY.as_bytes());
        if action == Action::Block {
            assert_eq!(
                res.unwrap_err(),
                Blocked,
                "a block action returned no error"
            );
        } else {
            res.unwrap();
        }
        let seen = seen.lock();
        assert_eq!(seen.len(), 1, "{action:?} audited {} decisions", seen.len());
        assert_eq!(seen[0].0.action, action);
        assert!(!seen[0].0.findings.is_empty());
    }
}

// go: internal/guardrails/audit_trail_test.go::TestApplyBufferedReportsNothingForCleanTraffic
#[test]
fn apply_buffered_reports_nothing_for_clean_traffic() {
    let (taps, seen) = policy_with_sink(Action::LogOnly);
    let body = br#"{"choices":[{"message":{"content":"commit 9f2c4e7a1b8d3f6a"}}]}"#;
    assert_eq!(taps.apply_buffered(body).unwrap(), body);
    assert!(seen.lock().is_empty());
}

// go: internal/guardrails/audit_trail_test.go::TestOutboundReportsALogOnlyFinding
#[test]
fn outbound_reports_a_log_only_finding() {
    let (audit, seen) = sink();
    let mut o = out(
        Engine::new(&["pii"], Action::LogOnly),
        StreamFormat::OpenAi,
        Some(audit),
    );
    let frame = chunk("mail billing@acme-corp.com now");
    o.write(frame.as_bytes()).unwrap();
    o.close();
    let seen = seen.lock();
    assert!(
        !seen.is_empty(),
        "a log_only decision on the streamed path was never audited"
    );
    assert!(!seen[0].0.findings.is_empty());
    assert_eq!(o.sink().text(), frame, "log_only rewrote the stream");
}

// go: internal/guardrails/audit_trail_test.go::TestApplyOutboundReportsForThePolicyTarget
#[test]
fn apply_outbound_reports_for_the_policy_target() {
    let (taps, seen) = policy_with_sink(Action::Mask);
    let mut o = taps
        .apply_outbound(Recorder::default(), StreamFormat::OpenAi)
        .expect("no tap for an enabled policy");
    o.write(chunk("mail billing@acme-corp.com now").as_bytes())
        .unwrap();
    o.close();
    let seen = seen.lock();
    assert!(!seen.is_empty(), "no decision was audited");
    for (_, t) in seen.iter() {
        assert_eq!(
            (t.api_key_id.as_str(), t.model.as_str()),
            ("key-1", "gpt-test")
        );
    }
}

// ---- schema_test.go ----

fn schema_body(schema: &str) -> Vec<u8> {
    format!(
        r#"{{"model":"m","messages":[{{"role":"user","content":"hi"}}],"response_format":{{"type":"json_schema","json_schema":{{"name":"answer","schema":{schema}}}}}}}"#
    )
    .into_bytes()
}

const CITY_SCHEMA: &str = r#"{"type":"object","properties":{"city":{"type":"string"}},"required":["city"],"additionalProperties":false}"#;

fn city_schema_with_sink() -> (ResponseSchema, Seen) {
    let mut rs =
        ResponseSchema::compile_from_body(&schema_body(CITY_SCHEMA)).expect("schema compiles");
    let (audit, seen) = sink();
    rs.audit = Some(audit);
    (rs, seen)
}

// go: internal/guardrails/schema_test.go::TestCompileResponseSchemaFromBody
#[test]
fn compile_response_schema_from_body() {
    assert!(ResponseSchema::compile_from_body(br#"{"model":"m","messages":[]}"#).is_none());
    assert!(
        ResponseSchema::compile_from_body(&schema_body(r#"{"type":"nonsense-but-json"}"#))
            .is_none(),
        "a non-schema JSON document compiled"
    );
    // A remote $ref must fail compilation, never dial out mid-request.
    assert!(
        ResponseSchema::compile_from_body(&schema_body(
            r#"{"$ref":"https://evil.example/schema.json"}"#
        ))
        .is_none(),
        "a remote-$ref schema compiled"
    );
    assert!(ResponseSchema::compile_from_body(&schema_body(CITY_SCHEMA)).is_some());
}

// go: internal/guardrails/schema_test.go::TestApplyBufferedSchemaFlagsWithoutPolicy
#[test]
fn apply_buffered_schema_flags_without_policy() {
    let (rs, seen) = city_schema_with_sink();
    let taps = RequestTaps::new().with_response_schema(Some(rs));
    let body = br#"{"choices":[{"message":{"content":"{\"city\":123}"}}]}"#;
    assert_eq!(
        taps.apply_buffered(body).unwrap(),
        body,
        "a flagged answer was rewritten"
    );
    let seen = seen.lock();
    assert_eq!(
        seen.len(),
        1,
        "audited {} decisions, want the one flag",
        seen.len()
    );
    assert_eq!(seen[0].0.action, Action::LogOnly);
    for f in &seen[0].0.findings {
        assert_eq!(f.detector, "json_schema");
    }
    let marshaled = serde_json::to_string(&seen[0].0.findings).unwrap();
    assert!(
        !marshaled.contains("city\":123"),
        "findings leaked judged content: {marshaled}"
    );
}

// go: internal/guardrails/schema_test.go::TestApplyBufferedSchemaBlockFollowsPolicy
#[test]
fn apply_buffered_schema_block_follows_policy() {
    let (rs, _) = city_schema_with_sink();
    let body = br#"{"choices":[{"message":{"content":"{\"city\":123}"}}]}"#;
    // A policy over other detectors leaves the schema verdict a flag.
    let pii = RequestTaps::new()
        .with_response_schema(Some(rs.clone()))
        .with_policy(Some(Policy::new(Engine::new(&["pii"], Action::Block))));
    pii.apply_buffered(body)
        .expect("a pii-only policy escalated a schema violation");
    // A policy naming json_schema with block refuses the answer.
    let blocking = RequestTaps::new()
        .with_response_schema(Some(rs))
        .with_policy(Some(Policy::new(Engine::new(
            &["json_schema"],
            Action::Block,
        ))));
    assert_eq!(blocking.apply_buffered(body).unwrap_err(), Blocked);
}

// go: internal/guardrails/schema_test.go::TestApplyBufferedSchemaPassesConformingAndUntyped
#[test]
fn apply_buffered_schema_passes_conforming_and_untyped() {
    let (rs, seen) = city_schema_with_sink();
    let taps = RequestTaps::new().with_response_schema(Some(rs.clone()));
    let conforming = br#"{"choices":[{"message":{"content":"{\"city\":\"Paris\"}"}}]}"#;
    assert_eq!(taps.apply_buffered(conforming).unwrap(), conforming);
    assert!(seen.lock().is_empty(), "conforming answer was audited");

    // An unparseable relay passes with a flag even under a blocking policy. The
    // resolved policy carries the sink: it owns the audit.
    let (audit, seen) = sink();
    let mut p = Policy::new(Engine::new(&["json_schema"], Action::Block));
    p.audit = Some(audit);
    let taps = RequestTaps::new()
        .with_response_schema(Some(rs))
        .with_policy(Some(p));
    let out = taps
        .apply_buffered(b"gateway relayed prose")
        .expect("an unparseable body was refused");
    assert_eq!(out, b"gateway relayed prose");
    let seen = seen.lock();
    assert!(
        seen.len() == 1 && seen[0].0.action == Action::LogOnly,
        "{} decisions",
        seen.len()
    );
}

// go: internal/guardrails/schema_test.go::TestApplyBufferedSchemaUnwrapsFencedContent
#[test]
fn apply_buffered_schema_unwraps_fenced_content() {
    let (rs, seen) = city_schema_with_sink();
    let request = schema_body(CITY_SCHEMA);
    let taps = RequestTaps::new()
        .with_response_schema(Some(rs))
        .with_json_fence(&request);
    let content = "```json\n{\"city\":\"Paris\"}\n```";
    let body =
        serde_json::to_vec(&serde_json::json!({"choices":[{"message":{"content":content}}]}))
            .unwrap();
    assert_eq!(
        taps.apply_buffered(&body).unwrap(),
        body,
        "the check rewrote the body"
    );
    assert!(
        seen.lock().is_empty(),
        "a fenced conforming answer was flagged"
    );
}

// go: internal/guardrails/schema_test.go::TestOutboundSchemaJudgesStreamAtClose
#[test]
fn outbound_schema_judges_stream_at_close() {
    let (rs, seen) = city_schema_with_sink();
    let mut o = out(
        Engine::new(&["pii"], Action::LogOnly),
        StreamFormat::OpenAi,
        None,
    )
    .with_schema(Some(rs));
    // The violation spans the two frames.
    let (f1, f2) = (chunk(r#"{\"cit"#), chunk(r#"y\":123}"#));
    o.write(f1.as_bytes()).unwrap();
    o.write(f2.as_bytes()).unwrap();
    assert!(
        seen.lock().is_empty(),
        "the verdict landed before the stream ended"
    );
    o.close();
    let seen = seen.lock();
    assert_eq!(seen.len(), 1, "audited {} decisions", seen.len());
    assert_eq!(seen[0].0.action, Action::LogOnly);
    assert!(!seen[0].0.findings.is_empty());
    assert_eq!(
        o.sink().text(),
        f1 + &f2,
        "the schema check rewrote the stream"
    );
}

// go: internal/guardrails/schema_test.go::TestOutboundSchemaCleanStreamWritesNoRow
#[test]
fn outbound_schema_clean_stream_writes_no_row() {
    let (rs, seen) = city_schema_with_sink();
    let mut o = out(
        Engine::new(&["pii"], Action::LogOnly),
        StreamFormat::OpenAi,
        None,
    )
    .with_schema(Some(rs));
    o.write(chunk(r#"{\"city\":\"Paris\"}"#).as_bytes())
        .unwrap();
    o.close();
    assert!(seen.lock().is_empty(), "conforming stream was audited");
}

// go: internal/guardrails/mask_allow_test.go::TestMaskAllowRoundTrip
#[test]
fn mask_allow_round_trip() {
    const KEY: &str = "sk-aaaaaaaaaaaaaaaaaaaaaaaa1234";
    let engine = Engine::new(&["secrets"], Action::Mask);
    let mut payload =
        serde_json::json!({"messages":[{"role":"user","content":format!("my key is {KEY}")}]});
    let decision = engine.scan_json(&mut payload);
    assert!(decision.was_mutated(), "inbound scan did not mask the key");
    assert!(!decision.masked.is_empty());
    let blob = payload.to_string();
    assert!(blob.contains("REDACTED") && !blob.contains(KEY), "{blob}");

    let allow: MaskAllow = decision.masked.iter().cloned().collect();
    let echo = engine.scan_with(&format!("you sent me {KEY} earlier"), Some(&allow));
    assert!(
        !echo.was_mutated(),
        "echoed value was masked again: {:?}",
        echo.mutated
    );
    let other = engine.scan_with(
        "fresh key sk-bbbbbbbbbbbbbbbbbbbbbb9999 in reply",
        Some(&allow),
    );
    assert!(
        other.was_mutated(),
        "a provider-generated key was not masked"
    );

    let body = format!(r#"{{"choices":[{{"message":{{"content":"echo {KEY}"}}}}]}}"#);
    let (filtered, bd) = scan_response_body(&engine, body.as_bytes(), Some(&allow));
    assert!(!bd.was_mutated());
    assert!(String::from_utf8(filtered).unwrap().contains(KEY));
}
