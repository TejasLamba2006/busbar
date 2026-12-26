use super::*;

/// The park table is process-wide: these tests take turns.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn turn() -> std::sync::MutexGuard<'static, ()> {
    TURN.lock().unwrap_or_else(|e| e.into_inner())
}

fn parked(key: &str) -> bool {
    QUOTA.lock().roster_miss.contains_key(key)
}

fn table_len() -> usize {
    QUOTA.lock().roster_miss.len()
}

// go: internal/handlers/chat/antigravity_roster_advisory_test.go::TestNoteAntigravityModelNotFound_TableIsBounded
#[test]
fn the_park_table_has_a_hard_ceiling() {
    let _turn = turn();
    clear_quota_cache();
    let conn = "ag-test-bounded";
    let now = Utc::now();

    // Expired rows make room: the insert sweeps instead of refusing.
    for i in 0..ROSTER_MISS_MAX_ENTRIES {
        QUOTA
            .lock()
            .roster_miss
            .insert(format!("{conn}|expired-{i}"), now - chrono::Duration::minutes(1));
    }
    note_model_not_found(conn, "fresh-model");
    assert!(parked(&format!("{conn}|fresh-model")), "an expired table must sweep and then park the new pair");
    assert!(table_len() <= ROSTER_MISS_MAX_ENTRIES, "sweep left {} rows", table_len());

    // Live rows do not: the table stays at its ceiling and the park is skipped.
    clear_quota_cache();
    for i in 0..ROSTER_MISS_MAX_ENTRIES {
        QUOTA
            .lock()
            .roster_miss
            .insert(format!("{conn}|live-{i}"), now + chrono::Duration::hours(1));
    }
    note_model_not_found(conn, "one-too-many");
    let size = table_len();
    assert!(!parked(&format!("{conn}|one-too-many")), "a full table must not accept another pair");
    assert!(size <= ROSTER_MISS_MAX_ENTRIES, "table grew past its ceiling: {size}");

    // A pair already in the table is refreshed even at the ceiling.
    note_model_not_found(conn, "live-0");
    assert!(parked(&format!("{conn}|live-0")), "an existing park must still refresh at the ceiling");

    // An absurd id is not worth a row, and must not become one.
    note_model_not_found(conn, &"x".repeat(ROSTER_MISS_MAX_MODEL_LEN + 1));
    assert_eq!(table_len(), size, "an over-length model must not park");
    clear_quota_cache();
}

// go: internal/handlers/chat/antigravity_roster_advisory_test.go::TestAntigravityModelNotFound_ExpiresAndClears
#[test]
fn a_park_expires_and_clearing_the_cache_drops_it() {
    let _turn = turn();
    clear_quota_cache();
    let conn = "ag-test-expiry";
    set_roster(conn, &[]);
    QUOTA
        .lock()
        .roster_miss
        .insert(format!("{conn}|gemini-4-hydro"), Utc::now() - chrono::Duration::minutes(1));
    assert!(!is_model_blocked(conn, "gemini-4-hydro"), "an expired park must not block");

    note_model_not_found(conn, "gemini-4-hydro");
    clear_quota_cache();
    assert!(!is_model_blocked(conn, "gemini-4-hydro"), "clearing the cache must drop the parks too");
}
