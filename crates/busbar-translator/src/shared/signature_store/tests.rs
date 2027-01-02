use super::*;
use busbar_db::{Db, repo::Repo, schema};
use parking_lot::Condvar;
use std::sync::atomic::AtomicI64;
use std::time::Instant;

fn open_repo() -> (tempfile::TempDir, Arc<Repo>) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = Db::open(dir.path().join("signatures.sqlite")).expect("open db");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Arc::new(Repo::new(db)))
}

/// Wraps a real repo; can fail the hydrate, stall saves, and observe overlap.
struct TestPersister {
    repo: Arc<Repo>,
    fail_load: bool,
    open: (Mutex<bool>, Condvar),
    trims: Mutex<Vec<usize>>,
    inflight: AtomicI64,
    max_inflight: AtomicI64,
    saves: AtomicI64,
    save_delay: Duration,
}

impl TestPersister {
    fn new(repo: &Arc<Repo>) -> Arc<Self> {
        Arc::new(Self {
            repo: Arc::clone(repo),
            fail_load: false,
            open: (Mutex::new(true), Condvar::new()),
            trims: Mutex::new(Vec::new()),
            inflight: AtomicI64::new(0),
            max_inflight: AtomicI64::new(0),
            saves: AtomicI64::new(0),
            save_delay: Duration::ZERO,
        })
    }
    fn with(repo: &Arc<Repo>, configure: impl FnOnce(&mut Self)) -> Arc<Self> {
        let mut persister = Arc::try_unwrap(Self::new(repo)).ok().expect("unique");
        configure(&mut persister);
        Arc::new(persister)
    }
    fn set_open(&self, open: bool) {
        *self.open.0.lock() = open;
        self.open.1.notify_all();
    }
}

fn row(row: busbar_db::repo::ThoughtSignatureRow) -> PersistedSignature {
    PersistedSignature {
        key: row.key,
        signature: row.signature,
        family: row.family,
        expires_at: row.expires_at,
    }
}

impl SignaturePersister for TestPersister {
    fn save(
        &self,
        key: &str,
        signature: &str,
        family: &str,
        expires_at: DateTime<Utc>,
    ) -> Result<(), String> {
        {
            let mut open = self.open.0.lock();
            while !*open {
                self.open.1.wait(&mut open);
            }
        }
        let now = self.inflight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_inflight.fetch_max(now, Ordering::SeqCst);
        if !self.save_delay.is_zero() {
            std::thread::sleep(self.save_delay);
        }
        self.saves.fetch_add(1, Ordering::SeqCst);
        let result = self
            .repo
            .save_thought_signature(key, signature, family, expires_at)
            .map_err(|error| error.to_string());
        self.inflight.fetch_sub(1, Ordering::SeqCst);
        result
    }
    fn get(&self, key: &str) -> Result<Option<PersistedSignature>, String> {
        let found = self.repo.get_thought_signature(key);
        found.map(|found| found.map(row)).map_err(|e| e.to_string())
    }
    fn load(&self, limit: usize) -> Result<Vec<PersistedSignature>, String> {
        if self.fail_load {
            return Err("database is locked".into());
        }
        let rows = self.repo.load_thought_signatures(limit);
        rows.map(|rows| rows.into_iter().map(row).collect())
            .map_err(|e| e.to_string())
    }
    fn prune(&self, now: DateTime<Utc>) -> Result<u64, String> {
        self.repo
            .prune_thought_signatures(now)
            .map_err(|e| e.to_string())
    }
    fn trim(&self, keep: usize) -> Result<u64, String> {
        self.trims.lock().push(keep);
        self.repo
            .trim_thought_signatures(keep)
            .map_err(|e| e.to_string())
    }
}

/// Detaches persistence (draining the writer) even when an assertion panics.
struct Detach<'a>(&'a SignatureStore, Option<Arc<TestPersister>>);
impl Drop for Detach<'_> {
    fn drop(&mut self) {
        if let Some(persister) = &self.1 {
            persister.set_open(true);
        }
        self.0.set_persistence(None);
    }
}

fn count_rows(repo: &Repo) -> i64 {
    repo.db()
        .with(|conn| {
            conn.query_row("SELECT COUNT(1) FROM thoughtSignatures", [], |r| r.get(0))
                .map_err(|e| busbar_db::Error::Db(e.to_string()))
        })
        .expect("count rows")
}

fn insert_raw(repo: &Repo, key: &str, expires: DateTime<Utc>, stamp: DateTime<Utc>) {
    let (expires, stamp) = (
        expires.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        stamp.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    );
    repo.db()
        .with(|conn| {
            conn.execute(
                "INSERT INTO thoughtSignatures(key, signature, family, expiresAt, updatedAt) VALUES(?, 'SIG_SEED', 'gemini', ?, ?)",
                (key, &expires, &stamp),
            )
            .map_err(|e| busbar_db::Error::Db(e.to_string()))
        })
        .expect("insert raw row");
}

#[test]
fn signatures_stay_isolated_between_api_keys() {
    let store = SignatureStore::new();
    let (call, model) = ("call_shared", "gemini-2.5-pro");
    store.store(call, "SIG_A", "", model, "key-a");
    store.store(call, "SIG_B", "", model, "key-b");
    assert_eq!(store.get(call, "", model, "key-a"), "SIG_A");
    assert_eq!(store.get(call, "", model, "key-b"), "SIG_B");
    assert_eq!(store.get(call, "", model, "key-c"), "", "another key's signature was returned");
}

#[test]
fn purging_a_session_forgets_only_its_signatures() {
    let store = SignatureStore::new();
    let (call, model) = ("call_purge", "gemini-2.5-pro");
    store.store(call, "SIG_ONE", "sess-1", model, "");
    store.store(call, "SIG_TWO", "sess-2", model, "");
    store.purge_session("sess-1");
    assert_eq!(store.get(call, "sess-1", model, ""), "");
    assert_eq!(store.get(call, "sess-2", model, ""), "SIG_TWO");
}

// go: internal/translator/thought_signature_bounds_test.go::TestThoughtSignatureStore_BoundsRowsAtWriteTime
#[test]
fn bounds_rows_at_write_time() {
    let (_dir, repo) = open_repo();
    // Seed the ceiling directly so the test measures the write path.
    let (expires, stamp) = (plus(Utc::now(), PERSISTENT_TTL), Utc::now());
    let (expires_s, stamp_s) = (
        expires.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        stamp.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    );
    repo.db()
        .with(|conn| {
            let db = |e: rusqlite::Error| busbar_db::Error::Db(e.to_string());
            conn.execute_batch("BEGIN").map_err(db)?;
            let mut insert = conn
                .prepare("INSERT INTO thoughtSignatures(key, signature, family, expiresAt, updatedAt) VALUES(?, 'SIG_SEED', 'gemini', ?, ?)")
                .map_err(db)?;
            for i in 0..MAX_PERSISTENT_SIGNATURES {
                insert.execute((format!("seed_{i}"), &expires_s, &stamp_s)).map_err(db)?;
            }
            conn.execute_batch("COMMIT").map_err(db)
        })
        .expect("seed ceiling");

    let persister = TestPersister::new(&repo);
    let store = SignatureStore::new();
    let _detach = Detach(&store, None);
    store.set_persistence(Some(persister.clone()));

    // Batches with a drain between them: the writer keeps up, so no row is
    // refused for a full queue (that is the fail-open path, not a missing bound).
    let calls = TRIM_EVERY_WRITES * 3;
    for i in 0..calls {
        store.store(
            &format!("call_bound_{i}"),
            "SIG_BOUND",
            "sess_bound",
            "gemini-2.5-pro",
            "",
        );
        if i % 100 == 99 {
            store.drain_signature_writes();
        }
    }
    store.drain_signature_writes();

    let rows = count_rows(&repo);
    let limit = (MAX_PERSISTENT_SIGNATURES + TRIM_EVERY_WRITES) as i64;
    assert!(
        rows <= limit,
        "{rows} rows after {calls} calls: ceiling not enforced on the write path"
    );
    assert!(
        !persister.trims.lock().is_empty(),
        "no trim ran while rows were being written"
    );
}

// go: internal/translator/thought_signature_bounds_test.go::TestThoughtSignatureStore_L1BoundedOnReadThrough
#[test]
fn l1_bounded_on_read_through() {
    let (_dir, repo) = open_repo();
    // A failing hydrate leaves L1 empty so every lookup reads through.
    let persister = TestPersister::with(&repo, |p| p.fail_load = true);
    let store = SignatureStore::new();
    let _detach = Detach(&store, None);
    store.set_persistence(Some(persister));

    let keys = MAX_MEMORY_SIGNATURES + 500;
    let expires = plus(Utc::now(), PERSISTENT_TTL);
    for i in 0..keys {
        repo.save_thought_signature(
            &format!("call_rt_{i}"),
            &format!("SIG_RT_{i}"),
            "gemini",
            expires,
        )
        .expect("seed");
    }
    for i in 0..keys {
        let got = store.get(&format!("call_rt_{i}"), "", "gemini-2.5-pro", "");
        assert_eq!(got, format!("SIG_RT_{i}"), "read-through for call_rt_{i}");
    }
    let inner = store.inner.read();
    assert!(
        inner.entries.len() <= MAX_MEMORY_SIGNATURES,
        "L1 holds {} entries over the {MAX_MEMORY_SIGNATURES} cap",
        inner.entries.len()
    );
    assert!(
        inner.order.len() <= inner.entries.len(),
        "pruned keys leaked into the FIFO queue"
    );
}

// go: internal/translator/thought_signature_bounds_test.go::TestThoughtSignatureStore_L1UsesMemoryTTL
#[test]
fn l1_uses_memory_ttl() {
    let (_dir, repo) = open_repo();
    let at_most = chrono::Duration::from_std(MEMORY_TTL).unwrap() + chrono::Duration::minutes(1);

    // hydrate
    let key = "call_ttl_hydrate";
    repo.save_thought_signature(key, "SIG_TTL", "gemini", plus(Utc::now(), PERSISTENT_TTL))
        .expect("seed");
    let store = SignatureStore::new();
    let _detach = Detach(&store, None);
    store.set_persistence(None);
    store.set_persistence(Some(TestPersister::new(&repo)));
    let expiry = store
        .inner
        .read()
        .entries
        .get(key)
        .expect("hydrate brought the key into L1")
        .expires_at;
    assert!(
        expiry - Utc::now() <= at_most,
        "hydrated entry outlives the memory TTL"
    );

    // read-through
    let key = "call_ttl_readthrough";
    repo.save_thought_signature(
        key,
        "SIG_TTL_RT",
        "gemini",
        plus(Utc::now(), PERSISTENT_TTL),
    )
    .expect("seed");
    let persister = TestPersister::with(&repo, |p| p.fail_load = true);
    store.set_persistence(None);
    store.set_persistence(Some(persister));
    assert_eq!(store.get(key, "", "gemini-2.5-pro", ""), "SIG_TTL_RT");
    let expiry = store
        .inner
        .read()
        .entries
        .get(key)
        .expect("read-through repopulated")
        .expires_at;
    assert!(
        expiry - Utc::now() <= at_most,
        "read-through entry outlives the memory TTL"
    );
}

// go: internal/translator/thought_signature_bounds_test.go::TestRepo_TrimThoughtSignaturesStableWithinSameSecond
#[test]
fn trim_stable_within_same_second() {
    let (_dir, repo) = open_repo();
    let stamp = Utc::now();
    let expires = stamp + chrono::Duration::hours(1);
    for key in ["same1", "same2", "same3", "same4", "same5"] {
        insert_raw(&repo, key, expires, stamp);
    }
    repo.trim_thought_signatures(3).expect("trim");
    let rows = repo.load_thought_signatures(100).expect("load after trim");
    assert_eq!(rows.len(), 3, "expected 3 rows after the trim");
    for row in rows {
        assert!(
            row.key != "same1" && row.key != "same2",
            "trim kept {} and dropped a row written after it",
            row.key
        );
    }
}

// go: internal/translator/thought_signature_queue_test.go::TestThoughtSignatureStore_QueueSaturationFailOpen
#[test]
fn queue_saturation_fail_open() {
    let (_dir, repo) = open_repo();
    let persister = TestPersister::new(&repo);
    persister.set_open(false);
    let store = SignatureStore::new();
    let _detach = Detach(&store, Some(persister.clone()));
    store.set_persistence(Some(persister));

    // The writer is stalled; a blocking write path would hang this loop.
    let burst = WRITE_QUEUE_DEPTH + 200;
    let start = Instant::now();
    for i in 0..burst {
        store.store(
            &format!("call_burst_{i}"),
            &format!("SIG_BURST_{i}"),
            "sess_burst",
            "gemini-2.5-pro",
            "",
        );
    }
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "burst blocked on the stalled backend"
    );
    assert!(
        store.dropped_writes() > 0,
        "no write dropped: queue not bounded at {WRITE_QUEUE_DEPTH}"
    );

    let last = burst - 1;
    let got = store.get(
        &format!("call_burst_{last}"),
        "sess_burst",
        "gemini-2.5-pro",
        "",
    );
    assert_eq!(
        got,
        format!("SIG_BURST_{last}"),
        "L1 lost the newest entry during saturation"
    );
}

// go: internal/translator/thought_signature_queue_test.go::TestThoughtSignatureStore_QueueDrainsOnShutdown
#[test]
fn queue_drains_on_shutdown() {
    let (_dir, repo) = open_repo();
    let persister = TestPersister::new(&repo);
    persister.set_open(false);
    let store = SignatureStore::new();
    let _detach = Detach(&store, Some(persister.clone()));
    store.set_persistence(Some(persister.clone()));
    for i in 0..5 {
        store.store(
            &format!("call_drain_{i}"),
            &format!("SIG_DRAIN_{i}"),
            "sess_drain",
            "gemini-2.5-flash",
            "",
        );
    }
    // Detaching stops the writer, which must drain before returning.
    persister.set_open(true);
    let start = Instant::now();
    store.set_persistence(None);
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "detach did not drain promptly"
    );
    for i in 0..5 {
        let found = repo
            .get_thought_signature(&format!("call_drain_{i}"))
            .expect("read back");
        assert!(
            found.is_some(),
            "call_drain_{i} was accepted but never reached the database"
        );
    }
}

// go: internal/translator/thought_signature_queue_test.go::TestThoughtSignatureStore_WritesAreSerialized
#[test]
fn writes_are_serialized() {
    let (_dir, repo) = open_repo();
    let persister = TestPersister::with(&repo, |p| p.save_delay = Duration::from_millis(1));
    let store = SignatureStore::new();
    let _detach = Detach(&store, None);
    store.set_persistence(Some(persister.clone()));
    for i in 0..20 {
        store.store(
            &format!("call_serial_{i}"),
            "SIG",
            "sess_serial",
            "gemini-2.5-flash",
            "",
        );
    }
    store.drain_signature_writes();
    assert!(
        persister.max_inflight.load(Ordering::SeqCst) <= 1,
        "saves ran concurrently; the design is one writer"
    );
    assert!(
        persister.saves.load(Ordering::SeqCst) > 0,
        "no save reached the persister"
    );
}

// go: internal/translator/thought_signature_store_restart_test.go::TestThoughtSignatureStore_SurvivesRestart
#[test]
fn survives_restart() {
    let (_dir, repo) = open_repo();
    let store = SignatureStore::new();
    let _detach = Detach(&store, None);
    let restart = |store: &SignatureStore| {
        store.set_persistence(None); // drops L1 memory, as a process exit would
        store.set_persistence(Some(TestPersister::new(&repo)));
    };

    // RestartRecovery
    let (call, session, sig, model) = (
        "call_persist_001",
        "sess_persist",
        "PERSISTED_SIGNATURE_001",
        "gemini-2.5-flash",
    );
    store.set_persistence(Some(TestPersister::new(&repo)));
    store.store(call, sig, session, model, "");
    assert_eq!(store.get(call, session, model, ""), sig, "pre-restart read");
    restart(&store);
    assert_eq!(store.get(call, session, model, ""), sig, "after restart");

    // ExpiryStillHidesStaleRow
    let (call, session) = ("call_expired_g26", "sess_expired_g26");
    store.set_persistence(None);
    repo.save_thought_signature(
        &format!("{session}:{call}"),
        "STALE_SIGNATURE",
        "gemini",
        Utc::now() - chrono::Duration::minutes(1),
    )
    .expect("seed expired row");
    restart(&store);
    assert_eq!(
        store.get(call, session, "gemini-2.5-pro", ""),
        "",
        "expired persisted signature returned"
    );

    // FamilyMismatchStillRefuses
    let (call, session, sig) = (
        "call_family_g26",
        "sess_family_g26",
        "CLAUDE_SIGNATURE_ONLY",
    );
    store.set_persistence(None);
    restart(&store);
    store.store(call, sig, session, "claude-opus-4-6-thinking", "");
    restart(&store);
    assert_eq!(
        store.get(call, session, "gemini-2.5-flash", ""),
        "",
        "cross-family persisted signature leaked"
    );
    assert_eq!(
        store.get(call, session, "claude-sonnet-4-6", ""),
        sig,
        "same-family persisted signature lost"
    );
}

// go: internal/translator/thought_signature_verify_gaps_test.go::TestThoughtSignatureStore_HydrateFailureKeepsPruning
#[test]
fn hydrate_failure_keeps_pruning() {
    let (_dir, repo) = open_repo();
    let persister = TestPersister::with(&repo, |p| p.fail_load = true);
    let store = SignatureStore::new();
    let _detach = Detach(&store, None);
    store.set_persistence(Some(persister));
    assert!(
        store.persistence_attached(),
        "pruner and persistence must stay attached after a failed hydrate"
    );

    store.store(
        "call_after_failed_hydrate",
        "SIG_LATE",
        "sess",
        "gemini-2.5-flash",
        "",
    );
    store.drain_signature_writes();
    let found = repo
        .get_thought_signature("call_after_failed_hydrate")
        .expect("read back");
    assert!(
        found.is_some(),
        "a write after a failed hydrate never reached the database"
    );
}

// go: internal/translator/thought_signature_verify_gaps_test.go::TestThoughtSignatureStore_DiskTTLOutlivesMemory
#[test]
fn disk_ttl_outlives_memory() {
    let (_dir, repo) = open_repo();
    let store = SignatureStore::new();
    let _detach = Detach(&store, None);
    store.set_persistence(Some(TestPersister::new(&repo)));
    store.store("call_disk_ttl", "SIG_TTL", "sess", "gemini-2.5-flash", "");
    store.drain_signature_writes();

    let row = repo
        .get_thought_signature("call_disk_ttl")
        .expect("read back")
        .expect("row persisted");
    let remaining = row.expires_at - Utc::now();
    let memory = chrono::Duration::from_std(MEMORY_TTL).unwrap();
    let disk = chrono::Duration::from_std(PERSISTENT_TTL).unwrap();
    assert!(
        remaining > memory,
        "disk row expires in {remaining}, no longer than the memory TTL"
    );
    assert!(
        remaining <= disk + chrono::Duration::minutes(1),
        "disk row outlives the persistent TTL"
    );
}

// go: internal/translator/thought_signature_verify_gaps_test.go::TestRepo_TrimThoughtSignaturesKeepsNewest
#[test]
fn trim_keeps_newest() {
    let (_dir, repo) = open_repo();
    // updatedAt is second-resolution: write each row a distinct second apart.
    let base = Utc::now() - chrono::Duration::seconds(10);
    for (i, key) in ["old1", "old2", "new1", "new2", "new3"]
        .into_iter()
        .enumerate()
    {
        insert_raw(
            &repo,
            key,
            base + chrono::Duration::hours(2),
            base + chrono::Duration::seconds(i as i64),
        );
    }
    repo.trim_thought_signatures(3).expect("trim");
    let remaining = repo.load_thought_signatures(100).expect("load after trim");
    assert_eq!(remaining.len(), 3, "the ceiling must keep 3 rows");
    for row in remaining {
        assert!(
            ["new1", "new2", "new3"].contains(&row.key.as_str()),
            "trim kept {} and dropped a newer row",
            row.key
        );
    }
}
