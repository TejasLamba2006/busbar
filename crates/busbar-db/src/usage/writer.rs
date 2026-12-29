//! Off-path usage persistence (Go `handlers/chat/usage_writer.go`).
//!
//! Every usage write shares SQLite's single WAL writer. Running them from
//! per-request blocking tasks made each completion contend with the others and
//! with the request path's own pooled-connection reads. One worker thread keeps
//! the ledger FIFO and the response path free of its backlog. The queue is
//! bounded: a full queue drops the row with a warning, like Go.

use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicU64, Ordering},
    mpsc::{self, SyncSender, TrySendError},
};
use std::time::{Duration, Instant};

use super::{DailyIncrement, DetailRow, UsageBundleWrite, now_millis, upsert_daily_usage};
use crate::repo::Repo;
use crate::settings::RequestDetailPolicy;

/// Pending-write bound. Go stops at 256, which a burst of a few hundred requests overruns; the rows
/// it drops are spend that budgets never see.
const QUEUE_DEPTH: usize = 4096;

/// Most bundles committed in one transaction.
const MAX_BATCH: usize = 128;

enum Job {
    Bundle(Box<UsageBundleWrite>),
    Detail(Box<DetailRow>),
    Task(Box<dyn FnOnce(&Repo) + Send>),
    Flush(SyncSender<()>),
}

/// Cheap-to-clone handle to the single usage-write worker. The worker drains
/// the queue and exits once every handle is dropped.
#[derive(Clone)]
pub struct UsageWriter {
    tx: SyncSender<Job>,
    dropped: Arc<AtomicU64>,
    /// Taken from the last request's settings row, so the worker never reads it again.
    policy: Arc<Mutex<RequestDetailPolicy>>,
}

impl UsageWriter {
    pub fn new(repo: Arc<Repo>) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Job>(QUEUE_DEPTH);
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
                    while let Some(job) = next.take() {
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
                        task(&repo);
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
                    if let Some(done) = flushed {
                        let _ = done.send(());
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
            dropped: Arc::new(AtomicU64::new(0)),
            policy,
        }
    }

    /// How the worker stores the request details queued from now on.
    pub fn set_detail_policy(&self, policy: RequestDetailPolicy) {
        *self.policy.lock().unwrap_or_else(PoisonError::into_inner) = policy;
    }

    /// Queue `bundle` for the worker; never blocks. A full queue drops it.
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
