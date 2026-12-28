use chrono::{Duration, Utc};
use busbar_db::repo::{
    Repo, connection_account_lock_until, connection_blocked_until, connection_cooldown_until,
    connection_ignores_rate_limit, connection_oauth_lock_until,
};
use busbar_db::{Db, schema};
use serde_json::Value;
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = TempDir::new().expect("temp dir");
    let db = Db::open(dir.path().join("accounts.sqlite")).expect("database");
    schema::ensure_core_schema(&db).expect("schema");
    let repo = Repo::new(db);
    repo.create_provider_connection(
        "conn-1",
        "openai",
        "oauth",
        "account",
        Some(1),
        &Default::default(),
    )
    .expect("seed connection");
    (dir, repo)
}

fn data(repo: &Repo) -> Value {
    repo.db()
        .with(|conn| {
            let raw: String = conn
                .query_row(
                    "SELECT data FROM providerConnections WHERE id='conn-1'",
                    [],
                    |row| row.get(0),
                )
                .expect("connection row");
            Ok(serde_json::from_str(&raw).expect("connection JSON"))
        })
        .expect("read data")
}

#[test]
fn test_lock_connection_rate_limit_round_trips_through_cooldown_until() {
    let (_dir, repo) = setup();
    let until = Utc::now() + Duration::minutes(5);
    let until = chrono::DateTime::from_timestamp(until.timestamp(), 0).expect("second precision");
    let encoded = until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    repo.lock_connection_rate_limit("conn-1", &encoded, 429, "quota exhausted", 2)
        .expect("lock rate limit");
    let got = connection_cooldown_until(&data(&repo).to_string()).expect("cooldown timestamp");
    assert_eq!(got, until);
}

#[test]
fn test_lock_connection_rate_limit_records_the_error() {
    let (_dir, repo) = setup();
    repo.lock_connection_rate_limit(
        "conn-1",
        "2030-01-01T00:00:00Z",
        401,
        "authentication expired",
        1,
    )
    .expect("lock rate limit");
    let row = data(&repo);
    assert_eq!(row["status"], "error");
    assert_eq!(row["lastError"]["message"], "authentication expired");
}

#[test]
fn test_clear_connection_rate_limit_puts_account_back_in_rotation() {
    let (_dir, repo) = setup();
    repo.lock_connection_rate_limit("conn-1", "2030-01-01T00:00:00Z", 429, "quota exhausted", 2)
        .expect("lock");
    repo.clear_connection_rate_limit("conn-1").expect("clear");
    let row = data(&repo);
    assert!(connection_cooldown_until(&row.to_string()).is_none());
    assert_eq!(row["status"], "active");
    assert!(row["lastError"].is_null());
}

#[test]
fn test_clear_connection_rate_limit_keeps_model_locks() {
    let (_dir, repo) = setup();
    repo.lock_connection_model("conn-1", "gpt-4", 600, 1)
        .expect("lock model");
    repo.clear_connection_rate_limit("conn-1")
        .expect("clear rate limit");
    assert!(
        repo.is_connection_model_locked("conn-1", "gpt-4")
            .expect("model lock lookup")
    );
}

#[test]
fn test_connection_cooldown_until_fails_open() {
    let cases = [
        ("empty", "", false),
        ("invalid json", "not json at all", false),
        ("missing", r#"{"apiKey":"sk-x"}"#, false),
        ("null", r#"{"rateLimitedUntil":null}"#, false),
        ("empty string", r#"{"rateLimitedUntil":""}"#, false),
        ("bad timestamp", r#"{"rateLimitedUntil":"soon"}"#, false),
        ("wrong type", r#"{"rateLimitedUntil":12345}"#, false),
        (
            "valid timestamp",
            r#"{"rateLimitedUntil":"2030-01-01T00:00:00Z"}"#,
            true,
        ),
    ];
    for (name, raw, expected) in cases {
        assert_eq!(connection_cooldown_until(raw).is_some(), expected, "{name}");
    }
}

#[test]
fn test_connection_ignores_rate_limit_round_trip() {
    let until = "2030-01-01T00:00:00Z";
    let flagged =
        format!(r#"{{"apiKey":"sk-x","rateLimitedUntil":"{until}","ignoreRateLimit":true}}"#);
    let plain = format!(r#"{{"apiKey":"sk-x","rateLimitedUntil":"{until}"}}"#);
    assert!(connection_ignores_rate_limit(&flagged));
    assert!(!connection_ignores_rate_limit(&plain));
    assert!(!connection_ignores_rate_limit(""));
    assert!(!connection_ignores_rate_limit("{"));
    assert!(connection_cooldown_until(&flagged).is_some());
    assert!(connection_cooldown_until(&plain).is_some());
    assert!(connection_blocked_until(&flagged).is_some());
    assert!(connection_blocked_until(&plain).is_some());
}

#[test]
fn test_connection_blocked_until_keeps_reauth_and_ban_parks_for_a_flagged_blob() {
    let flagged = r#"{"rateLimitedUntil":"2030-01-01T00:00:00Z","oauthLockedUntil":"2031-01-01T00:00:00Z","ignoreRateLimit":true}"#;
    assert!(connection_oauth_lock_until(flagged).is_some());
    // The flag bypasses nothing here: the earliest park (the quota cooldown) still blocks.
    assert_eq!(
        connection_blocked_until(flagged),
        connection_cooldown_until(flagged)
    );
    assert!(connection_blocked_until(flagged).is_some());
    let ban_only = r#"{"accountLockedUntil":"2032-01-01T00:00:00Z","ignoreRateLimit":true}"#;
    assert_eq!(
        connection_blocked_until(ban_only),
        connection_account_lock_until(ban_only)
    );
}

#[test]
fn test_reset_provider_health_provider_and_global_clear_locks() {
    for provider in ["openai", ""] {
        let (_dir, repo) = setup();
        repo.lock_connection_model("conn-1", "gpt-4", 3600, 3)
            .expect("lock model");
        repo.reset_provider_health(provider, "").expect("reset");
        assert!(
            repo.is_provider_available("openai", "gpt-4", None)
                .expect("availability")
        );
        assert_eq!(data(&repo)["backoffLevel"], 0);
    }
}

#[test]
fn test_reset_provider_health_clears_account_cooldown() {
    let (_dir, repo) = setup();
    repo.lock_connection_rate_limit("conn-1", "2030-01-01T00:00:00Z", 429, "hourly ceiling", 2)
        .expect("rate limit");
    repo.reset_provider_health("openai", "")
        .expect("reset health");
    assert!(connection_cooldown_until(&data(&repo).to_string()).is_none());
    assert_eq!(data(&repo)["backoffLevel"], 0);
}

#[test]
fn test_reset_provider_health_keeps_account_ban_park() {
    let (_dir, repo) = setup();
    repo.record_connection_account_ban_failure("conn-1")
        .expect("record account ban");
    repo.reset_provider_health("openai", "")
        .expect("reset health");
    let until = connection_account_lock_until(&data(&repo).to_string()).expect("ban lock remains");
    assert!(until > Utc::now());
}
#[test]
fn test_record_connection_scoped_error_stores_model_and_source() {
    let (_dir, repo) = setup();
    repo.record_connection_scoped_error(
        "conn-1",
        "mimo-v2.5-free",
        "chat",
        401,
        "Model is not supported",
        1,
    )
    .expect("record scoped error");
    let row = data(&repo);
    assert_eq!(row["lastError"]["model"], "mimo-v2.5-free");
    assert_eq!(row["lastError"]["source"], "chat");
    assert_eq!(row["lastError"]["message"], "Model is not supported");

    repo.record_connection_scoped_error("conn-1", "", "", 401, "Invalid API key", 1)
        .expect("record error without scope");
    let last_error = &data(&repo)["lastError"];
    assert!(last_error.get("model").is_none());
    assert!(last_error.get("source").is_none());
    assert_eq!(last_error["message"], "Invalid API key");
}
