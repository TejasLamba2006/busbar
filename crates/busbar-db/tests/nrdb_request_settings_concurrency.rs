use busbar_db::{
    Db,
    repo::{Repo, RequestMemo},
    schema,
};
use std::{
    sync::{Arc, Barrier},
    thread,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("request-settings-concurrency.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    db.with(|conn| {
        conn.execute(
            "INSERT INTO settings(id,data) VALUES(1,'{\"seatAttemptBudgetMs\":10}') ON CONFLICT(id) DO UPDATE SET data=excluded.data",
            [],
        )
        .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        Ok(())
    })
    .expect("seed settings");
    (dir, Repo::new(db))
}

// go: internal/db/request_settings_race_test.go::TestRequestSettingsHolderConcurrentHelpers
#[test]
fn request_memo_settings_helpers_handle_concurrent_first_reads() {
    let (_dir, repo) = setup();
    let repo = Arc::new(repo);
    let memo = RequestMemo::new();
    let barrier = Arc::new(Barrier::new(8));
    let mut workers = Vec::new();
    for _ in 0..8 {
        let repo = Arc::clone(&repo);
        let memo = memo.clone();
        let barrier = Arc::clone(&barrier);
        workers.push(thread::spawn(move || {
            barrier.wait();
            if let Some(settings) = repo.settings_for_request(&memo) {
                assert_eq!(settings.seat_attempt_budget_ms, 10);
            }
            assert!(repo.settings_raw_for_request(&memo).is_ok());
        }));
    }
    for worker in workers {
        worker.join().expect("request helper thread");
    }
    assert_eq!(
        repo.settings_for_request(&memo)
            .expect("memoized settings")
            .seat_attempt_budget_ms,
        10
    );
    assert!(repo.settings_raw_for_request(&memo).is_ok());
}
