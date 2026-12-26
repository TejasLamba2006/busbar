use std::env;
use std::time::Duration;

/// Operator override for the offered TLS curves: a colon-separated list of group names.
pub const TLS_CURVE_ENV: &str = "NINEROUTER_TLS_ECDH_CURVE";

/// Operator override (ms) for [`DEFAULT_RESPONSE_HEADER_TIMEOUT`].
pub const RESPONSE_HEADER_TIMEOUT_ENV: &str = "FETCH_CONNECT_TIMEOUT_MS";

/// Operator override (ms) for the MiniMax Code regions' response-header wait.
pub const MINIMAX_CODE_RESPONSE_HEADER_TIMEOUT_ENV: &str =
    "MINIMAX_CODE_RESPONSE_HEADERS_TIMEOUT_MS";

/// Wait for upstream response headers; a bound against a dead connection, not a generation budget.
pub const DEFAULT_RESPONSE_HEADER_TIMEOUT: Duration = Duration::from_secs(2 * 60);

/// Bound for the whole connect phase of one upstream attempt (dial, proxy CONNECT, TLS).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(45);

/// Idle keep-alive cap: edges drop idle sockets without a RST, so a longer pool poisons sockets.
pub const DEFAULT_KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(4);

/// Keeps a typo from turning the dead-connection guard into an unbounded wait.
pub const MAX_RESPONSE_HEADER_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub const DEFAULT_HTTP2_PING_TIMEOUT: Duration = Duration::from_secs(15);

/// A TLS key-exchange group the outbound transport can offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsCurve {
    X25519,
    P256,
    P384,
    P521,
    X25519MlKem768,
}

impl TlsCurve {
    /// Parse an OpenSSL-spelled group name.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "X25519" => Self::X25519,
            "P-256" => Self::P256,
            "P-384" => Self::P384,
            "P-521" => Self::P521,
            "X25519MLKEM768" => Self::X25519MlKem768,
            _ => return None,
        })
    }
}

/// Default curve list (X25519:P-256:P-384). PQ-hybrid groups are excluded because some ISP DPI
/// resets a ClientHello that leads with one.
pub const CLASSICAL_CURVE_FALLBACKS: [TlsCurve; 3] =
    [TlsCurve::X25519, TlsCurve::P256, TlsCurve::P384];

/// Curves the outbound transport offers: the classical defaults, or the list
/// `NINEROUTER_TLS_ECDH_CURVE` names when it holds at least one known group.
pub fn tls_curve_preferences() -> Vec<TlsCurve> {
    tls_curve_preferences_with(&env_raw)
}

/// Looks an environment variable up by name (empty when unset); injectable so tests never touch
/// the process environment.
pub type EnvLookup<'a> = &'a dyn Fn(&str) -> String;

/// [`tls_curve_preferences`] over an explicit environment.
pub fn tls_curve_preferences_with(env: EnvLookup) -> Vec<TlsCurve> {
    parse_curve_preferences(&env(TLS_CURVE_ENV))
}

fn parse_curve_preferences(raw: &str) -> Vec<TlsCurve> {
    let curves: Vec<TlsCurve> = if raw.trim().is_empty() {
        Vec::new()
    } else {
        raw.split(':')
            .filter_map(|n| TlsCurve::from_name(n.trim()))
            .collect()
    };
    if curves.is_empty() {
        CLASSICAL_CURVE_FALLBACKS.to_vec()
    } else {
        curves
    }
}

/// Connection pooling and timeouts for upstream transports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpTransportConfig {
    pub max_idle_conns: usize,
    /// Per-host idle cap; the stdlib default of 2 thrashes connections under high concurrency.
    pub max_idle_conns_per_host: usize,
    pub idle_conn_timeout: Duration,
    pub tls_handshake_timeout: Duration,
    pub expect_continue_timeout: Duration,
    pub response_header_timeout: Duration,
    /// Idle time before an HTTP/2 connection is probed with a PING; zero disables the probe.
    pub http2_ping_idle_timeout: Duration,
    /// Wait for a PING acknowledgement before the connection is closed as dead.
    pub http2_ping_timeout: Duration,
}

impl HttpTransportConfig {
    /// High-throughput production defaults, with env overrides for the keep-alive TTL and the
    /// HTTP/2 PING probe applied.
    pub fn from_env() -> Self {
        Self::from_env_with(&env_raw)
    }

    /// [`Self::from_env`] over an explicit environment.
    pub fn from_env_with(env: EnvLookup) -> Self {
        Self {
            max_idle_conns: 256,
            max_idle_conns_per_host: 128,
            idle_conn_timeout: resolve_keep_alive_timeout_with(env),
            tls_handshake_timeout: Duration::from_secs(10),
            expect_continue_timeout: Duration::from_secs(1),
            response_header_timeout: DEFAULT_RESPONSE_HEADER_TIMEOUT,
            http2_ping_idle_timeout: resolve_http2_ping_idle_timeout_with(env),
            http2_ping_timeout: resolve_http2_ping_timeout_with(env),
        }
    }

    /// Apply the `FETCH_CONNECT_TIMEOUT_MS` override. Resolved at use time, not construction,
    /// because `.env` is synced into the environment after startup; an explicit non-default
    /// `response_header_timeout` always wins.
    pub fn resolved(self) -> Self {
        self.resolved_with(&env_raw)
    }

    /// [`Self::resolved`] over an explicit environment.
    pub fn resolved_with(mut self, env: EnvLookup) -> Self {
        if self.response_header_timeout == DEFAULT_RESPONSE_HEADER_TIMEOUT
            && let Some(t) = resolve_response_header_timeout_with(env)
        {
            self.response_header_timeout = t;
        }
        self
    }

    /// The transport this config describes (Go `Configure` on a fresh `http.Transport`): pool and
    /// timeout fields, HTTP/2 enabled, the dead-connection PING probe only when its idle timeout is
    /// non-zero, and the classical-first TLS curve list.
    pub fn settings(&self) -> TransportSettings {
        self.settings_with(&env_raw)
    }

    /// [`Self::settings`] over an explicit environment.
    pub fn settings_with(&self, env: EnvLookup) -> TransportSettings {
        TransportSettings {
            force_attempt_http2: true,
            max_idle_conns: self.max_idle_conns,
            max_idle_conns_per_host: self.max_idle_conns_per_host,
            idle_conn_timeout: self.idle_conn_timeout,
            tls_handshake_timeout: self.tls_handshake_timeout,
            expect_continue_timeout: self.expect_continue_timeout,
            response_header_timeout: self.response_header_timeout,
            http2_ping: (!self.http2_ping_idle_timeout.is_zero()).then_some(Http2Ping {
                send_ping_timeout: self.http2_ping_idle_timeout,
                ping_timeout: self.http2_ping_timeout,
            }),
            tls_curves: tls_curve_preferences_with(env),
        }
    }

    /// [`Self::settings`] plus the `FETCH_CONNECT_TIMEOUT_MS` override, resolved at construction
    /// time because `.env` is synced into the environment after startup. Only the default
    /// response-header timeout is overridden; an explicit value still wins.
    pub fn new_transport(&self) -> TransportSettings {
        self.new_transport_with(&env_raw)
    }

    /// [`Self::new_transport`] over an explicit environment.
    pub fn new_transport_with(&self, env: EnvLookup) -> TransportSettings {
        let mut settings = self.settings_with(env);
        if self.response_header_timeout == DEFAULT_RESPONSE_HEADER_TIMEOUT
            && let Some(timeout) = resolve_response_header_timeout_with(env)
        {
            settings.response_header_timeout = timeout;
        }
        settings
    }
}

/// HTTP/2 dead-connection probe: after `send_ping_timeout` without a frame the transport sends a
/// PING and closes the connection when no ACK arrives within `ping_timeout` (zero keeps the
/// library's own default).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Http2Ping {
    pub send_ping_timeout: Duration,
    pub ping_timeout: Duration,
}

/// Effective settings of one upstream transport, what Go writes onto its `http.Transport`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportSettings {
    pub force_attempt_http2: bool,
    pub max_idle_conns: usize,
    pub max_idle_conns_per_host: usize,
    pub idle_conn_timeout: Duration,
    pub tls_handshake_timeout: Duration,
    pub expect_continue_timeout: Duration,
    pub response_header_timeout: Duration,
    /// `None` when the probe is off (the historical behaviour).
    pub http2_ping: Option<Http2Ping>,
    pub tls_curves: Vec<TlsCurve>,
}

/// Response-header wait override from `FETCH_CONNECT_TIMEOUT_MS`, clamped to 30 minutes.
/// `None` means "keep the timeout the client already carries".
pub fn resolve_response_header_timeout_with(env: EnvLookup) -> Option<Duration> {
    env_timeout(&env(RESPONSE_HEADER_TIMEOUT_ENV))
}

/// MiniMax Code response-header wait: its own variable first, then the shared one.
pub fn resolve_minimax_code_response_header_timeout_with(env: EnvLookup) -> Option<Duration> {
    env_timeout(&env(MINIMAX_CODE_RESPONSE_HEADER_TIMEOUT_ENV))
        .or_else(|| resolve_response_header_timeout_with(env))
}

/// `FETCH_KEEPALIVE_TIMEOUT_MS`: the idle-connection TTL cap; unset or invalid keeps 4s.
pub fn resolve_keep_alive_timeout_with(env: EnvLookup) -> Duration {
    resolve_keep_alive_timeout(&env("FETCH_KEEPALIVE_TIMEOUT_MS"))
}

/// `RELAY_HTTP2_PING_IDLE_TIMEOUT` (seconds); zero or unusable disables the probe.
pub fn resolve_http2_ping_idle_timeout_with(env: EnvLookup) -> Duration {
    seconds_env_duration(&env("RELAY_HTTP2_PING_IDLE_TIMEOUT"), 0)
}

/// `RELAY_HTTP2_PING_TIMEOUT` (seconds): the wait for a PING acknowledgement; default 15s.
pub fn resolve_http2_ping_timeout_with(env: EnvLookup) -> Duration {
    seconds_env_duration(
        &env("RELAY_HTTP2_PING_TIMEOUT"),
        DEFAULT_HTTP2_PING_TIMEOUT.as_secs(),
    )
}

fn env_raw(name: &str) -> String {
    env::var(name).unwrap_or_default()
}

fn positive_ms(raw: &str) -> Option<u64> {
    raw.parse::<i64>()
        .ok()
        .filter(|ms| *ms > 0)
        .map(i64::unsigned_abs)
}

fn resolve_keep_alive_timeout(raw: &str) -> Duration {
    positive_ms(raw).map_or(DEFAULT_KEEP_ALIVE_TIMEOUT, Duration::from_millis)
}

/// Positive whole milliseconds, clamped at the ceiling.
fn env_timeout(raw: &str) -> Option<Duration> {
    positive_ms(raw).map(|ms| Duration::from_millis(ms).min(MAX_RESPONSE_HEADER_TIMEOUT))
}

fn seconds_env_duration(raw: &str, fallback_seconds: u64) -> Duration {
    let secs = raw
        .parse::<i64>()
        .ok()
        .filter(|s| *s >= 0)
        .map_or(fallback_seconds, i64::unsigned_abs);
    Duration::from_secs(secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curve_preferences() {
        assert_eq!(parse_curve_preferences(""), CLASSICAL_CURVE_FALLBACKS);
        assert_eq!(
            parse_curve_preferences("P-256:X25519"),
            [TlsCurve::P256, TlsCurve::X25519]
        );
        for raw in ["  ", "nonsense"] {
            assert_eq!(
                parse_curve_preferences(raw),
                CLASSICAL_CURVE_FALLBACKS,
                "{raw:?}"
            );
        }
        // unknown names are skipped, known ones kept in order
        assert_eq!(
            parse_curve_preferences("bogus: P-521 :X25519MLKEM768"),
            [TlsCurve::P521, TlsCurve::X25519MlKem768]
        );
    }

    #[test]
    fn keep_alive_timeout() {
        assert_eq!(
            resolve_keep_alive_timeout("2500"),
            Duration::from_millis(2500)
        );
        for raw in ["", "not-a-number", "0", "-1"] {
            assert_eq!(
                resolve_keep_alive_timeout(raw),
                DEFAULT_KEEP_ALIVE_TIMEOUT,
                "{raw:?}"
            );
        }
    }

    #[test]
    fn http2_ping_seconds() {
        assert_eq!(seconds_env_duration("", 0), Duration::ZERO);
        assert_eq!(seconds_env_duration("0", 15), Duration::ZERO);
        assert_eq!(seconds_env_duration("30", 0), Duration::from_secs(30));
        assert_eq!(seconds_env_duration("not-a-number", 0), Duration::ZERO);
        assert_eq!(seconds_env_duration("-5", 0), Duration::ZERO);
        assert_eq!(seconds_env_duration("", 15), DEFAULT_HTTP2_PING_TIMEOUT);
        assert_eq!(seconds_env_duration("5", 15), Duration::from_secs(5));
        assert_eq!(
            seconds_env_duration("not-a-number", 15),
            DEFAULT_HTTP2_PING_TIMEOUT
        );
    }

    #[test]
    fn response_header_timeout() {
        let ten_min = Some(Duration::from_secs(600));
        for (raw, want) in [
            ("", None),
            ("0", None),
            ("-5", None),
            ("ten", None),
            ("600000", ten_min),
            ("999999999", Some(MAX_RESPONSE_HEADER_TIMEOUT)),
            ("9223372036855", Some(MAX_RESPONSE_HEADER_TIMEOUT)),
        ] {
            assert_eq!(env_timeout(raw), want, "{raw:?}");
        }
    }

    #[test]
    fn minimax_falls_back_to_shared_value() {
        // the shared resolver is exercised through env_timeout; mirror the chain on raw values
        let chain =
            |minimax: &str, shared: &str| env_timeout(minimax).or_else(|| env_timeout(shared));
        let mins = |m: u64| Some(Duration::from_secs(60 * m));
        assert_eq!(chain("", ""), None);
        assert_eq!(chain("", "600000"), mins(10));
        assert_eq!(chain("180000", "60000"), mins(3));
        for bad in ["", "0", "-5", "ten"] {
            assert_eq!(chain(bad, "120000"), mins(2), "{bad:?}");
        }
        assert_eq!(chain("999999999", ""), Some(MAX_RESPONSE_HEADER_TIMEOUT));
        assert_eq!(
            chain("9223372036855", ""),
            Some(MAX_RESPONSE_HEADER_TIMEOUT)
        );
    }

    #[test]
    fn explicit_response_header_timeout_is_not_overridden() {
        let explicit = HttpTransportConfig {
            response_header_timeout: Duration::from_secs(30),
            ..HttpTransportConfig::from_env()
        };
        assert_eq!(
            explicit.resolved().response_header_timeout,
            Duration::from_secs(30)
        );
    }
}
