//! Off-path usage persistence (Go `handlers/chat/usage_writer.go`).
//!
//! Every usage write shares SQLite's single WAL writer. Running them from
//! per-request blocking tasks made each completion contend with the others and
//! with the request path's own pooled-connection reads. One worker thread keeps
//! the ledger FIFO and the response path free of its backlog. Nothing is dropped,
//! unlike in Go: while the worker is behind, new requests wait in [`UsageWriter::room`].

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicU64, AtomicUsize, Ordering},
    mpsc::{self, Sender, SyncSender},
};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use super::{DailyIncrement, DetailRow, UsageBundleWrite, now_millis, upsert_daily_usage};
use crate::repo::Repo;
use crate::settings::RequestDetailPolicy;

/// New requests wait while this many jobs are queued; a request sends two or three. The queue can
/// pass it only by the jobs of requests already running.
const ROOM: usize = 2048;

/// Most bundles committed in one transaction.
const MAX_BATCH: usize = 128;

enum Job {
    Bundle(Box<UsageBundleWrite>),
    Detail(Box<DetailRow>),
    Task(Box<dyn FnOnce(&Repo) + Send>),
    Flush(SyncSender<()>),
}

#[derive(Default)]
struct Backlog {
    jobs: AtomicUsize,
    shrank: Notify,
}

/// Cheap-to-clone handle to the single usage-write worker. The worker drains
/// the queue and exits once every handle is dropped.
#[derive(Clone)]
pub struct UsageWriter {
    tx: Sender<Job>,
    backlog: Arc<Backlog>,
    dropped: Arc<AtomicU64>,
    /// Taken from the last request's settings row, so the worker never reads it again.
    policy: Arc<Mutex<RequestDetailPolicy>>,
}

impl UsageWriter {
    pub fn new(repo: Arc<Repo>) -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        let backlog = Arc::new(Backlog::default());
        let pending = backlog.clone();
        let policy = Arc::new(Mutex::new(RequestDetailPolicy::default()));
        let shared = policy.clone();
        std::thread::Builder::new()
            .name("usage-writer".into())
            .spawn(move || {
                let mut batch = Vec::new();
                let mut tasks = Vec::new();
                // Request details wait here when the observability settings batch them.
                let mut details: Vec<DetailRow> = Vec::new();
                let mut due: Option<Instant> = None;
                loop {
                    let first = match due {
                        Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                            Ok(job) => Some(job),
                            Err(mpsc::RecvTimeoutError::Timeout) => None,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        },
                        None => match rx.recv() {
                            Ok(job) => Some(job),
                            Err(_) => break,
                        },
                    };
                    // Coalesce whatever is already queued: a request sends its row and then a task
                    // or two, so rows and tasks collect side by side. A flush ends the round.
                    let mut next = first;
                    let mut flushed = None;
                    let mut done = 0;
                    while let Some(job) = next.take() {
                        done += 1;
                        match job {
                            Job::Bundle(mut bundle) => {
                                if let Some(detail) = bundle.detail.take() {
                                    let row = &bundle.history;
                                    details.push(DetailRow {
                                        id: detail.id,
                                        timestamp: now_millis(),
                                        provider: row.provider.clone(),
                                        model: row.model.clone(),
                                        connection_id: row.connection_id.clone(),
                                        api_key_id: row.api_key_id.clone(),
                                        status: row.status.clone(),
                                        data: detail.data,
                                    });
                                }
                                batch.push(*bundle);
                            }
                            Job::Detail(row) => details.push(*row),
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
                        // A panic here would end the thread, and every later row with it.
                        if catch_unwind(AssertUnwindSafe(|| task(&repo))).is_err() {
                            tracing::error!("a deferred write panicked");
                        }
                    }
                    if !details.is_empty() {
                        let policy = *shared.lock().unwrap_or_else(PoisonError::into_inner);
                        let ready = flushed.is_some()
                            || policy.batch.is_none_or(|(size, _)| details.len() >= size)
                            || due.is_some_and(|at| Instant::now() >= at);
                        if ready {
                            write_details(&repo, &mut details, &policy);
                            due = None;
                        } else if due.is_none() {
                            due = policy.batch.map(|(_, wait)| Instant::now() + wait);
                        }
                    }
                    if pending.jobs.fetch_sub(done, Ordering::SeqCst) - done < ROOM {
                        pending.shrank.notify_waiters();
                    }
                    if let Some(flushed) = flushed {
                        let _ = flushed.send(());
                    }
                }
                if !details.is_empty() {
                    let policy = *shared.lock().unwrap_or_else(PoisonError::into_inner);
                    write_details(&repo, &mut details, &policy);
                }
            })
            .expect("spawn usage-writer thread");
        Self {
            tx,
            backlog,
            dropped: Arc::new(AtomicU64::new(0)),
            policy,
        }
    }

    /// How the worker stores the request details queued from now on.
    pub fn set_detail_policy(&self, policy: RequestDetailPolicy) {
        *self.policy.lock().unwrap_or_else(PoisonError::into_inner) = policy;
    }

    /// Queue `bundle` for the worker; never blocks.
    pub fn enqueue(&self, bundle: UsageBundleWrite) {
        self.send(Job::Bundle(Box::new(bundle)));
    }

    /// Queue a request-detail row that has no usage row of its own (a failed request).
    pub fn detail(&self, mut row: DetailRow) {
        row.timestamp = now_millis();
        self.send(Job::Detail(Box::new(row)));
    }

    /// Run a best-effort repo write on the worker so it stays off the request
    /// path and never contends with usage rows for SQLite's writer lock. It runs
    /// after the rows queued before it, in order with other tasks.
    pub fn defer(&self, task: impl FnOnce(&Repo) + Send + 'static) {
        self.send(Job::Task(Box::new(task)));
    }

    /// Waits until the worker has caught up enough to take the writes of one more request. `false`
    /// if that takes longer than `patience`: the database is stuck, not slow.
    pub async fn room(&self, patience: Duration) -> bool {
        let caught_up = || self.backlog.jobs.load(Ordering::SeqCst) < ROOM;
        if caught_up() {
            return true;
        }
        let wait = async {
            loop {
                let shrank = self.backlog.shrank.notified();
                if caught_up() {
                    return;
                }
                shrank.await;
            }
        };
        tokio::time::timeout(patience, wait).await.is_ok()
    }

    fn send(&self, job: Job) {
        self.backlog.jobs.fetch_add(1, Ordering::SeqCst);
        if self.tx.send(job).is_err() {
            self.backlog.jobs.fetch_sub(1, Ordering::SeqCst);
            self.dropped.fetch_add(1, Ordering::Relaxed);
            tracing::error!("the usage writer has stopped; a write was lost");
        }
    }

    /// Writes lost because the worker had stopped.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Block until every write queued before the call has landed, or `timeout`
    /// expires. Reports whether the drain completed. Blocking: call from a
    /// blocking context.
    pub fn flush(&self, timeout: Duration) -> bool {
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        self.send(Job::Flush(done_tx));
        !matches!(
            done_rx.recv_timeout(timeout),
            Err(mpsc::RecvTimeoutError::Timeout)
        )
    }
}

fn write_details(repo: &Repo, details: &mut Vec<DetailRow>, policy: &RequestDetailPolicy) {
    if let Err(error) = repo.write_request_details(std::mem::take(details), policy) {
        tracing::warn!(%error, "request detail write failed");
    }
}

/// One transaction for the whole batch; if it fails, retry each write on its own so one
/// that cannot land discards neither its neighbours nor the rest of its own request.
fn write_batch(repo: &Repo, batch: &mut Vec<UsageBundleWrite>) {
    if repo.write_usage_bundles(batch).is_err() {
        for bundle in batch.iter() {
            if let Err(error) = repo.write_usage_bundle(bundle) {
                tracing::warn!(%error, "usage write failed");
            }
            if let Some(session) = &bundle.session
                && let Err(error) = repo.upsert_agent_session(session)
            {
                tracing::warn!(%error, "agent session upsert failed");
            }
            if let Some(increment) = DailyIncrement::of(bundle) {
                upsert_daily_usage(repo, &increment);
            }
        }
    }
    batch.clear();
}
