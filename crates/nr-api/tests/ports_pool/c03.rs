//! Batch of ported Go tests.

#[test]
// The guard's half of the host-normalization contract; the connect half is pinned in nr-server.
fn hostname_normalization_matches_go_cases() {
    for (input, expected) in [
        ("LocalHost.", "localhost"),
        ("EXAMPLE.COM...", "example.com"),
        ("example.com", "example.com"),
        (".", ""),
    ] {
        assert_eq!(
            nr_api::handlerutil::ssrf::normalize_host(input),
            expected,
            "{input}"
        );
    }
}
