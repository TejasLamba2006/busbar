//! The egress label every usage line carries.

use busbar_chat::conn_data::ConnectionData;
use busbar_chat::egress::{assigned_pool, describe_egress};
use serde_json::{Map, Value, json};

const OPENAI: &str = "https://api.openai.com/v1/chat/completions";

fn psd(entries: &[(&str, Value)]) -> Map<String, Value> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

fn relay_pool() -> ConnectionData {
    ConnectionData {
        proxy_pool_id: "06a2c494-ef06-4d3f-a034-dad29ff3aebf".into(),
        resolved_proxy_pool: "vercel-relay".into(),
        ..ConnectionData::default()
    }
}

// go: internal/handlers/chat/egress_test.go::TestResolveEgress_ReportsThePathARequestLeftBy
#[test]
fn resolve_egress_reports_the_path_a_request_left_by() {
    let unnamed_pool = ConnectionData {
        proxy_pool_id: "06a2c494-ef06-4d3f-a034-dad29ff3aebf".into(),
        ..ConnectionData::default()
    };
    let legacy = ConnectionData {
        connection_proxy_enabled: true,
        connection_proxy_url: "http://proxy.example:8080".into(),
        ..ConnectionData::default()
    };
    let blank_url = ConnectionData {
        connection_proxy_enabled: true,
        connection_proxy_url: "   ".into(),
        ..ConnectionData::default()
    };
    let in_psd = ConnectionData {
        provider_specific_data: psd(&[
            ("connectionProxyEnabled", json!(true)),
            ("connectionProxyUrl", json!("http://legacy.proxy:3128")),
        ]),
        ..ConnectionData::default()
    };
    let cases: Vec<(&str, Option<ConnectionData>, &str, &str, &str)> = vec![
        ("a connection with no proxy is direct", Some(ConnectionData::default()), "", "direct", "direct"),
        (
            "a relay pool is named, not printed as a UUID",
            Some(relay_pool()),
            "https://vercel-relay.vercel.app",
            "relay",
            "vercel-relay",
        ),
        (
            "a pool with no name falls back to its id",
            Some(unnamed_pool),
            "https://relay.vercel.app",
            "relay",
            "06a2c494-ef06-4d3f-a034-dad29ff3aebf",
        ),
        (
            "a legacy connection proxy is reported by URL",
            Some(legacy),
            "",
            "http",
            "http://proxy.example:8080",
        ),
        (
            "a proxy that is enabled but has no URL is not an egress",
            Some(blank_url),
            "",
            "direct",
            "direct",
        ),
        ("a nil connection without a relay is direct", None, "", "direct", "direct"),
        (
            "a relay with no connection row falls back to the relay host",
            None,
            "https://relay.vercel.app",
            "relay",
            "https://relay.vercel.app",
        ),
        (
            "providerSpecificData carries the legacy proxy",
            Some(in_psd),
            "",
            "http",
            "http://legacy.proxy:3128",
        ),
    ];
    for (name, data, relay, kind, value) in cases {
        let got = describe_egress(data.as_ref(), relay);
        assert_eq!(got.kind, kind, "{name}: kind");
        assert_eq!(got.log_value(), value, "{name}: log value");
    }
}

// go: internal/handlers/chat/egress_test.go::TestResolveEgress_TargetIsTheRelayHostNotTheProvider
#[test]
fn resolve_egress_target_is_the_relay_host_not_the_provider() {
    let data = ConnectionData {
        proxy_pool_id: "pool-9".into(),
        ..ConnectionData::default()
    };
    let got = describe_egress(Some(&data), "https://my-relay.vercel.app");
    assert_ne!(got.target, OPENAI, "Target must be the relay host");
    assert_eq!(got.target, "https://my-relay.vercel.app");
}

// go: internal/handlers/chat/egress_test.go::TestResolveEgress_KeepsTheLabelSingleLine
#[test]
fn resolve_egress_keeps_the_label_single_line() {
    let data = ConnectionData {
        proxy_pool_id: "p1".into(),
        resolved_proxy_pool: "sg\nINF [usage] forged line".into(),
        ..ConnectionData::default()
    };
    let got = describe_egress(Some(&data), "https://relay.example").log_value();
    assert!(
        !got.contains(['\r', '\n']),
        "a pool name with a newline would forge log lines, got {got:?}"
    );
}

// go: internal/handlers/chat/egress_test.go::TestAssignedPoolIsNilSafe
#[test]
fn assigned_pool_is_nil_safe() {
    assert_eq!(assigned_pool(None), ("", ""));
    let data = ConnectionData {
        proxy_pool_id: "p1".into(),
        resolved_proxy_pool: "sg".into(),
        ..ConnectionData::default()
    };
    assert_eq!(assigned_pool(Some(&data)), ("p1", "sg"));
}
