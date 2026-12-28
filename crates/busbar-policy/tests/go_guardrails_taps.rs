use busbar_policy::guardrails::{
    Action, CustomPattern, Engine, Inbound, MAX_SCAN_BODY, PiiMode, PolicyRow, PolicyStore,
    PolicyStoreError, REDACT_MASK, ResolveMemo, ScopeKey, Switch, Target, has_secret_shape,
    inbound, parse_enabled, parse_mode, redact_stored_pii_with, remap_frames, resolve,
    resolve_for_request, switch_enabled,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

// ---------- middleware_test.go ----------

/// Serves fixed policies per `scope:scope_id`, so the tap runs without a database.
struct StubStore(HashMap<String, Vec<PolicyRow>>);

impl PolicyStore for StubStore {
    fn list_guardrail_policies(
        &self,
        scope: &str,
        id: &str,
    ) -> Result<Vec<PolicyRow>, PolicyStoreError> {
        Ok(self
            .0
            .get(&format!("{scope}:{id}"))
            .cloned()
            .unwrap_or_default())
    }
}

fn json_store(cfg: &str) -> StubStore {
    StubStore(HashMap::from([(
        "global:".to_owned(),
        vec![PolicyRow {
            config: cfg.to_owned(),
        }],
    )]))
}

fn chat_body(content: &str) -> String {
    format!(r#"{{"model":"claude-sonnet","messages":[{{"role":"user","content":"{content}"}}]}}"#)
}

/// Pushes a body through the tap; returns the outcome and the audit count.
fn run(store: &StubStore, body: &str, sw: Option<&Switch>) -> (Inbound, usize) {
    let audits = Arc::new(AtomicUsize::new(0));
    let a = audits.clone();
    let audit: busbar_policy::guardrails::Audit = Arc::new(move |_, _| {
        a.fetch_add(1, Ordering::SeqCst);
    });
    let out = inbound(
        Some(store),
        Some(&audit),
        sw,
        None,
        &Target::default(),
        body.as_bytes(),
    );
    (out, audits.load(Ordering::SeqCst))
}

fn forwarded(out: &Inbound) -> String {
    match out {
        Inbound::Forward { body, .. } => String::from_utf8(body.clone()).unwrap(),
        Inbound::Reject { .. } => panic!("request was rejected: {out:?}"),
    }
}

// go: internal/guardrails/middleware_test.go::TestInboundIsNoOpWithoutPolicy
#[test]
fn inbound_is_noop_without_policy() {
    let body = chat_body("my email is bob@corp.io and card 4111111111111111");
    let (out, audits) = run(&StubStore(HashMap::new()), &body, None);
    assert_eq!(
        forwarded(&out),
        body,
        "body was rewritten with no policy configured"
    );
    assert_eq!(audits, 0);
}

// go: internal/guardrails/middleware_test.go::TestInboundOversizedBodyIsForwardedUntouched
#[test]
fn inbound_oversized_body_is_forwarded_untouched() {
    // The marker sits past the cap so a tap that scanned only a prefix and
    // forwarded it would drop it.
    let marker = "tail-marker-9r-beyond-the-cap";
    let body = chat_body(&format!("{}{marker}", "a".repeat(MAX_SCAN_BODY)));
    let store = json_store(r#"{"detectors":["pii"],"action":"log_only"}"#);
    let (out, audits) = run(&store, &body, None);
    let seen = forwarded(&out);
    assert_eq!(seen.len(), body.len());
    assert_eq!(seen, body, "oversized body was modified in transit");
    assert!(seen.find(marker).unwrap() > MAX_SCAN_BODY);
    assert_eq!(audits, 0, "an unscanned body was audited");
}

// go: internal/guardrails/middleware_test.go::TestInboundLogOnlyPassesUnchanged
#[test]
fn inbound_log_only_passes_unchanged() {
    let store = json_store(r#"{"detectors":["pii"],"action":"log_only"}"#);
    let body = chat_body("my email is bob@corp.io");
    let (out, audits) = run(&store, &body, None);
    assert_eq!(forwarded(&out), body, "log_only rewrote the body");
    assert_eq!(audits, 1);
}

// go: internal/guardrails/middleware_test.go::TestInboundBlockStopsTheRequest
#[test]
fn inbound_block_stops_the_request() {
    let store = json_store(r#"{"detectors":["pii"],"action":"block"}"#);
    let (out, audits) = run(&store, &chat_body("my email is bob@corp.io"), None);
    assert!(
        matches!(out, Inbound::Reject { status: 400, .. }),
        "{out:?}"
    );
    assert_eq!(audits, 1);
}

// go: internal/guardrails/middleware_test.go::TestInboundMaskRewritesBeforeDispatch
#[test]
fn inbound_mask_rewrites_before_dispatch() {
    let store = json_store(r#"{"detectors":["pii"],"action":"mask"}"#);
    let (out, _) = run(&store, &chat_body("my email is bob@corp.io"), None);
    let seen = forwarded(&out);
    assert!(!seen.contains("bob@corp.io"), "{seen}");
    assert!(seen.contains("[REDACTED]"), "{seen}");
    let decoded: Value = serde_json::from_str(&seen).expect("rewritten body is not valid JSON");
    assert_eq!(decoded["model"], "claude-sonnet");
}

// go: internal/guardrails/middleware_test.go::TestInboundMaskRewritesLabelledSecretInJSONKey
#[test]
fn inbound_mask_rewrites_labelled_secret_in_json_key() {
    let store = json_store(r#"{"detectors":["secrets"],"action":"mask"}"#);
    let secret = "s3cr3t-value-1234567890";
    let body = format!(r#"{{"model":"claude-sonnet","client_secret":"{secret}"}}"#);
    let (out, audits) = run(&store, &body, None);
    assert_eq!(audits, 1);
    let seen = forwarded(&out);
    assert!(!seen.contains(secret), "{seen}");
    assert!(seen.contains("[REDACTED]"), "{seen}");
    let decoded: Value = serde_json::from_str(&seen).unwrap();
    assert_eq!(decoded["model"], "claude-sonnet");
    assert_ne!(decoded["client_secret"], secret);
}

// go: internal/guardrails/middleware_test.go::TestInboundSkipsNonJSONBody
#[test]
fn inbound_skips_non_json_body() {
    let store = json_store(r#"{"detectors":["pii"],"action":"block"}"#);
    let body = "not json at all, just bytes";
    let (out, audits) = run(&store, body, None);
    assert_eq!(forwarded(&out), body);
    assert_eq!(audits, 0);
}

// go: internal/guardrails/middleware_test.go::TestInboundKillSwitchStopsEnforcement
#[test]
fn inbound_kill_switch_stops_enforcement() {
    let store = json_store(r#"{"detectors":["pii"],"action":"block"}"#);
    let body = chat_body("my email is bob@corp.io");
    let off: Switch = Arc::new(|| false);
    let (out, audits) = run(&store, &body, Some(&off));
    assert_eq!(
        forwarded(&out),
        body,
        "a disabled switch must not block or rewrite"
    );
    assert_eq!(audits, 0);
}

// go: internal/guardrails/middleware_test.go::TestInboundSwitchOnByDefault
#[test]
fn inbound_switch_on_by_default() {
    let store = json_store(r#"{"detectors":["pii"],"action":"block"}"#);
    let (out, audits) = run(&store, &chat_body("my email is bob@corp.io"), None);
    assert!(
        matches!(out, Inbound::Reject { .. }),
        "a nil switch must mean enabled"
    );
    assert_eq!(audits, 1);
}

// go: internal/guardrails/middleware_test.go::TestSwitchDefaultsOn
#[test]
fn switch_defaults_on() {
    assert!(switch_enabled(None));
    let on: Switch = Arc::new(|| true);
    let off: Switch = Arc::new(|| false);
    assert!(switch_enabled(Some(&on)));
    assert!(!switch_enabled(Some(&off)));
}

// ---------- pii_redact_test.go ----------

fn redact(input: &str, mode: PiiMode) -> (String, bool, Vec<String>) {
    let mut v = Value::String(input.to_owned());
    let (changed, classes) = redact_stored_pii_with(&mut v, mode);
    (v.as_str().unwrap().to_owned(), changed, classes)
}

// go: internal/guardrails/pii_redact_test.go::TestStoredPIIRedactionIsOffByDefault
#[test]
fn stored_pii_redaction_is_off_by_default() {
    // The default is read from unset env values.
    assert!(!parse_enabled("", ""));
    assert_eq!(parse_mode(""), PiiMode::Redact);
}

// go: internal/guardrails/pii_redact_test.go::TestStoredPIIRedactsEveryClass
#[test]
fn stored_pii_redacts_every_class() {
    let aws = format!("AKIA{}", "ABCDEFGHIJKLMNOP");
    let cases = [
        (
            "email",
            "mail billing@acme-corp.com now".to_owned(),
            "[EMAIL_REDACTED]",
        ),
        ("ssn", "id 123-45-6789 end".to_owned(), "[SSN_REDACTED]"),
        ("cpf", "doc 123.456.789-09 end".to_owned(), "[CPF_REDACTED]"),
        (
            "cnpj",
            "doc 12.345.678/0001-95 end".to_owned(),
            "[CNPJ_REDACTED]",
        ),
        (
            "phone_us",
            "call (555) 123-4567 now".to_owned(),
            "[PHONE_REDACTED]",
        ),
        (
            "phone_br",
            "call +55 (11) 91234-5678 now".to_owned(),
            "[PHONE_REDACTED]",
        ),
        (
            "ip_address",
            "host 192.168.10.20 up".to_owned(),
            "[IP_REDACTED]",
        ),
        (
            "ipv6_url",
            "at http://[::1]:8080/ now".to_owned(),
            "[IP_REDACTED]",
        ),
        ("aws_key", format!("key {aws} here"), "[AWS_KEY_REDACTED]"),
    ];
    for (name, input, marker) in cases {
        let (out, changed, classes) = redact(&input, PiiMode::Redact);
        assert!(
            changed,
            "{name}: nothing redacted in {input:?} (classes {classes:?})"
        );
        assert!(
            out.contains(marker),
            "{name}: marker {marker:?} missing from {out:?}"
        );
    }
}

// go: internal/guardrails/pii_redact_test.go::TestStoredPIIKeepsChecksumRejects
#[test]
fn stored_pii_keeps_checksum_rejects() {
    for input in [
        "sha 0123456789abcdef end",
        "count 1234567890123456 end",
        "revision 1111111111111111 end",
    ] {
        let (out, changed, _) = redact(input, PiiMode::Redact);
        assert!(!changed, "{input:?} was redacted: {out:?}");
    }
}

// go: internal/guardrails/pii_redact_test.go::TestStoredPIIKeepsCodeShapes
#[test]
fn stored_pii_keeps_code_shapes() {
    for input in ["s[::-1]", "use std::fmt;", "x :: Int"] {
        let (out, changed, _) = redact(input, PiiMode::Redact);
        assert!(!changed, "{input:?} was redacted as an address: {out:?}");
    }
}

// go: internal/guardrails/pii_redact_test.go::TestStoredPIIWarnDetectsWithoutMutating
#[test]
fn stored_pii_warn_detects_without_mutating() {
    let input = "mail billing@acme-corp.com now";
    let (out, changed, classes) = redact(input, PiiMode::Warn);
    assert!(!changed);
    assert_eq!(out, input);
    assert_eq!(classes, ["email"]);
}

// go: internal/guardrails/pii_redact_test.go::TestStoredPIIModeOffDisablesThePass
#[test]
fn stored_pii_mode_off_disables_the_pass() {
    assert!(
        !parse_enabled("true", "off"),
        "mode off must disable the pass even with the flag on"
    );
    assert!(!parse_enabled("true", "false"));
    assert!(parse_enabled("true", "warn"));
}

// go: internal/guardrails/pii_redact_test.go::TestStoredPIISeesThroughZeroWidthObfuscation
#[test]
fn stored_pii_sees_through_zero_width_obfuscation() {
    let (out, changed, _) = redact("mail bil\u{200b}ling@acme-corp.com now", PiiMode::Redact);
    assert!(changed, "a zero-width split address was not redacted");
    assert!(!out.contains("acme-corp"), "{out:?}");
    assert!(out.contains("[EMAIL_REDACTED]"), "{out:?}");
}

// go: internal/guardrails/pii_redact_test.go::TestStoredPIIWalksNestedPayloads
#[test]
fn stored_pii_walks_nested_payloads() {
    let mut payload = json!({
        "messages": [
            {"role": "user", "content": "mail billing@acme-corp.com"},
            {"role": "assistant", "content": "no personal data here"},
        ],
        "meta": {"tokens": 12},
    });
    let (changed, _) = redact_stored_pii_with(&mut payload, PiiMode::Redact);
    assert!(changed);
    assert!(
        payload["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("[EMAIL_REDACTED]")
    );
    assert_eq!(payload["messages"][1]["content"], "no personal data here");
    assert_eq!(payload["meta"]["tokens"], 12);
}

// go: internal/guardrails/pii_redact_test.go::TestStoredPIIMasksALuhnValidCard
#[test]
fn stored_pii_masks_a_luhn_valid_card() {
    let (out, changed, _) = redact("card 4111-1111-1111-1111 end", PiiMode::Redact);
    assert!(changed);
    assert!(out.contains("[CC_REDACTED]"), "{out:?}");
    assert!(!out.contains("4111"), "{out:?}");
}

// go: internal/guardrails/pii_redact_test.go::TestStoredPIIMasksAdjacentValues
#[test]
fn stored_pii_masks_adjacent_values() {
    let (out, changed, _) = redact("a@b.co 10.0.0.1 x", PiiMode::Redact);
    assert!(changed);
    assert!(
        out.matches('[').count() == 2 && out.contains("[EMAIL_REDACTED] [IP_REDACTED]"),
        "{out:?}"
    );
}

// ---------- secrets_test.go ----------

/// One credential per secret detector, assembled from two literals so the file
/// never carries a whole credential shape (push protection scans fixtures too).
fn secret_samples() -> Vec<(&'static str, String, &'static str)> {
    vec![
        (
            "openai key",
            format!(
                "here is my key: {}{}",
                "sk-proj", "1234567890abcdefghijklmnop"
            ),
            "openai_key",
        ),
        (
            "anthropic key",
            format!(
                "{}{}",
                "sk-ant-", "api03-1234567890abcdefghijklmnopqrstuvwx"
            ),
            "anthropic_key",
        ),
        (
            "openrouter key",
            format!("{}{}", "sk-or-", "v1-0123456789abcdef0123456789abcdef"),
            "openrouter_key",
        ),
        (
            "google api key",
            format!("AIza{}AAA", "A1b2".repeat(8)),
            "google_api_key",
        ),
        (
            "hugging face token",
            format!("hf_{}", "a1b2".repeat(9)),
            "huggingface_token",
        ),
        (
            "github personal access token",
            format!("ghp_{}", "a1B2".repeat(12)),
            "github_token",
        ),
        (
            "slack bot token",
            format!("xoxb-{}", "f1".repeat(12)),
            "slack_token",
        ),
        (
            "aws long-term access key id",
            format!("AKIA{}", "A1B2A1B2A1B2A1B2"),
            "aws_access_key_id",
        ),
        (
            "authorization header",
            format!("Authorization: Bearer {}", "abcdefghijklmnopqrstuvwx"),
            "bearer_token",
        ),
        (
            "labelled secret in json",
            format!(
                r#"{{"api_key": "{}", "model": "gpt-4o"}}"#,
                "s3cr3t-value-1234567890"
            ),
            "labelled_secret",
        ),
    ]
}

// go: internal/guardrails/secrets_test.go::TestSecretDetectorsFire
#[test]
fn secret_detectors_fire() {
    let engine = Engine::new(&["secrets"], Action::Block);
    for (name, text, detector) in secret_samples() {
        let d = engine.scan(&text);
        assert!(
            d.findings.iter().any(|f| f.detector == detector),
            "{name}: no {detector} finding in {text:?}: {:?}",
            d.findings
        );
        assert_eq!(d.action, Action::Block, "{name}");
    }
}

// go: internal/guardrails/secrets_test.go::TestSecretDetectorsLeaveCodeClean
#[test]
fn secret_detectors_leave_code_clean() {
    let engine = Engine::new(&["secrets"], Action::Block);
    for text in [
        "commit 9f2c4e7a1b8d3f6a5c2e9b1d4f7a8c3e6b9d2f5a\nuuid=1b4e28ba-2fa1-11d2-883f-0016d3cca427",
        "api_key = os.Getenv(\"OPENAI_API_KEY\")",
        "export OPENAI_API_KEY=${OPENAI_API_KEY}",
        "password = \"hunter2\"\ntoken: abc123",
        "// the password column is hashed with bcrypt, never logged",
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
        "func rotateToken(t *Token) error { return db.Save(t) }",
    ] {
        let d = engine.scan(text);
        assert!(
            d.findings.is_empty(),
            "clean content produced findings: {:?}",
            d.findings
        );
        assert_eq!(d.action, Action::Allow);
    }
}

// go: internal/guardrails/secrets_test.go::TestSecretMaskKeepsTheLabel
#[test]
fn secret_mask_keeps_the_label() {
    let engine = Engine::new(&["secrets"], Action::Mask);
    let header = format!("Authorization: Bearer {}", "abcdefghijklmnopqrstuvwx");
    let d = engine.scan(&header);
    assert_eq!(
        d.mutated.as_deref(),
        Some(format!("Authorization: Bearer {REDACT_MASK}").as_str())
    );

    let secret = format!("s3cr3t-{}", "value-1234567890");
    let assignment = format!(r#"{{"client_secret":"{secret}","grant_type":"client_credentials"}}"#);
    let m = engine
        .scan(&assignment)
        .mutated
        .expect("assignment not mutated");
    assert!(
        !m.contains(&secret) && m.contains(r#""client_secret":"#) && m.contains("grant_type"),
        "{m}"
    );

    // Padding is credential bytes: it must fall inside the mask.
    let padded = format!("Authorization: Bearer {}==", "abcdefghijklmnopqr");
    let m = engine
        .scan(&padded)
        .mutated
        .expect("padded header not mutated");
    assert!(!m.ends_with("==") && m.ends_with(REDACT_MASK), "{m}");

    let padded_assignment =
        format!(r#"{{"client_secret":"{secret}==","grant_type":"client_credentials"}}"#);
    let m = engine
        .scan(&padded_assignment)
        .mutated
        .expect("padded assignment not mutated");
    assert!(
        !m.contains(&secret) && m.contains(&format!("{REDACT_MASK}\"")),
        "{m}"
    );
}

// go: internal/guardrails/secrets_test.go::TestSecretAttributionIsExclusive
#[test]
fn secret_attribution_is_exclusive() {
    let engine = Engine::new(&["secrets"], Action::Block);
    for (text, want) in [
        (
            format!("sk-ant-{}", "api03-1234567890abcdefghijklmnopqrstuvwx"),
            "anthropic_key",
        ),
        (
            format!("sk-or-{}", "v1-0123456789abcdef0123456789abcdef"),
            "openrouter_key",
        ),
        (
            format!("sk-{}", "proj1234567890abcdefghijklmnop"),
            "openai_key",
        ),
    ] {
        let d = engine.scan(&text);
        assert_eq!(d.findings.len(), 1, "{:?}", d.findings);
        assert_eq!(d.findings[0].detector, want);
    }
}

// go: internal/guardrails/secrets_test.go::TestScanJSONMasksLabelledSecretInMapKey
#[test]
fn scan_json_masks_labelled_secret_in_map_key() {
    let engine = Engine::new(&["secrets"], Action::Mask);
    let secret = format!("s3cr3t-{}", "value-1234567890");
    let mut payload = json!({
        "model": "claude-sonnet",
        "client_secret": secret,
        "nested": {"api_key": secret},
    });
    let d = engine.scan_json(&mut payload);
    assert!(
        d.was_mutated(),
        "structured payload was not masked: {:?}",
        d.findings
    );
    for v in [&payload["client_secret"], &payload["nested"]["api_key"]] {
        let v = v.as_str().expect("lost its value");
        assert!(!v.contains(&secret) && v.contains(REDACT_MASK), "{v:?}");
    }
    assert_eq!(payload["model"], "claude-sonnet");
}

// go: internal/guardrails/secrets_test.go::TestSecretsDetectorIsIsolated
#[test]
fn secrets_detector_is_isolated() {
    let key = format!("sk-{}", "1234567890abcdefghijklmnop");
    let text = format!("Bearer {} and {key}", "abcdefghijklmnopqrstuvwx");
    assert!(
        !Engine::new(&["pii"], Action::Mask)
            .scan(&text)
            .was_mutated()
    );
    assert!(
        !Engine::new(&["injection"], Action::Mask)
            .scan(&text)
            .was_mutated()
    );
    let d = Engine::new(&["pii", "secrets"], Action::Mask).scan(&text);
    assert!(d.was_mutated() && !d.mutated.unwrap().contains(&key));
}

// go: internal/guardrails/secrets_test.go::TestMalformedProviderKeysStillMatchGenericKey
#[test]
fn malformed_provider_keys_still_match_generic_key() {
    let engine = Engine::new(&["secrets"], Action::Block);
    for text in [
        format!("sk-or-v1-{}", "a".repeat(24)),
        format!("sk-or-v1-{}", "z".repeat(40)),
        format!("sk-ant-{}", "x".repeat(16)),
    ] {
        let d = engine.scan(&text);
        assert!(
            d.findings.len() == 1 && d.findings[0].detector == "openai_key",
            "{:?}",
            d.findings
        );
        assert_eq!(d.action, Action::Block);
    }
}

// go: internal/guardrails/secrets_test.go::TestScanJSONMasksValueWhenKeyMatchesADetector
#[test]
fn scan_json_masks_value_when_key_matches_a_detector() {
    let engine = Engine::new(&["pii", "secrets"], Action::Mask);
    let key = "alice@example.com bob@example.com carol@example.com";
    let value = format!("api_key: {}", "s3cr3tvalue12345");
    let mut payload = json!({ key: value });
    let d = engine.scan_json(&mut payload); // must not panic
    assert_eq!(d.action, Action::Mask);
    assert_eq!(payload[key], format!("api_key: {REDACT_MASK}"));
    let emails = d.findings.iter().filter(|f| f.detector == "email").count();
    assert_eq!(emails, 3, "{:?}", d.findings);
}

// go: internal/guardrails/secrets_test.go::TestScanJSONSurvivesSecretBearingKey
#[test]
fn scan_json_survives_secret_bearing_key() {
    let engine = Engine::new(&["secrets"], Action::Mask);
    let key = format!("sk-{}", "proj1234567890abcdefghijklmnop");
    let mut payload = json!({ key.as_str(): "nothing to see here" });
    let d = engine.scan_json(&mut payload);
    assert_eq!(payload[&key], "nothing to see here");
    assert!(
        d.findings.len() == 1 && d.findings[0].detector == "openai_key",
        "{:?}",
        d.findings
    );
}

// ---------- custom_test.go ----------

fn custom(name: &str, regex: &str, replacement: &str) -> CustomPattern {
    CustomPattern {
        name: name.into(),
        regex: regex.into(),
        replacement: replacement.into(),
    }
}

// go: internal/guardrails/custom_test.go::TestCustomPatternBlock
#[test]
fn custom_pattern_block() {
    let e = Engine::with_custom(
        &[],
        Action::Block,
        &[custom(
            "project_code",
            r"\bPROJ-[0-9]{4,}\b",
            "[CONFIDENTIAL]",
        )],
    );
    assert!(e.enabled());
    let d = e.scan("Refactor PROJ-10294 to use new router");
    assert_eq!(d.action, Action::Block);
    assert_eq!(d.findings.len(), 1);
    assert_eq!(d.findings[0].detector, "project_code");
    assert_eq!(d.findings[0].entity, "CUSTOM_PATTERN");
}

// go: internal/guardrails/custom_test.go::TestCustomPatternMaskDefault
#[test]
fn custom_pattern_mask_default() {
    let e = Engine::with_custom(
        &[],
        Action::Mask,
        &[custom("order_id", r"\bORDER-\d+\b", "")],
    );
    let d = e.scan("Processing ORDER-98124 now");
    assert_eq!(d.action, Action::Mask);
    let m = d.mutated.unwrap();
    assert!(
        m.contains("[REDACTED]") && !m.contains("ORDER-98124"),
        "{m}"
    );
}

// go: internal/guardrails/custom_test.go::TestCustomPatternMaskCustomReplacement
#[test]
fn custom_pattern_mask_custom_replacement() {
    let e = Engine::with_custom(
        &[],
        Action::Mask,
        &[custom(
            "secret_token",
            r"\bsec_[a-zA-Z0-9]{8}\b",
            "[SECRET]",
        )],
    );
    let d = e.scan("Token: sec_a1b2c3d4 is active");
    let m = d.mutated.unwrap();
    assert!(m.contains("[SECRET]") && !m.contains("sec_a1b2c3d4"), "{m}");
}

// go: internal/guardrails/custom_test.go::TestCustomPatternLogOnly
#[test]
fn custom_pattern_log_only() {
    let e = Engine::with_custom(
        &[],
        Action::LogOnly,
        &[custom("internal_kw", r"(?i)\bconfidential\b", "")],
    );
    let d = e.scan("This document is CONFIDENTIAL.");
    assert_eq!(d.action, Action::LogOnly);
    assert!(d.mutated.is_none());
    assert_eq!(d.findings.len(), 1);
}

// ---------- bearer_scheme_test.go ----------

// go: internal/guardrails/bearer_scheme_test.go::TestBearerSchemeValueIsMaskedAtAnyLength
#[test]
fn bearer_scheme_value_is_masked_at_any_length() {
    let engine = Engine::new(&["secrets"], Action::Mask);
    let mut payload = json!({"content": format!("Authorization: {}{} {}", "Bea", "rer", "abc123")});
    let d = engine.scan_json(&mut payload);
    assert!(!d.findings.is_empty(), "{d:?}");
    let v = payload["content"].as_str().unwrap();
    assert!(!v.contains("abc123"), "{v:?}");
    assert!(v.starts_with("Authorization: Bearer "), "{v:?}");
    assert!(v.contains(REDACT_MASK), "{v:?}");
}

// go: internal/guardrails/bearer_scheme_test.go::TestBearerMaskKeepsTheSchemeLabel
#[test]
fn bearer_mask_keeps_the_scheme_label() {
    let engine = Engine::new(&["secrets"], Action::Mask);
    let text = format!("{}{} {}", "Bea", "rer", "short-token");
    let d = engine.scan(&text);
    assert_eq!(
        d.mutated.as_deref(),
        Some(format!("Bearer {REDACT_MASK}").as_str())
    );
}

// ---------- secret gate ----------

// go: internal/guardrails/secret_gate_test.go::TestSecretGateMatchesEveryDetectorSample
#[test]
fn secret_gate_matches_every_detector_sample() {
    for (_, text, detector) in secret_samples() {
        assert!(
            has_secret_shape(text.as_bytes()),
            "{detector} sample {text:?} carries no gate literal"
        );
    }
}

// go: internal/guardrails/secret_gate_test.go::TestSecretGateMatchesCaseVariants
#[test]
fn secret_gate_matches_case_variants() {
    for text in [
        format!("sk-{}", "ABCDEFGHIJKLMNOPQRST"),
        format!("BEARER {}", "abcdefghijklmnopqrstuvwx"),
        format!("PASSWORD={}", "s3cr3t-value-12345"),
        format!("akia{}", "A1B2A1B2A1B2A1B2"),
        "Hf_AbCdEfGhIjKlMnOpQrStUvWxYz1234".to_owned(),
    ] {
        assert!(has_secret_shape(text.as_bytes()), "{text:?}");
    }
}

// go: internal/guardrails/secret_gate_test.go::TestSecretGateLeavesOrdinaryBodiesClean
#[test]
fn secret_gate_leaves_ordinary_bodies_clean() {
    for text in [
        r#""max_tokens":512"#,
        r#"{"model":"gpt-4o","messages":[{"role":"user","content":"explain quicksort"}]}"#,
        r#""tools":[{"name":"get_weather","description":"look up a city"}]"#,
        r#""temperature":0.7,"stream":true"#,
    ] {
        assert!(!has_secret_shape(text.as_bytes()), "{text:?}");
    }
}

// go: internal/guardrails/secret_gate_spellings_test.go::TestSecretGateCoversEveryLabelledSpelling
#[test]
fn secret_gate_covers_every_labelled_spelling() {
    let labels = [
        "api_key",
        "api-key",
        "apikey",
        "secret_key",
        "secret-key",
        "secretkey",
        "client_secret",
        "client-secret",
        "clientsecret",
        "access_key",
        "access-key",
        "accesskey",
        "access_token",
        "access-token",
        "accesstoken",
        "auth_token",
        "auth-token",
        "authtoken",
        "refresh_token",
        "refresh-token",
        "refreshtoken",
        "private_token",
        "private-token",
        "privatetoken",
        "password",
        "passwd",
    ];
    for label in labels {
        let body = format!(r#"{{"{label}":"abcdef1234567890"}}"#);
        assert!(
            !Engine::new(&["secrets"], Action::Mask)
                .scan(&body)
                .findings
                .is_empty(),
            "{label} no longer fires labelled_secret"
        );
        assert!(has_secret_shape(body.as_bytes()), "{label} skips the gate");
    }
}

// ---------- sse_frame_remap_test.go ----------

// go: internal/guardrails/sse_frame_remap_test.go::TestRemapEmitsReplacementOnce
#[test]
fn remap_emits_replacement_once() {
    #[allow(clippy::type_complexity)]
    let cases: [(&str, &str, &str, &[usize], &[&str]); 5] = [
        (
            "change starts at a frame boundary",
            "abcdefSECRET",
            "abcdef[REDACTED]",
            &[6, 6],
            &["abcdef", "[REDACTED]"],
        ),
        ("empty first frame", "", "[X]", &[0, 6], &["", "[X]"]),
        (
            "zero-length middle span",
            "abcdefgh",
            "abc[X]efgh",
            &[3, 0, 5],
            &["abc", "", "[X]efgh"],
        ),
        (
            "insertion after the last frame",
            "abcdef",
            "abcdef[X]",
            &[6],
            &["abcdef[X]"],
        ),
        (
            "unchanged text stays split by its spans",
            "abcdefg",
            "abcdefg",
            &[3, 0, 4],
            &["abc", "", "defg"],
        ),
    ];
    for (name, original, masked, spans, want) in cases {
        let got = remap_frames(original, masked, spans);
        assert_eq!(got.concat(), masked, "{name}");
        assert_eq!(got, want, "{name}");
    }
}

// ---------- bulk_query_test.go / resolver_memo_test.go ----------

type Rows = HashMap<ScopeKey, Vec<PolicyRow>>;

fn key(scope: &str, id: &str) -> ScopeKey {
    (scope.to_owned(), id.to_owned())
}

fn row(cfg: &str) -> Vec<PolicyRow> {
    vec![PolicyRow {
        config: cfg.to_owned(),
    }]
}

struct BulkStore {
    per_scope: AtomicUsize,
    bulk: AtomicUsize,
    rows: Rows,
}

impl PolicyStore for BulkStore {
    fn list_guardrail_policies(
        &self,
        s: &str,
        id: &str,
    ) -> Result<Vec<PolicyRow>, PolicyStoreError> {
        self.per_scope.fetch_add(1, Ordering::SeqCst);
        Ok(self.rows.get(&key(s, id)).cloned().unwrap_or_default())
    }
    fn list_all_guardrail_policies(&self) -> Option<Result<Rows, PolicyStoreError>> {
        self.bulk.fetch_add(1, Ordering::SeqCst);
        Some(Ok(self.rows.clone()))
    }
}

struct PerScopeStore {
    calls: AtomicUsize,
    rows: Rows,
}

impl PolicyStore for PerScopeStore {
    fn list_guardrail_policies(
        &self,
        s: &str,
        id: &str,
    ) -> Result<Vec<PolicyRow>, PolicyStoreError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.rows.get(&key(s, id)).cloned().unwrap_or_default())
    }
}

// go: internal/guardrails/bulk_query_test.go::TestResolveUsesOneBulkQueryForTheWholeChain
#[test]
fn resolve_uses_one_bulk_query_for_the_whole_chain() {
    let store = BulkStore {
        per_scope: 0.into(),
        bulk: 0.into(),
        rows: Rows::from([
            (key("global", ""), row(r#"{"detectors":["email"]}"#)),
            (
                key("provider", "mock"),
                row(r#"{"detectors":["ssn"],"action":"block"}"#),
            ),
            (
                key("model", "mock-model"),
                row(r#"{"detectors":["phone"],"action":"mask"}"#),
            ),
        ]),
    };
    let t = Target {
        provider: "mock".into(),
        model: "mock-model".into(),
        api_key_id: "key-1".into(),
    };
    assert!(resolve(Some(&store), &t).unwrap().is_some());
    assert_eq!(store.bulk.load(Ordering::SeqCst), 1);
    assert_eq!(store.per_scope.load(Ordering::SeqCst), 0);
}

// go: internal/guardrails/bulk_query_test.go::TestResolveWithoutTheBulkCapabilityStillWorks
#[test]
fn resolve_without_the_bulk_capability_still_works() {
    let store = PerScopeStore {
        calls: 0.into(),
        rows: Rows::from([(key("global", ""), row(r#"{"detectors":["email"]}"#))]),
    };
    let t = Target {
        provider: "mock".into(),
        model: "mock-model".into(),
        ..Target::default()
    };
    assert!(resolve(Some(&store), &t).unwrap().is_some());
    assert_eq!(store.calls.load(Ordering::SeqCst), 3, "the chain's links");
}

// go: internal/guardrails/bulk_query_test.go::TestBulkResolveMatchesPerScopeResolve
#[test]
fn bulk_resolve_matches_per_scope_resolve() {
    let rows = Rows::from([
        (
            key("global", ""),
            row(r#"{"detectors":["email"],"action":"mask"}"#),
        ),
        (
            key("provider", "mock"),
            row(r#"{"detectors":["email","ssn"],"action":"block"}"#),
        ),
        (
            key("model", "mock-model"),
            row(r#"{"detectors":["phone"],"action":"allow"}"#),
        ),
        (
            key("apikey", "other-key"),
            row(r#"{"detectors":["never"],"action":"block"}"#),
        ),
        (key("provider", "broken"), row("not json")),
    ]);
    let bulk = BulkStore {
        per_scope: 0.into(),
        bulk: 0.into(),
        rows: rows.clone(),
    };
    let per = PerScopeStore {
        calls: 0.into(),
        rows,
    };
    let t = |p: &str, m: &str, k: &str| Target {
        provider: p.into(),
        model: m.into(),
        api_key_id: k.into(),
    };
    for target in [
        t("", "", ""),
        t("mock", "", ""),
        t("", "mock-model", ""),
        t("mock", "mock-model", ""),
        t("mock", "mock-model", "key-1"),
        t("broken", "", ""),
        t("mock", "no-policy-here", ""),
    ] {
        let (b, p) = (
            resolve(Some(&bulk), &target).unwrap(),
            resolve(Some(&per), &target).unwrap(),
        );
        assert_eq!(b.is_none(), p.is_none(), "{target:?}");
        if let (Some(b), Some(p)) = (b, p) {
            assert_eq!(format!("{b:?}"), format!("{p:?}"), "{target:?}");
        }
    }
}

struct CountingStore {
    calls: Mutex<HashMap<String, usize>>,
    by_scope: HashMap<String, Vec<PolicyRow>>,
}

impl CountingStore {
    fn total(&self) -> usize {
        self.calls.lock().values().sum()
    }
}

impl PolicyStore for CountingStore {
    fn list_guardrail_policies(
        &self,
        s: &str,
        id: &str,
    ) -> Result<Vec<PolicyRow>, PolicyStoreError> {
        *self.calls.lock().entry(format!("{s}/{id}")).or_default() += 1;
        Ok(self
            .by_scope
            .get(&format!("{s}/{id}"))
            .cloned()
            .unwrap_or_default())
    }
}

// go: internal/guardrails/resolver_memo_test.go::TestResolveForRequestMemoizesPerTarget
#[test]
fn resolve_for_request_memoizes_per_target() {
    let store = CountingStore {
        calls: Mutex::default(),
        by_scope: HashMap::from([(
            "global/".to_owned(),
            row(r#"{"detectors":["pii"],"action":"block"}"#),
        )]),
    };
    let target = Target {
        api_key_id: "k1".into(),
        model: "m1".into(),
        ..Target::default()
    };
    let memo = ResolveMemo::new();
    let e = resolve_for_request(Some(&memo), Some(&store), &target).unwrap();
    assert!(e.is_some_and(|e| e.enabled()));
    assert_eq!(store.total(), 3, "global, model, apikey");
    assert!(
        resolve_for_request(Some(&memo), Some(&store), &target)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        store.total(),
        3,
        "second resolution of the same target queried again"
    );
    let k2 = Target {
        api_key_id: "k2".into(),
        ..target.clone()
    };
    resolve_for_request(Some(&memo), Some(&store), &k2).unwrap();
    assert_eq!(store.total(), 6);
    resolve_for_request(Some(&ResolveMemo::new()), Some(&store), &target).unwrap();
    assert_eq!(store.total(), 9, "nothing may be stale across requests");
}

// go: internal/guardrails/resolver_memo_test.go::TestResolveForRequestMemoizesNilEngine
#[test]
fn resolve_for_request_memoizes_nil_engine() {
    let store = CountingStore {
        calls: Mutex::default(),
        by_scope: HashMap::new(),
    };
    let target = Target {
        api_key_id: "k1".into(),
        ..Target::default()
    };
    let memo = ResolveMemo::new();
    assert!(
        resolve_for_request(Some(&memo), Some(&store), &target)
            .unwrap()
            .is_none()
    );
    assert_eq!(store.total(), 2, "global, apikey");
    for _ in 0..5 {
        assert!(
            resolve_for_request(Some(&memo), Some(&store), &target)
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(store.total(), 2);
    resolve_for_request(None, Some(&store), &target).unwrap();
    assert_eq!(store.total(), 4, "no memo must not reuse anything");
}
