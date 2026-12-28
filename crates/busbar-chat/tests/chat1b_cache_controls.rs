use http::{HeaderMap, HeaderValue};
use busbar_chat::lanes::cache::parse_cache_control;

// go: internal/handlers/chat/cache_control_test.go::TestChatHandler_CacheBypassHeaderForcesFresh
#[test]
fn cache_bypass_header_forces_cache_miss() {
    for value in ["no-cache", "bypass"] {
        let mut headers = HeaderMap::new();
        headers.insert("x-busbar-cache", HeaderValue::from_static(value));
        assert!(parse_cache_control(&headers).bypass, "{value}");
    }
}

// go: internal/handlers/chat/cache_control_test.go::TestChatHandler_ForceRefreshSkipsLookupStoresFresh
#[test]
fn force_refresh_headers_skip_lookup_but_allow_store() {
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-portkey-cache-force-refresh",
        HeaderValue::from_static("true"),
    );
    assert!(parse_cache_control(&headers).force_refresh);

    headers.insert("x-busbar-cache", HeaderValue::from_static("force-refresh"));
    assert!(parse_cache_control(&headers).force_refresh);
}
