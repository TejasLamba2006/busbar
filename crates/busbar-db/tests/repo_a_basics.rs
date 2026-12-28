use busbar_db::repo::Repo;
use busbar_db::{Db, schema};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = TempDir::new().expect("temp dir");
    let db = Db::open(dir.path().join("test.sqlite")).expect("database");
    schema::ensure_core_schema(&db).expect("schema");
    (dir, Repo::new(db))
}

#[test]
fn test_blocked_ips_crud() {
    let (_dir, repo) = setup();
    assert!(repo.list_blocked_ips().expect("empty list").is_empty());
    assert!(!repo.is_ip_blocked("203.0.113.7").expect("initial lookup"));

    let entry = repo
        .block_ip("203.0.113.7", "US", "spamming", "admin")
        .expect("block");
    assert_eq!(entry.ip, "203.0.113.7");
    assert_eq!(entry.country, "US");
    assert_eq!(entry.reason, "spamming");
    assert!(repo.is_ip_blocked("203.0.113.7").expect("blocked lookup"));
    let list = repo.list_blocked_ips().expect("list");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].ip, "203.0.113.7");

    repo.unblock_ip("203.0.113.7").expect("unblock");
    assert!(!repo.is_ip_blocked("203.0.113.7").expect("unblocked lookup"));
    for ip in ["127.0.0.1", "::1", "0.0.0.0"] {
        assert!(
            repo.block_ip(ip, "XX", "loopback", "admin").is_err(),
            "{ip}"
        );
    }
}

#[test]
fn test_list_blocked_ips_deterministic_order() {
    let (_dir, repo) = setup();
    for ip in ["203.0.113.9", "198.51.100.2", "192.0.2.7"] {
        repo.block_ip(ip, "XX", "test", "admin").expect("block");
    }
    let expected = ["192.0.2.7", "198.51.100.2", "203.0.113.9"];
    for _ in 0..5 {
        let list = repo.list_blocked_ips().expect("list");
        assert_eq!(
            list.iter()
                .map(|entry| entry.ip.as_str())
                .collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn test_model_cap_override_round_trip() {
    let (_dir, repo) = setup();
    schema::ensure_policy_tables(repo.db()).expect("KeiRouter schema");
    assert!(
        repo.get_model_cap_override("antigravity", "claude-sonnet-4")
            .expect("fresh lookup")
            .is_none()
    );
    repo.set_model_cap_override(
        "antigravity",
        "claude-sonnet-4",
        r#"{"vision":true,"contextWindow":200000}"#,
    )
    .expect("set");
    let got = repo
        .get_model_cap_override("antigravity", "claude-sonnet-4")
        .expect("get")
        .expect("row");
    let value: serde_json::Value = serde_json::from_str(&got.caps_override).expect("valid JSON");
    assert_eq!(value["vision"], true);
    assert_eq!(value["contextWindow"], 200000);
    repo.set_model_cap_override("antigravity", "claude-sonnet-4", r#"{"pdf":true}"#)
        .expect("upsert");
    let all = repo.all_model_cap_overrides().expect("list");
    assert_eq!(all.len(), 1);
    assert!(all.contains_key("antigravity|claude-sonnet-4"));
}

#[test]
fn test_model_cap_override_empty_object_deletes() {
    let (_dir, repo) = setup();
    schema::ensure_policy_tables(repo.db()).expect("KeiRouter schema");
    repo.set_model_cap_override("openai", "gpt-4o", r#"{"tools":true}"#)
        .expect("set");
    repo.set_model_cap_override("openai", "gpt-4o", "{}")
        .expect("clear");
    assert!(
        repo.get_model_cap_override("openai", "gpt-4o")
            .expect("lookup")
            .is_none()
    );
}

#[test]
fn test_model_cap_override_blank_row_reads_as_absent() {
    let (_dir, repo) = setup();
    schema::ensure_policy_tables(repo.db()).expect("KeiRouter schema");
    repo.db().with(|conn| {
        conn.execute("INSERT INTO model_cap_overrides (provider, model, caps_override, updated_at) VALUES (?, ?, ?, ?)", ("openai", "gpt-4o", "   ", "2026-01-01T00:00:00Z")).expect("insert blank row");
        Ok(())
    }).expect("insert blank row");
    assert!(
        repo.get_model_cap_override("openai", "gpt-4o")
            .expect("get")
            .is_none()
    );
    assert!(repo.all_model_cap_overrides().expect("list").is_empty());
}

#[test]
fn test_provider_retry_policy_from_raw() {
    use busbar_db::settings::{ProviderRetryPolicy, parse_settings};
    let cases = [
        ("absent", "{}", None),
        (
            "wrong shape",
            r#"{"providerOverrides":{"p":{"retryPolicy":"fast"}}}"#,
            None,
        ),
        (
            "full",
            r#"{"providerOverrides":{"p":{"retryPolicy":{"attempts":5,"delayMs":250,"backoff":2,"jitter":0.25}}}}"#,
            Some(ProviderRetryPolicy {
                attempts: 5,
                delay_ms: 250,
                backoff: 2.0,
                jitter: 0.25,
            }),
        ),
        (
            "partial",
            r#"{"providerOverrides":{"p":{"retryPolicy":{"attempts":2}}}}"#,
            Some(ProviderRetryPolicy {
                attempts: 2,
                ..Default::default()
            }),
        ),
        (
            "clamped",
            r#"{"providerOverrides":{"p":{"retryPolicy":{"attempts":99,"delayMs":99999,"backoff":50,"jitter":3}}}}"#,
            Some(ProviderRetryPolicy {
                attempts: 10,
                delay_ms: 60000,
                backoff: 10.0,
                jitter: 1.0,
            }),
        ),
        (
            "negative unset",
            r#"{"providerOverrides":{"p":{"retryPolicy":{"attempts":-1,"delayMs":-5,"backoff":-2,"jitter":-0.5}}}}"#,
            None,
        ),
        (
            "no numeric field",
            r#"{"providerOverrides":{"p":{"retryPolicy":{"jitter":"high"}}}}"#,
            None,
        ),
        (
            "array",
            r#"{"providerOverrides":{"p":{"retryPolicy":[1,2]}}}"#,
            None,
        ),
    ];
    for (name, raw, expected) in cases {
        let got = parse_settings(raw).and_then(|settings| {
            settings
                .provider_overrides
                .get("p")
                .and_then(|value| value.retry_policy.clone())
        });
        assert_eq!(got, expected, "{name}");
    }
}

#[test]
fn test_provider_retry_policy_round_trip() {
    use busbar_db::settings::{self, ProviderOverrides, ProviderRetryPolicy};
    let (_dir, repo) = setup();
    let mut updates = serde_json::Map::new();
    updates.insert("providerOverrides".into(), serde_json::json!({"groq":{"retryPolicy":{"attempts":5,"delayMs":250,"backoff":2,"jitter":0.25}}}));
    repo.update_settings_raw(&updates).expect("seed");
    let policy_of = |provider: &str| {
        settings::get_settings(repo.db())
            .expect("settings")
            .provider_overrides
            .get(provider)
            .and_then(|entry| entry.retry_policy.clone())
    };
    let policy = Some(ProviderRetryPolicy {
        attempts: 5,
        delay_ms: 250,
        backoff: 2.0,
        jitter: 0.25,
    });
    assert_eq!(policy_of("groq"), policy);
    assert!(policy_of("deepseek").is_none());

    let override_ = ProviderOverrides {
        headers: [("X-Tenant".to_owned(), "acme".to_owned())].into(),
        ..Default::default()
    };
    settings::set_provider_override(repo.db(), "groq", Some(&override_)).expect("save headers");
    assert_eq!(policy_of("groq"), policy);
    assert_eq!(
        settings::get_provider_override(repo.db(), "groq")
            .expect("headers")
            .expect("override")
            .headers["X-Tenant"],
        "acme"
    );
}

#[test]
fn test_resolve_default_priority() {
    let (_dir, repo) = setup();
    for (id, want) in [("conn-1", 1), ("conn-2", 2)] {
        repo.create_provider_connection(id, "antigravity", "oauth", id, None, &Default::default())
            .expect("insert connection");
        let stored = repo
            .get_provider_connection_by_id(id)
            .expect("read connection")
            .expect("connection exists");
        assert_eq!(stored.priority, Some(want), "{id}");
    }
}

#[test]
fn test_get_provider_connections_orders_by_priority_then_most_recent_update() {
    let (_dir, repo) = setup();
    let seed = [
        ("conn-same-a", 5, "2026-01-02T03:04:05Z"),
        ("conn-same-b", 5, "2026-01-02T03:04:06Z"),
        ("conn-best", 1, "2026-01-02T03:04:00Z"),
    ];
    for (id, priority, updated) in seed {
        repo.create_provider_connection(
            id,
            "tie-order",
            "apikey",
            id,
            Some(priority),
            &Default::default(),
        )
        .expect("seed connection");
        repo.db()
            .with(|conn| {
                conn.execute(
                    "UPDATE providerConnections SET updatedAt = ? WHERE id = ?",
                    (updated, id),
                )
                .expect("stamp update");
                Ok(())
            })
            .expect("stamp update");
    }
    let got = repo
        .get_provider_connections("tie-order", true)
        .expect("list connections");
    assert_eq!(
        got.iter()
            .map(|connection| connection.id.as_str())
            .collect::<Vec<_>>(),
        ["conn-best", "conn-same-b", "conn-same-a"]
    );
}
