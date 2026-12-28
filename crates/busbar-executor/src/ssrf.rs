use serde_json::{Map, Value};

/// Go `strconv.ParseBool`: the only spellings it accepts.
fn parse_bool(raw: &str) -> Option<bool> {
    match raw {
        "1" | "t" | "T" | "TRUE" | "true" | "True" => Some(true),
        "0" | "f" | "F" | "FALSE" | "false" | "False" => Some(false),
        _ => None,
    }
}

/// `ALLOW_PRIVATE_NETWORKING` semantics: unset defaults to allowed (a gateway is run by an
/// operator who controls its upstreams); a set value is parsed as a bool and an
/// unparseable one fails closed.
fn global_flag(raw: Option<&str>) -> bool {
    raw.is_none_or(|value| parse_bool(value.trim()).unwrap_or(false))
}

/// Process-wide default from the environment (Go `IsPrivateNetworkingAllowed`).
pub fn global_private_networking_allowed() -> bool {
    global_flag(std::env::var("ALLOW_PRIVATE_NETWORKING").ok().as_deref())
}

/// Whether a request may reach private/reserved targets: the per-connection opt-in or the
/// process-wide default.
pub fn private_networking_allowed(conn_data: &Map<String, Value>) -> bool {
    conn_data
        .get("allowPrivateNetworking")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || global_private_networking_allowed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;

    // go: internal/proxy/ssrf_test.go::TestNewSafeDialer_PermitsPrivateWhenAllowed
    // go: internal/proxy/ssrf_test.go::TestNewSafeDialer_BlocksPrivateWhenForbidden
    #[test]
    fn global_flag_defaults_open_and_fails_closed() {
        assert!(global_flag(None));
        for allowed in ["true", "1", "T", " True ", "TRUE"] {
            assert!(global_flag(Some(allowed)), "{allowed}");
        }
        for blocked in [
            "false", "0", "F", " false ", "FALSE", "yes", "", "tru", "on",
        ] {
            assert!(!global_flag(Some(blocked)), "{blocked:?}");
        }
    }

    // go: internal/proxy/ssrf_test.go::TestNewSafeDialer_PermitsPrivateViaContextOptIn
    #[test]
    fn connection_flag_is_strict_bool() {
        let conn = |value: Value| {
            let mut map = Map::new();
            map.insert("allowPrivateNetworking".into(), value);
            map
        };
        // The string form is never a bool opt-in; only the global default can admit it.
        let global = global_private_networking_allowed();
        assert_eq!(
            private_networking_allowed(&conn(Value::String("true".into()))),
            global
        );
        assert!(private_networking_allowed(&conn(Value::Bool(true))));
    }

    // go: internal/proxy/ssrf_test.go::TestIsPrivateIP
    #[test]
    fn is_private_ip_table() {
        let cases = [
            ("127.0.0.1", true),
            ("127.0.0.2", true),
            ("127.255.255.254", true),
            ("10.0.0.1", true),
            ("10.255.255.254", true),
            ("172.16.0.1", true),
            ("172.31.255.254", true),
            ("192.168.0.1", true),
            ("192.168.1.254", true),
            ("169.254.169.254", true),
            ("169.254.1.1", true),
            ("0.0.0.0", true),
            ("::1", true),
            ("fe80::1", true),
            ("fc00::1", true),
            ("fd00::1", true),
            ("::ffff:127.0.0.1", true),
            ("::ffff:10.0.0.1", true),
            ("::ffff:169.254.169.254", true),
            ("100.100.100.200", true),
            ("8.8.8.8", false),
            ("1.1.1.1", false),
            ("93.184.216.34", false),
            ("2606:4700:4700::1111", false),
        ];
        for (ip, want) in cases {
            let parsed: IpAddr = ip.parse().unwrap();
            assert_eq!(busbar_resilience::netguard::is_private_ip(parsed), want, "{ip}");
        }
    }

    // go: internal/proxy/ssrf_test.go::TestNewSafeDialer_BlocksZonedLoopbackLiteral
    #[test]
    fn zoned_loopback_literal_is_still_private() {
        let ip = busbar_resilience::netguard::parse_ip("::1%lo").expect("zoned literal parses");
        assert!(busbar_resilience::netguard::is_private_ip(ip));
    }
}
