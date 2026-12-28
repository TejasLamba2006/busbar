//! Process-global database handle tests. They live in their own test binary and serialise on a
//! lock because the handle is process-wide state.

use busbar_db::engine::Engine;
use busbar_db::{current_engine, get_connection, init_global_database, reset_global_database};
use std::sync::Mutex;

static SERIAL: Mutex<()> = Mutex::new(());

#[test]
// go: internal/db/client_test.go::TestGlobalDatabase
fn global_database() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    reset_global_database();
    assert!(
        get_connection().is_err(),
        "connection before initialization must fail"
    );

    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.sqlite");
    init_global_database(&first).expect("init");
    let conn = get_connection().expect("connection after init");
    assert_eq!(conn.path(), first);

    // A repeated init keeps the first handle; the second path is ignored.
    let other = dir.path().join("other.sqlite");
    init_global_database(&other).expect("repeated init is a no-op");
    let same = get_connection().expect("connection after repeated init");
    assert_eq!(
        same.path(),
        first,
        "a second boot must reuse the open handle"
    );
    assert!(!other.exists());
    reset_global_database();
}

#[test]
// go: internal/db/client_engine_test.go::TestCurrentEngineFollowsGlobalHandle
fn current_engine_follows_global_handle() {
    let _guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    reset_global_database();
    assert_eq!(
        current_engine(),
        Engine::Sqlite,
        "no handle defaults to sqlite"
    );
    let dir = tempfile::tempdir().unwrap();
    init_global_database(dir.path().join("e.sqlite")).expect("init");
    assert_eq!(current_engine(), Engine::Sqlite);
    reset_global_database();
}
