use busbar_providers::antigravity_ban::{
    extract_appeal_url, is_antigravity_tos_violation, is_google_appeal_url,
    looks_like_account_deactivated, redact_appeal_urls,
};

const TOS_BAN_BODY: &str = r#"{
  "error": {
    "code": 403,
    "message": "This service has been disabled in this account for violation of Terms of Service. Please submit an appeal to continue using this product.",
    "status": "PERMISSION_DENIED",
    "details": [{
      "@type": "type.googleapis.com/google.rpc.ErrorInfo",
      "reason": "TOS_VIOLATION",
      "domain": "cloudcode-pa.googleapis.com",
      "metadata": {
        "uiMessage": "true",
        "appeal_url": "https://forms.gle/hGzM9MEUv2azZsrb9",
        "appeal_url_link_text": "Submit Appeal"
      }
    }]
  }
}"#;

// go: internal/providers/antigravity_ban_test.go::TestIsAntigravityTOSViolation
#[test]
fn go_is_antigravity_tos_violation() {
    for (name, status, body, want) in [
        ("exact ban", 403, TOS_BAN_BODY, true),
        (
            "reason without metadata",
            403,
            r#"{"error":{"code":403,"status":"PERMISSION_DENIED","details":[{"reason":"TOS_VIOLATION"}]}}"#,
            true,
        ),
        (
            "cloudcode permission denied",
            403,
            r#"{"error":{"status":"PERMISSION_DENIED","details":[{"domain":"cloudcode-pa.googleapis.com"}]}}"#,
            true,
        ),
        (
            "sentence",
            403,
            r#"{"error":{"message":"this service has been disabled in this account for violation"}}"#,
            true,
        ),
        (
            "unrelated 403",
            403,
            r#"{"error":{"message":"Access denied"}}"#,
            false,
        ),
        ("ban status 200", 200, TOS_BAN_BODY, false),
        ("malformed JSON", 403, "not json", false),
        ("empty body", 403, "", false),
        ("ban at 429", 429, TOS_BAN_BODY, false),
    ] {
        assert_eq!(
            is_antigravity_tos_violation(status, body.as_bytes()),
            want,
            "{name}"
        );
    }
}

// go: internal/providers/antigravity_ban_test.go::TestExtractAppealURL
#[test]
fn go_extract_appeal_url() {
    assert_eq!(
        extract_appeal_url(TOS_BAN_BODY.as_bytes()).as_deref(),
        Some("https://forms.gle/hGzM9MEUv2azZsrb9")
    );
    for body in [
        r#"{"error":{"details":[{"reason":"TOS_VIOLATION"}]}}"#,
        r#"{"error":{"status":"PERMISSION_DENIED","details":[{"domain":"cloudcode-pa.googleapis.com","metadata":{"appeal_url":"https://evil.example/x"}}]}}"#,
        r#"{"error":{"message":"no link"}}"#,
        "broken",
    ] {
        assert!(extract_appeal_url(body.as_bytes()).is_none(), "{body}");
    }
    for (body, want) in [
        (
            r#"{"error":{"details":[{"metadata":{"validationUrl":"https://forms.gle/second"}}]}}"#,
            "https://forms.gle/second",
        ),
        (
            r#"{"appeal_url":"https://forms.gle/third"}"#,
            "https://forms.gle/third",
        ),
        (
            r#"{"error":{"details":[{"metadata":{"appeal_url":"https:\/\/forms.gle\/abc\/def"}}]}}"#,
            "https://forms.gle/abc/def",
        ),
        (
            r#"{"error":{"details":[{"metadata":{"appeal_url":"verify at https://accounts.google.com/c?x=1\\extra then"}}]}}"#,
            "https://accounts.google.com/c?x=1",
        ),
        (
            r#"{"error":{"details":[{"metadata":{"appeal_url":"https://accounts.google.com.evil.com/x or https://accounts.google.com/real"}}]}}"#,
            "https://accounts.google.com/real",
        ),
    ] {
        assert_eq!(
            extract_appeal_url(body.as_bytes()).as_deref(),
            Some(want),
            "{body}"
        );
    }
}

// go: internal/providers/antigravity_ban_test.go::TestIsGoogleAppealURL
#[test]
fn go_is_google_appeal_url() {
    for (raw, want) in [
        ("https://forms.gle/hGzM9MEUv2azZsrb9", true),
        ("https://docs.google.com/forms/d/e/FAKE/viewform", true),
        ("https://accounts.google.com/o/oauth2/auth", true),
        ("HTTPS://FORMS.GLE/XYZ", true),
        (r#"https:\/\/forms.gle\/abc"#, true),
        ("https://docs.google.com/document/d/FAKE", false),
        ("https://docs.google.com/spreadsheets/FAKE", false),
        ("https://evil.example/x", false),
        ("http://forms.gle/hGzM9MEUv2azZsrb9", false),
        ("not a url", false),
        ("", false),
    ] {
        assert_eq!(is_google_appeal_url(raw), want, "{raw}");
    }
}

// go: internal/providers/antigravity_ban_test.go::TestLooksLikeAccountDeactivated
#[test]
fn go_looks_like_account_deactivated() {
    assert!(looks_like_account_deactivated(TOS_BAN_BODY));
    assert!(looks_like_account_deactivated(
        "your account has been suspended"
    ));
    for text in [
        "invalid api key",
        "",
        r#"{"error":{"code":"tos_violation","message":"Your request violates our Terms of Service"}}"#,
        "Cannot summarise the tos_violation clause of the terms of service",
    ] {
        assert!(!looks_like_account_deactivated(text), "{text}");
    }
    assert!(looks_like_account_deactivated(
        r#"{"error":{"code":403,"message":"Dieser Dienst wurde gesperrt.","status":"PERMISSION_DENIED","details":[{"reason":"TOS_VIOLATION","domain":"cloudcode-pa.googleapis.com"}]}}"#
    ));
}

// go: internal/providers/antigravity_ban_test.go::TestRedactAppealURLs
#[test]
fn go_redact_appeal_urls() {
    assert_eq!(
        redact_appeal_urls(TOS_BAN_BODY),
        TOS_BAN_BODY.replace("https://forms.gle/hGzM9MEUv2azZsrb9", "[verification-url]")
    );
    for (text, want) in [
        ("plain text, no links here", "plain text, no links here"),
        (
            "see https://evil.example/x and https://forms.gle/hGzM9MEUv2azZsrb9",
            "see https://evil.example/x and [verification-url]",
        ),
        (
            r#"{"url":"https://accounts.google.com/c?x=1&token=secret"}"#,
            r#"{"url":"[verification-url]"}"#,
        ),
        ("", ""),
    ] {
        assert_eq!(redact_appeal_urls(text), want);
    }
}
