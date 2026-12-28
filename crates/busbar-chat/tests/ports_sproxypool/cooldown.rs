//! Go `proxy_cooldown_test.go`.

use std::time::{Duration, Instant};

use busbar_chat::conn_data::ConnectionData;
use busbar_chat::egress::{Route, resolve_egress_with};
use busbar_chat::proxy_pool::{
    OPENCODE_PROXY_MAX_COOLDOWN, PROXY_COOLDOWN_ENTRIES, ProxyWalk, has_proxy_cooldown_support,
    park_proxy_cooling, park_refused_proxy, proxy_cooldown_ceiling, proxy_cooldown_len,
    proxy_cooling_down, redact_proxy_url,
};
use busbar_chat::retry::{MAX_RESET_COOLDOWN, UpstreamFailure};

use crate::common::{Fixture, fixture};
use crate::{insert_pool_urls, serial};

const PROXY: &str = "socks5://user:pass@198.51.100.10:33951";
const HOUR: Duration = Duration::from_secs(3600);
const MINUTE: Duration = Duration::from_secs(60);

// go: internal/handlers/chat/proxy_cooldown_test.go::TestProxyCooldownIsKeyedByProvider
#[test]
fn proxy_cooldown_is_keyed_by_provider() {
    let _guard = serial();
    let now = Instant::now();
    park_proxy_cooling("opencode", PROXY, HOUR, now);
    assert!(
        proxy_cooling_down("opencode", PROXY, now),
        "the provider that refused the proxy must see it cooling"
    );
    assert!(
        !proxy_cooling_down("gemini", PROXY, now),
        "another provider must still be allowed to use the proxy"
    );
    assert!(
        proxy_cooling_down("opencode-zen", PROXY, now),
        "an opencode alias must share the opencode cooldown"
    );
}

// go: internal/handlers/chat/proxy_cooldown_test.go::TestProxyCooldownExpires
#[test]
fn proxy_cooldown_expires() {
    let _guard = serial();
    let now = Instant::now();
    park_proxy_cooling("opencode", PROXY, MINUTE, now);
    assert!(
        proxy_cooling_down("opencode", PROXY, now + Duration::from_secs(30)),
        "still inside the window: the proxy must be cooling"
    );
    assert!(
        !proxy_cooling_down("opencode", PROXY, now + 2 * MINUTE),
        "past the window: the proxy must be usable again"
    );
}

// go: internal/handlers/chat/proxy_cooldown_test.go::TestProxyCooldownIgnoresZeroWindow
#[test]
fn proxy_cooldown_ignores_zero_window() {
    let _guard = serial();
    let now = Instant::now();
    park_proxy_cooling("opencode", PROXY, Duration::ZERO, now);
    assert!(
        !proxy_cooling_down("opencode", PROXY, now),
        "a zero window must not park the proxy"
    );
    park_proxy_cooling("opencode", "", HOUR, now);
    assert!(
        !proxy_cooling_down("opencode", "", now),
        "an empty proxy url is not a cooldown entry"
    );
}

// go: internal/handlers/chat/proxy_cooldown_test.go::TestProxyCooldownExtendsNeverShortens
#[test]
fn proxy_cooldown_extends_never_shortens() {
    let _guard = serial();
    let now = Instant::now();
    park_proxy_cooling("opencode", PROXY, 2 * HOUR, now);
    park_proxy_cooling("opencode", PROXY, MINUTE, now);
    assert!(
        proxy_cooling_down("opencode", PROXY, now + Duration::from_secs(90 * 60)),
        "a shorter second refusal must not shorten the existing window"
    );
}

// go: internal/handlers/chat/proxy_cooldown_test.go::TestProxyCooldownsStayBounded
#[test]
fn proxy_cooldowns_stay_bounded() {
    let _guard = serial();
    let now = Instant::now();
    for index in 0..PROXY_COOLDOWN_ENTRIES * 3 {
        let url = format!("socks5://user:pass@10.0.{}.{}:1080", index / 256, index % 256);
        park_proxy_cooling("opencode", &url, HOUR, now);
    }
    assert!(
        proxy_cooldown_len() <= PROXY_COOLDOWN_ENTRIES,
        "cooldown map holds {} entries, cap is {PROXY_COOLDOWN_ENTRIES}",
        proxy_cooldown_len()
    );
}

// go: internal/handlers/chat/proxy_cooldown_test.go::TestRedactProxyURL
#[test]
fn redact_proxy_url_removes_credentials() {
    let cases = [
        (
            "userinfo is removed",
            "socks5://demoUser:demoPass@198.51.100.10:33951",
            "socks5://***@198.51.100.10:33951",
        ),
        (
            "username only is removed too",
            "socks5://someuser@proxy.example:1080",
            "socks5://***@proxy.example:1080",
        ),
        (
            "no credentials passes through",
            "http://proxy.example:8080",
            "http://proxy.example:8080",
        ),
        ("empty stays empty", "   ", ""),
        (
            "at sign after the scheme only",
            "http://proxy.example/path@2",
            "http://***@2",
        ),
    ];
    for (name, input, want) in cases {
        assert_eq!(redact_proxy_url(input), want, "{name}");
    }
}

// go: internal/handlers/chat/proxy_cooldown_test.go::TestProxyCooldownCeilingPerProvider
#[test]
fn proxy_cooldown_ceiling_per_provider() {
    assert_eq!(proxy_cooldown_ceiling("opencode"), OPENCODE_PROXY_MAX_COOLDOWN);
    assert_eq!(proxy_cooldown_ceiling("gemini"), MAX_RESET_COOLDOWN);
    assert!(
        OPENCODE_PROXY_MAX_COOLDOWN > MAX_RESET_COOLDOWN,
        "the opencode ceiling must exceed the generic cap to be worth having"
    );
}

// go: internal/handlers/chat/proxy_cooldown_test.go::TestHasProxyCooldownSupport
#[test]
fn has_proxy_cooldown_support_is_opencode_only() {
    for provider in ["opencode", "opencode-go", "opencode-zen"] {
        assert!(has_proxy_cooldown_support(provider), "{provider:?} must record proxy cooldowns");
    }
    for provider in ["gemini", "deepseek", "openai", ""] {
        assert!(
            !has_proxy_cooldown_support(provider),
            "{provider:?} must not record proxy cooldowns yet"
        );
    }
}

fn retry_after(seconds: &str) -> UpstreamFailure {
    UpstreamFailure::new(429, "").with_header("retry-after", seconds)
}

// go: internal/handlers/chat/proxy_cooldown_test.go::TestParkRefusedProxyUsesUpstreamWait
#[test]
fn park_refused_proxy_uses_the_upstream_wait() {
    let _guard = serial();
    park_refused_proxy("opencode", PROXY, &retry_after("120"));
    assert!(
        proxy_cooling_down("opencode", PROXY, Instant::now() + MINUTE),
        "the refused proxy must be cooling after the upstream's 120s window"
    );
}

// go: internal/handlers/chat/proxy_cooldown_test.go::TestParkRefusedProxyClampsToCeiling
#[test]
fn park_refused_proxy_clamps_to_the_ceiling() {
    let _guard = serial();
    let now = Instant::now();
    park_refused_proxy("opencode", PROXY, &retry_after("864000"));
    assert!(
        proxy_cooling_down("opencode", PROXY, now + OPENCODE_PROXY_MAX_COOLDOWN - MINUTE),
        "still cooling just inside the ceiling"
    );
    assert!(
        !proxy_cooling_down("opencode", PROXY, now + OPENCODE_PROXY_MAX_COOLDOWN + MINUTE),
        "the 10-day Retry-After must be clamped to the opencode ceiling"
    );
}

// go: internal/handlers/chat/proxy_cooldown_test.go::TestParkRefusedProxyIgnoresUnsupportedProviderAndMissingProxy
#[test]
fn park_refused_proxy_ignores_unsupported_provider_and_missing_proxy() {
    let _guard = serial();
    park_refused_proxy("gemini", "http://proxy.example:8080", &retry_after("120"));
    assert_eq!(proxy_cooldown_len(), 0, "an unsupported provider must park nothing");
    park_refused_proxy("opencode", "", &retry_after("120"));
    assert!(
        !proxy_cooling_down("opencode", "", Instant::now()),
        "a request with no proxy must not create a cooldown entry"
    );
    assert_eq!(proxy_cooldown_len(), 0);
}

const REFUSED: &str = "socks5://user:pass@198.51.100.10:33951";
const HEALTHY: &str = "socks5://user:pass@198.51.100.11:30259";

fn cooling_fixture(urls: &[&str]) -> Fixture {
    let f = fixture();
    insert_pool_urls(&f, "cool", "cool", "socks5", urls);
    f
}

/// Which proxy the resolver picked for a connection of `provider` bound to the pool.
fn resolved_proxy_url(f: &Fixture, provider: &str) -> String {
    let data = ConnectionData {
        provider: provider.into(),
        proxy_pool_id: "cool".into(),
        ..ConnectionData::default()
    };
    match resolve_egress_with(&f.repo, &data, "", None).expect("resolve egress").route {
        Route::Proxy { url, .. } => url,
        other => panic!("expected a proxy route, got {other:?}"),
    }
}

// go: internal/handlers/chat/proxy_cooldown_test.go::TestResolverSkipsACoolingProxyForThatProvider
#[test]
fn resolver_skips_a_cooling_proxy_for_that_provider() {
    let _guard = serial();
    let f = cooling_fixture(&[REFUSED, HEALTHY]);
    park_proxy_cooling("opencode", REFUSED, HOUR, Instant::now());
    for draw in 0..6 {
        assert_eq!(
            resolved_proxy_url(&f, "opencode"),
            HEALTHY,
            "draw {draw} must come from the healthy proxy"
        );
    }
}

// go: internal/handlers/chat/proxy_cooldown_test.go::TestResolverStillOffersTheProxyToOtherProviders
#[test]
fn resolver_still_offers_the_proxy_to_other_providers() {
    let _guard = serial();
    let f = cooling_fixture(&[REFUSED, HEALTHY]);
    park_proxy_cooling("opencode", REFUSED, HOUR, Instant::now());
    let saw_refused = (0..6).any(|_| resolved_proxy_url(&f, "gemini") == REFUSED);
    assert!(saw_refused, "gemini must still be offered the proxy opencode refused");
}

// go: internal/handlers/chat/proxy_cooldown_test.go::TestResolverFallsBackWhenEveryProxyIsCooling
#[test]
fn resolver_falls_back_when_every_proxy_is_cooling() {
    let _guard = serial();
    let f = cooling_fixture(&[REFUSED, HEALTHY]);
    for url in [REFUSED, HEALTHY] {
        park_proxy_cooling("opencode", url, HOUR, Instant::now());
    }
    let data = ConnectionData {
        provider: "opencode".into(),
        proxy_pool_id: "cool".into(),
        ..ConnectionData::default()
    };
    let walk = ProxyWalk::default();
    let egress = resolve_egress_with(&f.repo, &data, "", Some(&walk))
        .expect("an all-cooling pool must still resolve");
    assert!(
        matches!(egress.route, Route::Proxy { .. }),
        "an all-cooling pool must still dial a proxy, never go direct: {:?}",
        egress.route
    );
    assert!(
        !walk.resolved().1.is_empty(),
        "a proxy must still be named so a further refusal can be attributed"
    );
}
