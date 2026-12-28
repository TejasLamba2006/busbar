use chrono::{DateTime, Utc};
use busbar_db::{
    Db,
    repo::{Repo, next_rotation_stamp},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("rotation-parity.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn insert_connection(repo: &Repo, id: &str, last_used: Option<&str>) {
    repo.db().with(|conn| {
        conn.execute("INSERT INTO providerConnections(id,provider,authType,name,data,lastUsedAt,createdAt,updatedAt) VALUES(?1,'rr','apikey',?1,'{}',?2,'2026-10-03T00:00:00Z','2026-10-03T00:00:00Z')", rusqlite::params![id,last_used])
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    }).expect("insert connection");
}

// go: internal/db/rotation_test.go::TestStampConnection_FrozenClockStillOrdersStrictly
#[test]
fn rotation_stamps_advance_and_persist_in_sort_order() {
    let (_dir, repo) = setup();
    for id in ["conn-a", "conn-b", "conn-c"] {
        insert_connection(&repo, id, None);
    }
    let mut previous = String::new();
    for id in ["conn-a", "conn-b", "conn-c", "conn-a", "conn-b", "conn-c"] {
        let stamp = repo
            .touch_connection_rotation(id, 1)
            .expect("touch rotation");
        assert!(stamp > previous);
        previous = stamp;
    }
    let stored = repo
        .db()
        .with(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT id,lastUsedAt FROM providerConnections WHERE provider='rr' ORDER BY id",
                )
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read saved rotation stamps");
    assert_eq!(stored.len(), 3);
    assert!(stored.iter().all(|(_, stamp)| !stamp.is_empty()));
    assert!(stored[0].1 < stored[2].1);
    assert!(stored[1].1 < stored[2].1);
}

// go: internal/db/rotation_test.go::TestStampConnection_SurvivesRestartAndClockJump
#[test]
fn rotation_stamp_survives_db_reopen_and_prior_high_water_mark() {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let path = dir.path().join("rotation.sqlite");
    let first = Db::open(&path).expect("open first handle");
    schema::ensure_core_schema(&first).expect("schema");
    let repo = Repo::new(first);
    insert_connection(&repo, "conn-a", None);
    insert_connection(&repo, "conn-b", None);
    let before = repo
        .touch_connection_rotation("conn-a", 1)
        .expect("first touch");
    drop(repo);
    let reopened = Db::open(&path).expect("reopen database");
    let second = Repo::new(reopened)
        .touch_connection_rotation("conn-b", 1)
        .expect("second touch");
    assert!(second > before);
}

// go: internal/db/rotation_test.go::TestStampConnection_OlderSecondPrecisionRowStillOrders
#[test]
fn rotation_stamp_advances_past_legacy_second_precision_value() {
    let (_dir, repo) = setup();
    insert_connection(&repo, "legacy", Some("2026-10-03T09:00:00Z"));
    let stamp = repo
        .touch_connection_rotation("new", 1)
        .expect("touch new connection");
    assert!(stamp.as_str() > "2026-10-03T09:00:00Z");
    assert_eq!(stamp.len(), 30);
}

// go: internal/db/rotation_test.go::TestNextRotationStamp_AlwaysSortsAfterPrevious
#[test]
fn next_rotation_stamp_advances_for_clock_and_legacy_inputs() {
    let base = DateTime::parse_from_rfc3339("2026-10-03T09:00:00Z")
        .expect("base timestamp")
        .with_timezone(&Utc);
    for (now, previous, ordered) in [
        (base, "", true),
        (
            base + chrono::Duration::hours(1),
            "2026-10-03T09:00:00.000000000Z",
            true,
        ),
        (base, "2026-10-03T09:00:00.000000000Z", true),
        (
            base + chrono::Duration::milliseconds(400),
            "2026-10-03T09:00:00.500000000Z",
            true,
        ),
        (
            base - chrono::Duration::hours(1),
            "2026-10-03T09:00:00.000000000Z",
            true,
        ),
        (base, "2026-10-03T09:00:00Z", true),
        (
            base + chrono::Duration::hours(1),
            "2026-10-03T09:00:00Z",
            true,
        ),
        (base, "not-a-timestamp", false),
    ] {
        let stamp = next_rotation_stamp(previous, now);
        if ordered {
            assert!(stamp.as_str() > previous, "{stamp} <= {previous}");
        }
        assert_eq!(stamp.len(), 30);
        assert!(next_rotation_stamp(&stamp, now) > stamp);
    }
}
