//! Off-path usage persistence (Go `handlers/chat/usage_writer.go`).
//!
//! Every usage write shares SQLite's single WAL writer. Running them from
//! per-request blocking tasks made each completion contend with the others and
//! with the request path's own pooled-connection reads. One worker thread keeps
//! the ledger FIFO and the response path free of its backlog. The queue is
//! bounded: a full queue drops the row with a warning, like Go.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
    mpsc::{self, SyncSender, TrySendError},
};
use std::time::{Duration, Instant};

use super::UsageBundleWrite;
use crate::repo::Repo;

/// Pending-write bound. Go stops at 256, which a burst of a few hundred requests overruns; the rows
/// it drops are spend that budgets never see.
const QUEUE_DEPTH: usize = 4096;

/// Most bundles committed in one transaction.
const MAX_BATCH: usize = 128;

enum Job {
    Bundle(Box<UsageBundleWrite>),
    Task(Box<dyn FnOnce(&Repo) + Send>),
    Flush(SyncSender<()>),
}

/// Cheap-to-clone handle to the single usage-write worker. The worker drains
/// the queue and exits once every handle is dropped.
#[derive(Clone)]
pub struct UsageWriter {
    tx: SyncSender<Job>,
    dropped: Arc<AtomicU64>,
}

impl UsageWriter {
    pub fn new(repo: Arc<Repo>) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Job>(QUEUE_DEPTH);
        std::thread::Builder::new()
            .name("usage-writer".into())
            .spawn(move || {
                let mut batch = Vec::new();
                let mut tasks = Vec::new();
                while let Ok(first) = rx.recv() {
                    // Coalesce whatever is already queued: a request sends its row and then a task
                    // or two, so rows and tasks collect side by side. A flush ends the round.
                    let mut next = Some(first);
                    let mut flushed = None;
                    while let Some(job) = next.take() {
                        match job {
                            Job::Bundle(bundle) => batch.push(*bundle),
                            Job::Task(task) => tasks.push(task),
                            Job::Flush(done) => {
                                flushed = Some(done);
                                break;
                            }
                        }
                        if batch.len() < MAX_BATCH && tasks.len() < 2 * MAX_BATCH {
                            next = rx.try_recv().ok();
                        }
                    }
                    if !batch.is_empty() {
                        write_batch(&repo, &mut batch);
                    }
                    for task in tasks.drain(..) {
                        task(&repo);
                    }
                    if let Some(done) = flushed {
                        let _ = done.send(());
                    }
                }
            })
            .expect("spawn usage-writer thread");
        Self {
            tx,
            dropped: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Queue `bundle` for the worker; never blocks. A full queue drops it.
    pub fn enqueue(&self, bundle: UsageBundleWrite) {
        self.send(Job::Bundle(Box::new(bundle)));
    }

    /// Run a best-effort repo write on the worker so it stays off the request
    /// path and never contends with usage rows for SQLite's writer lock. It runs
    /// after the rows queued before it, in order with other tasks. A full queue
    /// drops it.
    pub fn defer(&self, task: impl FnOnce(&Repo) + Send + 'static) {
        self.send(Job::Task(Box::new(task)));
    }

    fn send(&self, job: Job) {
        match self.tx.try_send(job) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                let total = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
                // Overload is the wrong time for one log line per row.
                if total % 1000 == 1 {
                    tracing::warn!(
                        dropped_total = total,
                        "usage write queue full, dropping writes"
                    );
                }
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// Rows discarded because the queue was full since this writer was created.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Block until every write queued before the call has landed, or `timeout`
    /// expires. Reports whether the drain completed. Blocking: call from a
    /// blocking context.
    pub fn flush(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let mut job = Job::Flush(done_tx);
        loop {
            match self.tx.try_send(job) {
                Ok(()) => break,
                Err(TrySendError::Full(back)) => job = back,
                Err(TrySendError::Disconnected(_)) => return true,
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        done_rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .is_ok()
    }
}

/// One transaction for the whole batch; if it fails, retry row by row so one
/// bad bundle cannot discard its neighbours.
fn write_batch(repo: &Repo, batch: &mut Vec<UsageBundleWrite>) {
    if repo.write_usage_bundles(batch).is_err() {
        for bundle in batch.iter() {
            if let Err(error) = repo.write_usage_bundle(bundle) {
                tracing::warn!(%error, "usage write failed");
            }
        }
    }
    batch.clear();
}
