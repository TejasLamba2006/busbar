use std::{sync::Arc, time::Duration};

use busbar_db::{
    Db,
    repo::Repo,
    schema,
    usage::{UsageBundleWrite, UsageHistoryWrite, UsageWriter},
};

#[test]
fn flush_waits_for_every_queued_row_and_keeps_fifo_order() {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("usage-writer.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    let repo = Arc::new(Repo::new(db));
    let writer = UsageWriter::new(repo.clone());
    for i in 0..200 {
        writer.enqueue(UsageBundleWrite {
            history: UsageHistoryWrite {
                model: format!("m{i}"),
                status: "success".into(),
                ..Default::default()
            },
            ..Default::default()
        });
    }
    assert!(writer.flush(Duration::from_secs(10)));
    assert_eq!(writer.dropped(), 0);
    let models: Vec<String> = repo
        .db()
        .with(|c| {
            let mut stmt = c
                .prepare("SELECT model FROM usageHistory ORDER BY id")
                .map_err(|e| busbar_db::Error::Db(e.to_string()))?;
            let rows = stmt
                .query_map([], |r| r.get(0))
                .map_err(|e| busbar_db::Error::Db(e.to_string()))?
                .collect::<Result<_, _>>()
                .map_err(|e| busbar_db::Error::Db(e.to_string()))?;
            Ok(rows)
        })
        .expect("read rows");
    let expected: Vec<String> = (0..200).map(|i| format!("m{i}")).collect();
    assert_eq!(models, expected);
}

/// A burst larger than Go's 256-entry queue, with a follow-up task per row as the chat path sends it.
#[test]
fn a_burst_with_a_task_per_row_loses_nothing() {
    const ROWS: usize = 1500;
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("usage-burst.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    let repo = Arc::new(Repo::new(db));
    let writer = UsageWriter::new(repo.clone());
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    for i in 0..ROWS {
        writer.enqueue(UsageBundleWrite {
            history: UsageHistoryWrite {
                model: format!("m{i}"),
                status: "success".into(),
                ..Default::default()
            },
            ..Default::default()
        });
        let order = order.clone();
        writer.defer(move |repo| {
            // Its own row is already in the ledger when a task runs.
            let rows = repo.get_recent_usage_history(1).expect("ledger").len();
            order.lock().expect("order").push((i, rows));
        });
    }
    assert!(writer.flush(Duration::from_secs(30)));
    assert_eq!(writer.dropped(), 0);
    let expected: Vec<_> = (0..ROWS).map(|i| (i, 1)).collect();
    assert_eq!(*order.lock().expect("order"), expected);
    assert_eq!(repo.get_recent_usage_history(ROWS as i64 + 1).expect("ledger").len(), ROWS);
}
