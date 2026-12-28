use busbar_db::{
    Db, schema,
    settings::{self},
};
use std::time::Duration;
use tempfile::TempDir;

fn setup() -> (TempDir, Db) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("leases.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, db)
}

#[test]
fn test_upstream_leases_acquire_read_release() {
    let (_dir, db) = setup();
    assert!(
        settings::read_lease(&db, "freebuff-session", "k1")
            .expect("read missing lease")
            .is_none()
    );
    assert!(
        settings::acquire_lease(
            &db,
            "freebuff-session",
            "k1",
            "inst-a",
            Duration::from_secs(3600)
        )
        .expect("acquire")
    );
    let got = settings::read_lease(&db, "freebuff-session", "k1")
        .expect("read acquired lease")
        .expect("lease present");
    assert_eq!(got.value, "inst-a");
    assert!(
        !settings::acquire_lease(
            &db,
            "freebuff-session",
            "k1",
            "inst-b",
            Duration::from_secs(3600)
        )
        .expect("competing acquire")
    );
    assert!(
        settings::refresh_lease(
            &db,
            "freebuff-session",
            "k1",
            "inst-a",
            Duration::from_secs(7200)
        )
        .expect("refresh holder")
    );
    assert!(
        !settings::refresh_lease(
            &db,
            "freebuff-session",
            "k1",
            "inst-b",
            Duration::from_secs(7200)
        )
        .expect("refresh stranger")
    );
    settings::release_lease(&db, "freebuff-session", "k1", "inst-b").expect("wrong-owner release");
    assert_eq!(
        settings::read_lease(&db, "freebuff-session", "k1")
            .expect("read retained")
            .expect("holder retained")
            .value,
        "inst-a"
    );
    settings::release_lease(&db, "freebuff-session", "k1", "inst-a").expect("release holder");
    assert!(
        settings::read_lease(&db, "freebuff-session", "k1")
            .expect("read released")
            .is_none()
    );
}

#[test]
fn test_upstream_leases_expired_takeover() {
    let (_dir, db) = setup();
    db.with(|conn| {
        conn.execute("INSERT INTO upstream_leases(scope,key,value,expires_at,updated_at) VALUES('freebuff-session','k2','inst-old','2000-01-01T00:00:00Z','1999-12-31T23:59:00Z')", [])
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("seed expired lease");
    assert!(
        settings::read_lease(&db, "freebuff-session", "k2")
            .expect("read expired")
            .is_none()
    );
    assert!(
        settings::acquire_lease(
            &db,
            "freebuff-session",
            "k2",
            "inst-new",
            Duration::from_secs(3600)
        )
        .expect("take over")
    );
    assert_eq!(
        settings::read_lease(&db, "freebuff-session", "k2")
            .expect("read takeover")
            .expect("new lease")
            .value,
        "inst-new"
    );
}

#[test]
fn test_upstream_leases_scopes_isolated() {
    let (_dir, db) = setup();
    assert!(
        settings::acquire_lease(&db, "scope-a", "same-key", "v-a", Duration::from_secs(3600))
            .expect("acquire scope a")
    );
    assert!(
        settings::acquire_lease(&db, "scope-b", "same-key", "v-b", Duration::from_secs(3600))
            .expect("acquire scope b")
    );
}

#[test]
fn test_lease_key_hides_secrets() {
    let key = settings::lease_key(&["raw-token-abc", "model-x"]);
    assert_eq!(key.len(), 64);
    assert_ne!(key, "raw-token-abc");
    assert!(!key.contains("raw-token"));
    assert_eq!(settings::lease_key(&["raw-token-abc", "model-x"]), key);
    assert_ne!(settings::lease_key(&["other", "model-x"]), key);
}
