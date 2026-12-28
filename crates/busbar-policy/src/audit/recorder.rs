use super::chain::entry_hash;
use super::otlp::ExporterStats;
use super::{Entry, NewEvent, to_entry};
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Where committed batches go.
pub trait EntryStore: Send + Sync {
    fn batch_insert(&self, entries: &[Entry]) -> Result<(), String>;
}

/// Receives only the rows that were committed.
pub trait Exporter: Send + Sync {
    fn enqueue(&self, entries: &[Entry]);
    fn stop(&self, deadline: Duration);
    fn stats(&self) -> Option<ExporterStats> {
        None
    }
}

/// Recorder settings; zero values take the defaults.
#[derive(Clone, Default)]
pub struct Config {
    /// Events held before new ones are dropped (default 4096).
    pub buffer_size: usize,
    /// How often a partial batch is written (default 500ms).
    pub flush_interval: Duration,
    /// Rows per insert, and the size that triggers a write early (default 200).
    pub flush_size: usize,
    /// HMAC key for the chain; empty falls back to plain SHA-256.
    pub key: Vec<u8>,
    /// Names this writer's chain; defaults to a fresh `ins_` id.
    pub instance_id: String,
    pub default_tenant_id: String,
}

/// Counters for the dashboard.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct RecorderStats {
    pub enabled: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub chain_id: String,
    pub queued: usize,
    pub written: i64,
    pub failed: i64,
    pub dropped: i64,
}

/// A fresh writer-instance id: `ins_` + 16 hex.
pub fn new_instance_id() -> String {
    format!("ins_{}", hex::encode(rand::random::<[u8; 8]>()))
}

struct State {
    queue: VecDeque<Entry>,
    flush_waiters: Vec<mpsc::Sender<()>>,
    stop: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    store: Arc<dyn EntryStore>,
    exporter: Option<Arc<dyn Exporter>>,
    key: Vec<u8>,
    chain_id: String,
    buffer_size: usize,
    flush_interval: Duration,
    flush_size: usize,
    written: AtomicI64,
    failed: AtomicI64,
    dropped: AtomicI64,
}

/// Records audit events without ever blocking the request path. Events queue in
/// a bounded buffer (overflow is counted and dropped), a worker thread chains
/// them (`chain_seq`, `prev_hash`, `hash`) and writes them in batches. A failed
/// batch does not advance the chain, and only committed rows reach the exporter.
pub struct Recorder {
    shared: Arc<Shared>,
    tenant_id: String,
    done: Mutex<Option<mpsc::Receiver<()>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Recorder {
    pub fn new(
        store: Arc<dyn EntryStore>,
        exporter: Option<Arc<dyn Exporter>>,
        cfg: Config,
    ) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                queue: VecDeque::new(),
                flush_waiters: Vec::new(),
                stop: false,
            }),
            wake: Condvar::new(),
            store,
            exporter,
            key: cfg.key,
            chain_id: if cfg.instance_id.is_empty() {
                new_instance_id()
            } else {
                cfg.instance_id
            },
            buffer_size: if cfg.buffer_size == 0 {
                4096
            } else {
                cfg.buffer_size
            },
            flush_interval: if cfg.flush_interval.is_zero() {
                Duration::from_millis(500)
            } else {
                cfg.flush_interval
            },
            flush_size: if cfg.flush_size == 0 {
                200
            } else {
                cfg.flush_size
            },
            written: AtomicI64::new(0),
            failed: AtomicI64::new(0),
            dropped: AtomicI64::new(0),
        });
        let (done_tx, done_rx) = mpsc::channel();
        let worker = {
            let shared = shared.clone();
            std::thread::spawn(move || {
                run(&shared);
                let _ = done_tx.send(());
            })
        };
        Self {
            shared,
            tenant_id: cfg.default_tenant_id,
            done: Mutex::new(Some(done_rx)),
            worker: Mutex::new(Some(worker)),
        }
    }

    /// Queue an event. Never blocks: a full queue drops the event and counts it,
    /// because an audit sink that stalls cannot stall the gateway.
    pub fn record(&self, ev: NewEvent) {
        let e = to_entry(ev, &self.tenant_id);
        let mut st = self.shared.state.lock();
        if st.queue.len() >= self.shared.buffer_size {
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        st.queue.push_back(e);
        if st.queue.len() >= self.shared.flush_size {
            self.shared.wake.notify_one();
        }
    }

    /// Write everything queued so far, waiting at most `timeout`.
    pub fn flush(&self, timeout: Duration) {
        let (tx, rx) = mpsc::channel();
        {
            let mut st = self.shared.state.lock();
            if st.stop {
                return;
            }
            st.flush_waiters.push(tx);
        }
        self.shared.wake.notify_one();
        let _ = rx.recv_timeout(timeout);
    }

    /// Drain the queue, stop the worker and the exporter, waiting at most `deadline`.
    pub fn stop(&self, deadline: Duration) {
        self.shared.state.lock().stop = true;
        self.shared.wake.notify_one();
        if let Some(rx) = self.done.lock().take() {
            let _ = rx.recv_timeout(deadline);
        }
        if let Some(handle) = self.worker.lock().take() {
            // Detached on timeout: the worker finishes its batch on its own.
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
        if let Some(exp) = &self.shared.exporter {
            exp.stop(deadline);
        }
    }

    /// Exporter counters, when the exporter reports any.
    pub fn exporter_stats(&self) -> Option<ExporterStats> {
        self.shared.exporter.as_ref()?.stats()
    }

    pub fn chain_id(&self) -> &str {
        &self.shared.chain_id
    }

    pub fn key(&self) -> &[u8] {
        &self.shared.key
    }

    pub fn stats(&self) -> RecorderStats {
        RecorderStats {
            enabled: true,
            chain_id: self.shared.chain_id.clone(),
            queued: self.shared.state.lock().queue.len(),
            written: self.shared.written.load(Ordering::Relaxed),
            failed: self.shared.failed.load(Ordering::Relaxed),
            dropped: self.shared.dropped.load(Ordering::Relaxed),
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        // Best effort so a dropped recorder does not leak its worker thread.
        self.stop(Duration::from_secs(1));
    }
}

/// Worker loop: write when the queue reaches the flush size, on the tick, on a
/// flush request, and finally on stop.
fn run(shared: &Shared) {
    let mut seq = 0_i64;
    let mut prev_hash = String::new();
    let mut next_tick = Instant::now() + shared.flush_interval;
    loop {
        let (batches, waiters, stop) = {
            let mut st = shared.state.lock();
            loop {
                let due = Instant::now() >= next_tick;
                if st.stop
                    || !st.flush_waiters.is_empty()
                    || st.queue.len() >= shared.flush_size
                    || due
                {
                    break;
                }
                shared.wake.wait_until(&mut st, next_tick);
            }
            let size_trigger = st.queue.len() >= shared.flush_size;
            let timed = Instant::now() >= next_tick;
            let take_all = st.stop || !st.flush_waiters.is_empty() || timed;
            if timed {
                next_tick = Instant::now() + shared.flush_interval;
            }
            let mut batches: Vec<Vec<Entry>> = Vec::new();
            while !st.queue.is_empty()
                && (take_all || size_trigger && st.queue.len() >= shared.flush_size)
            {
                let n = st.queue.len().min(shared.flush_size);
                batches.push(st.queue.drain(..n).collect());
            }
            (batches, std::mem::take(&mut st.flush_waiters), st.stop)
        };
        for batch in batches {
            write(shared, batch, &mut seq, &mut prev_hash);
        }
        for w in waiters {
            let _ = w.send(());
        }
        if stop {
            return;
        }
    }
}

/// Chain and commit one batch. The sequence only advances once the store has
/// accepted the batch, so a failed insert leaves no gap for the next one.
fn write(shared: &Shared, mut batch: Vec<Entry>, seq: &mut i64, prev_hash: &mut String) {
    let (mut s, mut prev) = (*seq, prev_hash.clone());
    for e in &mut batch {
        s += 1;
        e.chain_id = shared.chain_id.clone();
        e.chain_seq = s;
        e.prev_hash = prev.clone();
        e.hash = entry_hash(&shared.key, e);
        prev = e.hash.clone();
    }
    if let Err(err) = shared.store.batch_insert(&batch) {
        shared
            .failed
            .fetch_add(batch.len() as i64, Ordering::Relaxed);
        tracing::warn!(%err, count = batch.len(), "audit batch insert failed");
        return;
    }
    *seq = s;
    *prev_hash = prev;
    shared
        .written
        .fetch_add(batch.len() as i64, Ordering::Relaxed);
    if let Some(exp) = &shared.exporter {
        exp.enqueue(&batch);
    }
}
