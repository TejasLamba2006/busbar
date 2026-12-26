//! Two-tier Gemini thought-signature store (Go `translator/thought_signature_store.go`).
//!
//! L1 is a bounded in-memory map with a one-hour TTL. L2 is an optional
//! persister (SQLite in the gateway) written through a bounded queue drained
//! by a single thread, so a burst of tool calls never blocks the request that
//! produced them. Every persistence call is fail-open.

use chrono::{DateTime, Utc};
use parking_lot::{Mutex, RwLock};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::thread::JoinHandle;
use std::time::Duration;

pub const MAX_MEMORY_SIGNATURES: usize = 2000;
pub const MEMORY_TTL: Duration = Duration::from_secs(60 * 60);
/// Disk rows outlive the session that wrote them: this is what makes
/// "survives a restart" mean more than "within the hour".
pub const PERSISTENT_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
pub const MAX_PERSISTENT_SIGNATURES: usize = 10_000;
pub const WRITE_QUEUE_DEPTH: usize = 1024;
/// Rows the writer inserts between two trims, which bounds the table's
/// overshoot at one batch instead of one pruner interval.
pub const TRIM_EVERY_WRITES: usize = 1000;

const MAX_SIGNATURE_BYTES: usize = 32 * 1024;

/// One persisted signature row.
#[derive(Clone, Debug)]
pub struct PersistedSignature {
    pub key: String,
    pub signature: String,
    pub family: String,
    pub expires_at: DateTime<Utc>,
}

/// Persistence seam. Errors are logged and ignored by the store.
pub trait SignaturePersister: Send + Sync {
    fn save(
        &self,
        key: &str,
        signature: &str,
        family: &str,
        expires_at: DateTime<Utc>,
    ) -> Result<(), String>;
    fn get(&self, key: &str) -> Result<Option<PersistedSignature>, String>;
    fn load(&self, limit: usize) -> Result<Vec<PersistedSignature>, String>;
    fn prune(&self, now: DateTime<Utc>) -> Result<u64, String>;
    fn trim(&self, keep: usize) -> Result<u64, String>;
}

/// Normalized model family (`claude`, `gemini` or the lowercased model) so
/// signatures are not replayed to incompatible families.
pub fn signature_family(model: &str) -> String {
    let model = model.trim().to_lowercase();
    if model.contains("claude") {
        "claude".into()
    } else if model.contains("gemini") {
        "gemini".into()
    } else {
        model
    }
}

fn family_compatible(entry: &str, target: &str) -> bool {
    entry.is_empty() || target.is_empty() || entry == target
}

/// Corrupted signatures (double base64 from Vertex/Claude bridges, or over
/// 32 KiB) fall back to the default one, which the backend accepts.
pub fn normalize_gemini_thought_signature(signature: &str) -> String {
    let signature = signature.trim();
    if signature.is_empty() {
        String::new()
    } else if signature.starts_with("Q0FR") || signature.len() > MAX_SIGNATURE_BYTES {
        crate::gemini::DEFAULT_THINKING_SIGNATURE.to_owned()
    } else {
        signature.to_owned()
    }
}

fn clean_id(tool_call_id: &str) -> &str {
    tool_call_id
        .rfind("__ts__")
        .map_or(tool_call_id, |at| &tool_call_id[..at])
}

/// Keys a lookup may read, most specific first. A session-scoped request reads
/// only its own namespace; a sessionless one reads the bare keys, namespaced
/// to the API key when one is supplied.
fn lookup_keys(tool_call_id: &str, clean: &str, session_id: &str, api_key_id: &str) -> Vec<String> {
    let prefix = if !session_id.is_empty() {
        format!("{session_id}:")
    } else if !api_key_id.is_empty() {
        format!("{api_key_id}:")
    } else {
        String::new()
    };
    let mut keys = vec![format!("{prefix}{tool_call_id}")];
    if clean != tool_call_id {
        keys.push(format!("{prefix}{clean}"));
    }
    keys
}

/// Deadline for a row copied up from disk: the memory TTL, capped by the row's
/// own expiry so a shorter-lived row is never outlived by its memory copy.
fn l1_expiry(now: DateTime<Utc>, row_expiry: DateTime<Utc>) -> DateTime<Utc> {
    (now + MEMORY_TTL).min(row_expiry)
}

fn plus(now: DateTime<Utc>, span: Duration) -> DateTime<Utc> {
    now + chrono::Duration::from_std(span).unwrap_or(chrono::Duration::MAX)
}

#[derive(Clone)]
struct Entry {
    signature: String,
    family: String,
    expires_at: DateTime<Utc>,
}

enum Task {
    Write {
        key: String,
        signature: String,
        family: String,
        expires_at: DateTime<Utc>,
    },
    /// Writes nothing; signals once every task queued before it has landed.
    Barrier(mpsc::Sender<()>),
}

struct Persistence {
    persister: Arc<dyn SignaturePersister>,
    queue: SyncSender<Task>,
    pruner_stop: mpsc::Sender<()>,
    writer: JoinHandle<()>,
    pruner: JoinHandle<()>,
}

#[derive(Default)]
struct Inner {
    entries: HashMap<String, Entry>,
    /// FIFO eviction order; may hold keys already removed until the next prune.
    order: VecDeque<String>,
    persistence: Option<Persistence>,
}

impl Inner {
    fn insert(&mut self, key: String, entry: Entry) {
        if self.entries.insert(key.clone(), entry).is_none() {
            self.order.push_back(key);
        }
    }

    fn prune_expired(&mut self, now: DateTime<Utc>) {
        let before = self.entries.len();
        self.entries.retain(|_, entry| now <= entry.expires_at);
        if self.entries.len() != before || self.order.len() > self.entries.len() {
            let entries = &self.entries;
            self.order.retain(|key| entries.contains_key(key));
        }
        while self.entries.len() > MAX_MEMORY_SIGNATURES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }
}

/// Process-wide signature memory with optional write-behind persistence.
#[derive(Default)]
pub struct SignatureStore {
    inner: RwLock<Inner>,
    /// Serializes attach/detach so two swaps never interleave.
    lifecycle: Mutex<()>,
    dropped: AtomicU64,
}

impl SignatureStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Writes refused because the queue was full. L1 still holds those entries,
    /// so only restart recovery loses them.
    pub fn dropped_writes(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Attaches (or with `None` detaches) a backing store and hydrates memory
    /// from it. Always clears memory first: tests simulate a restart this way.
    /// The previous writer drains its queue before this returns.
    pub fn set_persistence(&self, persister: Option<Arc<dyn SignaturePersister>>) {
        let _swap = self.lifecycle.lock();
        let previous = {
            let mut inner = self.inner.write();
            inner.entries.clear();
            inner.order.clear();
            inner.persistence.take()
        };
        if let Some(previous) = previous {
            shutdown(previous);
        }
        let Some(persister) = persister else { return };

        // A failed hydrate must not stop the pruner: writes still land on disk.
        match persister.load(MAX_MEMORY_SIGNATURES) {
            Err(error) => tracing::warn!(%error, "thought signature hydration skipped"),
            Ok(rows) => {
                let now = Utc::now();
                let mut inner = self.inner.write();
                for row in rows.into_iter().filter(|row| now < row.expires_at) {
                    let entry = Entry {
                        signature: row.signature,
                        family: row.family,
                        expires_at: l1_expiry(now, row.expires_at),
                    };
                    inner.insert(row.key, entry);
                }
            }
        }

        let (queue, rx) = mpsc::sync_channel::<Task>(WRITE_QUEUE_DEPTH);
        let (pruner_stop, stop_rx) = mpsc::channel::<()>();
        let writer = {
            let persister = Arc::clone(&persister);
            std::thread::spawn(move || write_loop(&*persister, &rx))
        };
        let pruner = {
            let persister = Arc::clone(&persister);
            std::thread::spawn(move || prune_loop(&*persister, &stop_rx))
        };
        self.inner.write().persistence = Some(Persistence {
            persister,
            queue,
            pruner_stop,
            writer,
            pruner,
        });
    }

    /// Whether a persister and its pruner are attached.
    pub fn persistence_attached(&self) -> bool {
        self.inner.read().persistence.is_some()
    }

    /// Stores a signature under the bare, session- and API-key-scoped keys.
    pub fn store(
        &self,
        tool_call_id: &str,
        signature: &str,
        session_id: &str,
        model: &str,
        api_key_id: &str,
    ) {
        if tool_call_id.is_empty() || signature.is_empty() {
            return;
        }
        let family = signature_family(model);
        let now = Utc::now();
        // Two clocks: memory keeps the short TTL, the disk row the long one.
        let memory_expiry = plus(now, MEMORY_TTL);
        let disk_expiry = plus(now, PERSISTENT_TTL);
        let clean = clean_id(tool_call_id);

        let mut keys = vec![tool_call_id.to_owned()];
        if clean != tool_call_id {
            keys.push(clean.to_owned());
        }
        if !session_id.is_empty() || !api_key_id.is_empty() {
            keys.extend(lookup_keys(tool_call_id, clean, session_id, api_key_id));
        }

        let mut inner = self.inner.write();
        inner.prune_expired(now);
        for key in &keys {
            let entry = Entry {
                signature: signature.to_owned(),
                family: family.clone(),
                expires_at: memory_expiry,
            };
            inner.insert(key.clone(), entry);
        }
        let Some(persistence) = &inner.persistence else {
            return;
        };
        // Never blocks: a full queue drops the row (fail-open).
        for key in keys {
            let task = Task::Write {
                key,
                signature: signature.to_owned(),
                family: family.clone(),
                expires_at: disk_expiry,
            };
            if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) =
                persistence.queue.try_send(task)
            {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Signature for a tool-call id scoped to its conversation and model
    /// family, reading through to the persister on a memory miss.
    pub fn get(
        &self,
        tool_call_id: &str,
        session_id: &str,
        model: &str,
        api_key_id: &str,
    ) -> String {
        if tool_call_id.is_empty() {
            return String::new();
        }
        let target = signature_family(model);
        let clean = clean_id(tool_call_id);
        let candidates = lookup_keys(tool_call_id, clean, session_id, api_key_id);
        let now = Utc::now();

        let persister = {
            let inner = self.inner.read();
            for key in &candidates {
                let Some(entry) = inner.entries.get(key) else {
                    continue;
                };
                if now >= entry.expires_at || !family_compatible(&entry.family, &target) {
                    continue;
                }
                let normalized = normalize_gemini_thought_signature(&entry.signature);
                if !normalized.is_empty() {
                    return normalized;
                }
            }
            match &inner.persistence {
                Some(persistence) => Arc::clone(&persistence.persister),
                None => return String::new(),
            }
        };

        // Evicted from L1 or written by a previous process: read through.
        for key in candidates {
            let row = match persister.get(&key) {
                Ok(row) => row,
                Err(error) => {
                    tracing::warn!(%error, "thought signature lookup skipped");
                    return String::new();
                }
            };
            let Some(row) = row else { continue };
            if now >= row.expires_at || !family_compatible(&row.family, &target) {
                continue;
            }
            let normalized = normalize_gemini_thought_signature(&row.signature);
            if normalized.is_empty() {
                continue;
            }
            let mut inner = self.inner.write();
            let entry = Entry {
                signature: normalized.clone(),
                family: row.family,
                expires_at: l1_expiry(Utc::now(), row.expires_at),
            };
            inner.insert(key, entry);
            // Same ceiling as a write; gated so a common miss skips the scan.
            if inner.entries.len() > MAX_MEMORY_SIGNATURES {
                inner.prune_expired(Utc::now());
            }
            return normalized;
        }
        String::new()
    }

    /// Forgets every in-memory signature (tests, `/purge`).
    pub fn clear(&self) {
        let mut inner = self.inner.write();
        inner.entries.clear();
        inner.order.clear();
    }

    /// Drops every in-memory signature remembered for a conversation.
    pub fn purge_session(&self, session_id: &str) {
        if session_id.is_empty() {
            return;
        }
        let prefix = format!("{session_id}:");
        let mut inner = self.inner.write();
        inner.entries.retain(|key, _| !key.starts_with(&prefix));
        let Inner { entries, order, .. } = &mut *inner;
        order.retain(|key| entries.contains_key(key));
    }

    /// Blocks until every write queued before this call was attempted. A full
    /// queue skips the barrier: it could not promise ordering and waiting would
    /// defeat the fail-open contract.
    pub fn drain_signature_writes(&self) {
        let queue = match &self.inner.read().persistence {
            Some(persistence) => persistence.queue.clone(),
            None => return,
        };
        let (done, waiter) = mpsc::channel();
        if queue.try_send(Task::Barrier(done)).is_ok() {
            let _ = waiter.recv();
        }
    }
}

impl Drop for SignatureStore {
    fn drop(&mut self) {
        if let Some(previous) = self.inner.get_mut().persistence.take() {
            shutdown(previous);
        }
    }
}

/// Stops both threads; the writer delivers everything already queued first.
fn shutdown(persistence: Persistence) {
    let Persistence {
        queue,
        pruner_stop,
        writer,
        pruner,
        ..
    } = persistence;
    drop(queue);
    drop(pruner_stop);
    let _ = writer.join();
    let _ = pruner.join();
}

fn write_loop(persister: &dyn SignaturePersister, queue: &mpsc::Receiver<Task>) {
    let mut writes = 0usize;
    // recv fails only once every sender is gone and the queue is empty, so a
    // shutdown still lands whatever was accepted.
    while let Ok(task) = queue.recv() {
        match task {
            Task::Barrier(done) => {
                let _ = done.send(());
            }
            Task::Write {
                key,
                signature,
                family,
                expires_at,
            } => {
                if let Err(error) = persister.save(&key, &signature, &family, expires_at) {
                    tracing::warn!(%error, "thought signature persist skipped");
                }
                writes += 1;
                if writes >= TRIM_EVERY_WRITES {
                    writes = 0;
                    if let Err(error) = persister.trim(MAX_PERSISTENT_SIGNATURES) {
                        tracing::warn!(%error, "thought signature trim skipped");
                    }
                }
            }
        }
    }
}

fn prune_loop(persister: &dyn SignaturePersister, stop: &mpsc::Receiver<()>) {
    while let Err(RecvTimeoutError::Timeout) = stop.recv_timeout(MEMORY_TTL) {
        if let Err(error) = persister.prune(Utc::now()) {
            tracing::warn!(%error, "thought signature prune skipped");
        }
        // Expiry is not a bound on a gateway that keeps writing.
        if let Err(error) = persister.trim(MAX_PERSISTENT_SIGNATURES) {
            tracing::warn!(%error, "thought signature trim skipped");
        }
    }
}

#[cfg(test)]
mod tests;
