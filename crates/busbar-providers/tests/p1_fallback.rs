use busbar_providers::errors::{RETRYABLE_STATUS_CODES, fallback_trigger_set};

// go: internal/providers/providers_fallback_trigger_test.go::TestFallbackTriggerSet
#[test]
fn fallback_trigger_override_replaces_or_defaults() {
    for invalid in ["", "[]", "null", "  ", "[400,]", r#"{"a":1}"#] {
        assert_eq!(
            fallback_trigger_set(invalid),
            RETRYABLE_STATUS_CODES,
            "{invalid:?}"
        );
    }
    assert_eq!(fallback_trigger_set("[400,418]"), [400, 418]);
    assert!(!fallback_trigger_set("[400]").contains(&429));
}
