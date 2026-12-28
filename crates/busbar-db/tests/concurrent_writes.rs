//! A transaction that reads before it writes must wait for other writers, not fail at once.

use busbar_db::{Db, settings};
use serde_json::json;

#[test]
fn a_settings_save_survives_concurrent_writes() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("data.sqlite")).unwrap();
    busbar_db::schema::ensure_all(&db).unwrap();
    std::thread::scope(|scope| {
        for writer in 0..3 {
            let db = &db;
            scope.spawn(move || {
                for round in 0..300 {
                    settings::set_kv(db, "scope", &format!("{writer}"), &round.to_string()).unwrap();
                }
            });
        }
        for round in 0..300 {
            let update = json!({ "theme": round.to_string() });
            settings::patch_settings(&db, update.as_object().unwrap())
                .unwrap_or_else(|error| panic!("save {round}: {error}"));
        }
    });
}
