use busbar_policy::constants::{
    CLASSICAL_CURVE_FALLBACKS, DEFAULT_HTTP2_PING_TIMEOUT, DEFAULT_KEEP_ALIVE_TIMEOUT,
    DEFAULT_RESPONSE_HEADER_TIMEOUT, HttpTransportConfig, MAX_RESPONSE_HEADER_TIMEOUT, TlsCurve,
    resolve_http2_ping_idle_timeout_with, resolve_http2_ping_timeout_with,
    resolve_keep_alive_timeout_with, resolve_minimax_code_response_header_timeout_with,
    resolve_response_header_timeout_with,
};
use std::collections::HashMap;
use std::time::Duration;

/// A fixed environment: tests never touch the process environment.
fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> String + use<> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    move |name| map.get(name).cloned().unwrap_or_default()
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn default_config() -> HttpTransportConfig {
    HttpTransportConfig::from_env_with(&env(&[]))
}

// go: internal/constants/transport_test.go::TestHTTPTransportConfig_NewTransport
#[test]
fn http_transport_config_new_transport() {
    let config = HttpTransportConfig {
        max_idle_conns: 100,
        max_idle_conns_per_host: 50,
        idle_conn_timeout: secs(45),
        tls_handshake_timeout: secs(5),
        expect_continue_timeout: secs(2),
        response_header_timeout: secs(30),
        http2_ping_idle_timeout: Duration::ZERO,
        http2_ping_timeout: Duration::ZERO,
    };
    let transport = config.new_transport_with(&env(&[]));
    assert_eq!(transport.max_idle_conns, 100);
    assert_eq!(transport.max_idle_conns_per_host, 50);
    assert_eq!(transport.idle_conn_timeout, secs(45));
    assert_eq!(transport.tls_handshake_timeout, secs(5));
    assert_eq!(transport.expect_continue_timeout, secs(2));
    assert_eq!(transport.response_header_timeout, secs(30));
}

// go: internal/constants/transport_test.go::TestHTTPTransportConfig_Configure
#[test]
fn http_transport_config_configure() {
    let config = default_config();
    let settings = config.settings_with(&env(&[]));
    assert_eq!(settings.max_idle_conns, config.max_idle_conns);
    assert_eq!(
        settings.max_idle_conns_per_host,
        config.max_idle_conns_per_host
    );
    assert!(settings.force_attempt_http2);
}

// go: internal/constants/transport_test.go::TestDefaultIdleConnTimeoutIsCapped
#[test]
fn default_idle_conn_timeout_is_capped() {
    // Edge idle windows drop idle sockets without a RST, so the pool must not hold them for 90s.
    assert_eq!(
        default_config().idle_conn_timeout,
        DEFAULT_KEEP_ALIVE_TIMEOUT
    );
}

// go: internal/constants/transport_test.go::TestResolveKeepAliveTimeoutEnvOverride
#[test]
fn resolve_keep_alive_timeout_env_override() {
    let cases = [
        ("env override", "2500", Duration::from_millis(2500)),
        (
            "unset falls back to default",
            "",
            DEFAULT_KEEP_ALIVE_TIMEOUT,
        ),
        (
            "invalid falls back to default",
            "not-a-number",
            DEFAULT_KEEP_ALIVE_TIMEOUT,
        ),
        (
            "non-positive falls back to default",
            "0",
            DEFAULT_KEEP_ALIVE_TIMEOUT,
        ),
    ];
    for (name, raw, want) in cases {
        assert_eq!(
            resolve_keep_alive_timeout_with(&env(&[("FETCH_KEEPALIVE_TIMEOUT_MS", raw)])),
            want,
            "{name}"
        );
    }
}

// go: internal/constants/transport_test.go::TestResolveHTTP2PingIdleTimeoutEnvOverride
#[test]
fn resolve_http2_ping_idle_timeout_env_override() {
    // Zero disables the probe (the historical behaviour), so unset and "0" both resolve to zero.
    let cases = [
        ("unset means disabled", "", Duration::ZERO),
        ("explicit zero is also disabled", "0", Duration::ZERO),
        ("env override", "30", secs(30)),
        (
            "invalid falls back to disabled",
            "not-a-number",
            Duration::ZERO,
        ),
        ("negative falls back to disabled", "-5", Duration::ZERO),
    ];
    for (name, raw, want) in cases {
        assert_eq!(
            resolve_http2_ping_idle_timeout_with(&env(&[("RELAY_HTTP2_PING_IDLE_TIMEOUT", raw)])),
            want,
            "{name}"
        );
    }
}

// go: internal/constants/transport_test.go::TestResolveHTTP2PingTimeoutEnvOverride
#[test]
fn resolve_http2_ping_timeout_env_override() {
    let cases = [
        (
            "unset falls back to default",
            "",
            DEFAULT_HTTP2_PING_TIMEOUT,
        ),
        ("env override", "5", secs(5)),
        (
            "invalid falls back to default",
            "not-a-number",
            DEFAULT_HTTP2_PING_TIMEOUT,
        ),
    ];
    for (name, raw, want) in cases {
        assert_eq!(
            resolve_http2_ping_timeout_with(&env(&[("RELAY_HTTP2_PING_TIMEOUT", raw)])),
            want,
            "{name}"
        );
    }
}

// go: internal/constants/transport_test.go::TestConfigureHTTP2Ping
#[test]
fn configure_http2_ping() {
    let probe = |idle: u64, ping: u64| HttpTransportConfig {
        http2_ping_idle_timeout: secs(idle),
        http2_ping_timeout: secs(ping),
        ..default_config()
    };
    // idle timeout set, ping timeout from config
    let transport = probe(30, 5).new_transport_with(&env(&[]));
    let ping = transport.http2_ping.expect("the probe must be installed");
    assert_eq!(
        (ping.send_ping_timeout, ping.ping_timeout),
        (secs(30), secs(5))
    );
    // zero idle leaves the probe off
    assert_eq!(
        probe(0, 5).new_transport_with(&env(&[])).http2_ping,
        None,
        "probe must be off when disabled"
    );
    // zero ping timeout keeps the library's own default
    let ping = probe(30, 0)
        .new_transport_with(&env(&[]))
        .http2_ping
        .expect("the probe must be installed");
    assert_eq!(ping.ping_timeout, Duration::ZERO);
}

// go: internal/constants/transport_test.go::TestResolveResponseHeaderTimeout
#[test]
fn resolve_response_header_timeout_table() {
    let ten_minutes = Some(secs(600));
    let ceiling = Some(MAX_RESPONSE_HEADER_TIMEOUT);
    let cases = [
        ("unset uses the config field", "", None),
        ("zero is ignored", "0", None),
        ("negative is ignored", "-5", None),
        ("non-numeric is ignored", "ten", None),
        ("milliseconds", "600000", ten_minutes),
        ("above the ceiling is clamped", "999999999", ceiling),
        // Just past int64-nanosecond range: clamp in milliseconds before converting.
        ("overflowing value is clamped", "9223372036855", ceiling),
    ];
    for (name, raw, want) in cases {
        assert_eq!(
            resolve_response_header_timeout_with(&env(&[("FETCH_CONNECT_TIMEOUT_MS", raw)])),
            want,
            "{name}"
        );
    }
}

// go: internal/constants/transport_test.go::TestNewTransportAppliesResponseHeaderTimeoutOverride
#[test]
fn new_transport_applies_response_header_timeout_override() {
    let overridden = env(&[("FETCH_CONNECT_TIMEOUT_MS", "600000")]);
    // default config is overridden
    assert_eq!(
        default_config()
            .new_transport_with(&overridden)
            .response_header_timeout,
        secs(600)
    );
    // explicit value wins
    let explicit = HttpTransportConfig {
        response_header_timeout: secs(30),
        ..default_config()
    };
    assert_eq!(
        explicit
            .new_transport_with(&overridden)
            .response_header_timeout,
        secs(30)
    );
    // unset keeps the default
    assert_eq!(
        default_config()
            .new_transport_with(&env(&[]))
            .response_header_timeout,
        DEFAULT_RESPONSE_HEADER_TIMEOUT
    );
}

// go: internal/constants/transport_test.go::TestDefaultConfigReachesTheTransport
#[test]
fn default_config_reaches_the_transport() {
    // The env var must travel config -> transport: read and discarded would leave no probe and no error.
    for idle in ["0", "30"] {
        let environment = env(&[("RELAY_HTTP2_PING_IDLE_TIMEOUT", idle)]);
        let config = HttpTransportConfig::from_env_with(&environment);
        let transport = config.new_transport_with(&environment);
        match config.http2_ping_idle_timeout {
            d if d.is_zero() => assert_eq!(
                transport.http2_ping, None,
                "config disables the probe but the transport has one"
            ),
            d => assert_eq!(
                transport.http2_ping.map(|p| p.send_ping_timeout),
                Some(d),
                "transport must carry the config's idle timeout"
            ),
        }
    }
}

// go: internal/constants/transport_test.go::TestResolveMinimaxCodeResponseHeaderTimeout
#[test]
fn resolve_minimax_code_response_header_timeout_table() {
    let ceiling = Some(MAX_RESPONSE_HEADER_TIMEOUT);
    let minutes = |n: u64| Some(secs(60 * n));
    let cases = [
        ("both unset keeps the client's own timeout", "", "", None),
        (
            "minimax unset falls back to the shared value",
            "",
            "600000",
            minutes(10),
        ),
        (
            "minimax wins over the shared value",
            "180000",
            "60000",
            minutes(3),
        ),
        ("empty falls back", "", "120000", minutes(2)),
        ("zero falls back", "0", "120000", minutes(2)),
        ("negative falls back", "-5", "120000", minutes(2)),
        ("non-numeric falls back", "ten", "120000", minutes(2)),
        ("above the ceiling is clamped", "999999999", "", ceiling),
        ("overflowing value is clamped", "9223372036855", "", ceiling),
    ];
    for (name, minimax, shared, want) in cases {
        let environment = env(&[
            ("MINIMAX_CODE_RESPONSE_HEADERS_TIMEOUT_MS", minimax),
            ("FETCH_CONNECT_TIMEOUT_MS", shared),
        ]);
        assert_eq!(
            resolve_minimax_code_response_header_timeout_with(&environment),
            want,
            "{name}"
        );
    }
}

fn outbound_curves(curve_env: &str) -> Vec<TlsCurve> {
    default_config()
        .new_transport_with(&env(&[("NINEROUTER_TLS_ECDH_CURVE", curve_env)]))
        .tls_curves
}

// go: internal/constants/transport_curve_fallback_test.go::TestNewTransportOffersClassicalCurveFallbacks
#[test]
fn new_transport_offers_classical_curve_fallbacks() {
    assert_eq!(
        outbound_curves(""),
        [TlsCurve::X25519, TlsCurve::P256, TlsCurve::P384]
    );
    assert_eq!(outbound_curves(""), CLASSICAL_CURVE_FALLBACKS);
}

// go: internal/constants/transport_curve_fallback_test.go::TestNewTransportCurveEnvOverride
#[test]
fn new_transport_curve_env_override() {
    assert_eq!(
        outbound_curves("P-256:X25519"),
        [TlsCurve::P256, TlsCurve::X25519]
    );
}

// go: internal/constants/transport_curve_fallback_test.go::TestNewTransportCurveEnvInvalidKeepsDefault
#[test]
fn new_transport_curve_env_invalid_keeps_default() {
    for value in ["", "  ", "nonsense"] {
        assert_eq!(
            outbound_curves(value),
            [TlsCurve::X25519, TlsCurve::P256, TlsCurve::P384],
            "NINEROUTER_TLS_ECDH_CURVE={value:?}"
        );
    }
}
