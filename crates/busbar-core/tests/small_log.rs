use busbar_core::log::mask_secret;

// go: internal/log/log_test.go::TestMaskSecret
#[test]
fn mask_secret_matches_visible_prefix_and_suffix_contract() {
    for (secret, expected) in [
        ("short", "***"),
        ("sk-proj-1234567890", "sk-p...7890"),
        ("12345678", "***"),
        ("123456789", "1234...6789"),
    ] {
        assert_eq!(mask_secret(secret), expected);
    }
}
