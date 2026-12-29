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

fn parked_writer() -> (tempfile::TempDir, Arc<Repo>, UsageWriter, std::sync::mpsc::Sender<()>) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("usage-room.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    let repo = Arc::new(Repo::new(db));
    let writer = UsageWriter::new(repo.clone());
    let (release, parked) = std::sync::mpsc::channel::<()>();
    writer.defer(move |_| {
        let _ = parked.recv();
    });
    (dir, repo, writer, release)
}

/// 6000 requests, far more than the queue takes, while the database does not move at all: they wait
/// without holding the one runtime thread, and every row is saved once it moves again.
#[tokio::test]
async fn requests_wait_for_a_slow_writer_and_every_row_is_saved() {
    const REQUESTS: usize = 6000;
    let (_dir, repo, writer, release) = parked_writer();
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let requests: Vec<_> = (0..REQUESTS)
        .map(|_| {
            let (writer, sent) = (writer.clone(), sent.clone());
            tokio::spawn(async move {
                assert!(writer.room(Duration::from_secs(60)).await);
                writer.enqueue(UsageBundleWrite::default());
                sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let queued = sent.load(std::sync::atomic::Ordering::Relaxed);
    assert!((1000..3000).contains(&queued), "{queued} requests got through");

    release.send(()).expect("release the writer");
    for request in requests {
        request.await.expect("request");
    }
    let flushing = writer.clone();
    assert!(tokio::task::spawn_blocking(move || flushing.flush(Duration::from_secs(30))).await.expect("flush"));
    assert_eq!(writer.dropped(), 0);
    assert_eq!(repo.get_recent_usage_history(REQUESTS as i64 + 1).expect("ledger").len(), REQUESTS);
}

/// Requests already running when the queue fills still get their rows in.
#[tokio::test]
async fn a_full_queue_refuses_new_requests_after_a_while_but_loses_no_row() {
    const ROWS: usize = 5000;
    let (_dir, repo, writer, release) = parked_writer();
    for _ in 0..ROWS {
        writer.enqueue(UsageBundleWrite::default());
    }
    assert!(!writer.room(Duration::from_millis(50)).await);
    release.send(()).expect("release the writer");
    assert!(writer.room(Duration::from_secs(30)).await);
    let flushing = writer.clone();
    assert!(tokio::task::spawn_blocking(move || flushing.flush(Duration::from_secs(30))).await.expect("flush"));
    assert_eq!(repo.get_recent_usage_history(ROWS as i64 + 1).expect("ledger").len(), ROWS);
}

#[test]
fn a_panicking_task_does_not_stop_the_writer() {
    let (_dir, repo, writer, release) = parked_writer();
    release.send(()).expect("release the writer");
    writer.defer(|_| panic!("a deferred write that panics, on purpose"));
    writer.enqueue(UsageBundleWrite::default());
    assert!(writer.flush(Duration::from_secs(10)));
    assert_eq!(repo.get_recent_usage_history(2).expect("ledger").len(), 1);
}
