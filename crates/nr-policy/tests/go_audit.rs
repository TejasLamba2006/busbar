use chrono::{Duration as Cd, Utc};
use nr_policy::audit::{
    ACTOR_DASHBOARD, ChainReader, Config, Entry, EntryStore, Exporter, NewEvent, OUTCOME_SUCCESS,
    OtlpConfig, OtlpExporter, Recorder, RetentionStore, SCOPE_NAME, Sweeper, derive_key,
    resolve_otlp_config, verify,
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// In-memory entry store, retention store and chain reader, so the recorder and
/// `verify` run without SQLite.
#[derive(Default)]
struct FakeStore {
    rows: Mutex<Vec<Entry>>,
    fail: AtomicBool,
}

impl FakeStore {
    fn snapshot(&self) -> Vec<Entry> {
        self.rows.lock().clone()
    }
}

impl EntryStore for FakeStore {
    fn batch_insert(&self, entries: &[Entry]) -> Result<(), String> {
        if self.fail.load(Ordering::SeqCst) {
            return Err("deadline exceeded".into());
        }
        self.rows.lock().extend_from_slice(entries);
        Ok(())
    }
}

impl RetentionStore for FakeStore {
    fn delete_older_than(&self, cutoff: chrono::DateTime<Utc>) -> Result<i64, String> {
        let mut rows = self.rows.lock();
        let before = rows.len();
        rows.retain(|e| {
            chrono::DateTime::parse_from_rfc3339(&e.created_at).map_or(true, |t| t >= cutoff)
        });
        Ok((before - rows.len()) as i64)
    }
}

impl ChainReader for FakeStore {
    fn chain_ids(&self) -> Result<Vec<String>, String> {
        let mut out: Vec<String> = Vec::new();
        for e in self.snapshot() {
            if !e.chain_id.is_empty() && !out.contains(&e.chain_id) {
                out.push(e.chain_id);
            }
        }
        Ok(out)
    }
    fn chain(&self, id: &str, after: i64, limit: usize) -> Result<Vec<Entry>, String> {
        let limit = if limit == 0 { 1000 } else { limit };
        Ok(self
            .snapshot()
            .into_iter()
            .filter(|e| e.chain_id == id && e.chain_seq > after)
            .take(limit)
            .collect())
    }
}

const MASTER: &[u8] = b"0123456789abcdef0123456789abcdef";

fn recorder(store: &Arc<FakeStore>, buffer: usize, flush_size: usize) -> Recorder {
    Recorder::new(
        store.clone(),
        None,
        Config {
            key: derive_key(MASTER),
            buffer_size: buffer,
            flush_size,
            ..Config::default()
        },
    )
}

fn event(action: &str) -> NewEvent {
    NewEvent {
        action: action.into(),
        actor_type: ACTOR_DASHBOARD.into(),
        actor_id: "session:abc".into(),
        outcome: OUTCOME_SUCCESS.into(),
        ..NewEvent::default()
    }
}

/// Records n events and forces a flush so they are in the store.
fn write_some(r: &Recorder, n: usize) {
    for _ in 0..n {
        r.record(event("keys.create"));
    }
    r.flush(Duration::from_secs(2));
}

// go: internal/audit/audit_test.go::TestRecorderChainVerifiesClean
#[test]
fn recorder_chain_verifies_clean() {
    let store = Arc::new(FakeStore::default());
    let r = recorder(&store, 0, 1);
    write_some(&r, 5);
    let rep = verify(&*store, r.key()).unwrap();
    assert!(rep.ok, "clean chain did not verify: {:?}", rep.breaks);
    assert_eq!(rep.entries, 5);
    assert_eq!(rep.chains, 1);
    r.stop(Duration::from_secs(1));
}

// go: internal/audit/audit_test.go::TestRecorderHashChainDetectsTampering
#[test]
fn recorder_hash_chain_detects_tampering() {
    let store = Arc::new(FakeStore::default());
    let r = recorder(&store, 0, 1);
    write_some(&r, 5);
    // Edit a stored row in place: the hash no longer matches its fields.
    store.rows.lock()[2].event.action = "keys.delete".into();
    let rep = verify(&*store, r.key()).unwrap();
    assert!(!rep.ok, "tampered chain verified clean");
    assert!(
        rep.breaks
            .iter()
            .any(|b| b.reason.contains("hash mismatch")),
        "{:?}",
        rep.breaks
    );
    r.stop(Duration::from_secs(1));
}

// go: internal/audit/audit_test.go::TestRecorderChainDetectsSequenceGap
#[test]
fn recorder_chain_detects_sequence_gap() {
    let store = Arc::new(FakeStore::default());
    let r = recorder(&store, 0, 1);
    write_some(&r, 5);
    // Delete a middle row, as a rogue retention sweep or editor might.
    store.rows.lock().remove(2);
    let rep = verify(&*store, r.key()).unwrap();
    assert!(!rep.ok, "gap chain verified clean");
    assert!(
        rep.breaks.iter().any(|b| b.reason.contains("sequence gap")),
        "{:?}",
        rep.breaks
    );
    r.stop(Duration::from_secs(1));
}

// go: internal/audit/audit_test.go::TestRecordNeverBlocksWhenQueueFull
#[test]
fn record_never_blocks_when_queue_full() {
    let store = Arc::new(FakeStore::default());
    // The writer only flushes at flush_size, which is never reached: filling past
    // the buffer must drop, not block.
    let r = recorder(&store, 2, 1000);
    let start = Instant::now();
    for _ in 0..50 {
        r.record(event("keys.create"));
    }
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "record blocked on a full queue"
    );
    assert!(
        r.stats().dropped > 0,
        "expected dropped events when the queue overflowed"
    );
    r.stop(Duration::from_secs(1));
}

// go: internal/audit/audit_test.go::TestFailedBatchDoesNotAdvanceChain
#[test]
fn failed_batch_does_not_advance_chain() {
    let store = Arc::new(FakeStore::default());
    let r = recorder(&store, 0, 1);
    write_some(&r, 1);
    assert_eq!(store.snapshot().len(), 1);
    store.fail.store(true, Ordering::SeqCst);
    r.record(event("keys.create"));
    r.flush(Duration::from_secs(2));
    assert_eq!(store.snapshot().len(), 1, "failed batch must not write");
    assert!(r.stats().failed > 0, "the failed batch was not counted");
    // Recovery: the next batch continues from the last committed row, so a clean
    // verify passes across the gap.
    store.fail.store(false, Ordering::SeqCst);
    write_some(&r, 1);
    let rep = verify(&*store, r.key()).unwrap();
    assert!(
        rep.ok,
        "chain broke across a failed batch: {:?}",
        rep.breaks
    );
    r.stop(Duration::from_secs(1));
}

// go: internal/audit/audit_test.go::TestRetentionSweepDeletesOldRows
#[test]
fn retention_sweep_deletes_old_rows() {
    let store = Arc::new(FakeStore::default());
    let r = recorder(&store, 0, 1);
    write_some(&r, 2);
    // Age the rows past a 1-hour retention.
    for e in store.rows.lock().iter_mut() {
        let t = chrono::DateTime::parse_from_rfc3339(&e.created_at).unwrap() - Cd::hours(2);
        e.created_at = t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    }
    let s = Sweeper::new(store.clone(), Duration::from_secs(3600)).unwrap();
    s.sweep();
    assert_eq!(store.snapshot().len(), 0, "sweep left rows behind");
    assert!(Sweeper::new(store.clone(), Duration::ZERO).is_none());
    r.stop(Duration::from_secs(1));
}

// ---------- otlp_test.go ----------

fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> String {
    let m: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect();
    move |k| m.get(k).cloned().unwrap_or_default()
}

// go: internal/audit/otlp_test.go::TestResolveOTLPConfig
#[test]
fn resolve_otlp_config_cases() {
    assert!(
        resolve_otlp_config("1.0", "ins_1", &env(&[]))
            .unwrap()
            .is_none()
    );

    let base = [
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://collector:4318/"),
        ("OTEL_EXPORTER_OTLP_HEADERS", "x-api-key=abc%3D,tenant=acme"),
        (
            "OTEL_RESOURCE_ATTRIBUTES",
            "deployment.environment=prod,service.name=fromenv",
        ),
    ];
    let cfg = resolve_otlp_config("1.0", "ins_1", &env(&base))
        .unwrap()
        .unwrap();
    assert_eq!(cfg.url, "http://collector:4318/v1/logs");
    assert_eq!(cfg.headers["x-api-key"], "abc=", "url-decoded");
    assert_eq!(cfg.resource["service.name"], "fromenv");
    assert_eq!(cfg.resource["deployment.environment"], "prod");
    assert_eq!(cfg.resource["service.instance.id"], "ins_1");
    assert_eq!(cfg.resource["service.version"], "1.0");

    // The signal-specific endpoint is used as-is, per the OTel spec.
    let mut with_logs = base.to_vec();
    with_logs.push((
        "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
        "https://logs.example.com/custom/path",
    ));
    let cfg = resolve_otlp_config("", "", &env(&with_logs))
        .unwrap()
        .unwrap();
    assert_eq!(cfg.url, "https://logs.example.com/custom/path");

    // A gRPC-only protocol cannot work and must be reported, not silently used.
    let mut grpc = with_logs.clone();
    grpc.push(("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc"));
    assert!(resolve_otlp_config("", "", &env(&grpc)).is_err());

    // OTEL_SERVICE_NAME wins.
    let mut named = with_logs.clone();
    named.push(("OTEL_SERVICE_NAME", "kr-prod"));
    let cfg = resolve_otlp_config("", "", &env(&named)).unwrap().unwrap();
    assert_eq!(cfg.resource["service.name"], "kr-prod");
}

struct Req {
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

/// One-thread collector answering with `respond(call_index) -> (status, extra header)`.
fn collector(
    respond: impl Fn(usize) -> (u16, Option<(&'static str, &'static str)>) + Send + 'static,
) -> (String, Arc<Mutex<Vec<Req>>>, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<Req>>> = Arc::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let (s, c) = (seen.clone(), calls.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
            let mut headers = HashMap::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = line.trim().split_once(':') {
                    headers.insert(k.trim().to_lowercase(), v.trim().to_owned());
                }
            }
            let len: usize = headers
                .get("content-length")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let mut body = vec![0; len];
            let _ = reader.read_exact(&mut body);
            let n = c.fetch_add(1, Ordering::SeqCst);
            s.lock().push(Req {
                path,
                headers,
                body,
            });
            let (status, extra) = respond(n);
            let extra = extra
                .map(|(k, v)| format!("{k}: {v}\r\n"))
                .unwrap_or_default();
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
    });
    (url, seen, calls)
}

fn wait_for(timeout: Duration, pred: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    pred()
}

fn exported_entry() -> Entry {
    let mut e = Entry {
        id: "au_1".into(),
        tenant_id: "default".into(),
        severity: "INFO".into(),
        created_at: "2023-11-14T22:13:20.000123Z".into(),
        chain_id: "ins_1".into(),
        chain_seq: 7,
        hash: "h".into(),
        ..Entry::default()
    };
    e.event.actor = "session:ab".into();
    e.event.actor_type = ACTOR_DASHBOARD.into();
    e.event.action = "keys.delete".into();
    e.event.target = "key_9".into();
    e.event.resource_type = "keys".into();
    e.event.outcome = OUTCOME_SUCCESS.into();
    e.event.client_ip = "10.0.0.1".into();
    e.event.http_method = "DELETE".into();
    e.event.http_route = "/api/keys/{id}".into();
    e.event.status_code = 200;
    e.event.trace_id = "4bf92f3577b34da6a3ce929d0e0e4736".into();
    e.event.span_id = "00f067aa0ba902b7".into();
    e.event.detail = serde_json::json!({"fields": "name"});
    e
}

// go: internal/audit/otlp_test.go::TestOTLPExporterSendsSpecShapedJSON
#[test]
fn otlp_exporter_sends_spec_shaped_json() {
    // First call fails transiently to exercise the retry.
    let (url, seen, _) = collector(|n| {
        if n == 0 {
            (503, Some(("Retry-After", "1")))
        } else {
            (200, None)
        }
    });
    let slept: Arc<Mutex<Vec<Duration>>> = Arc::default();
    let s = slept.clone();
    let exp = OtlpExporter::new(OtlpConfig {
        url: format!("{url}/v1/logs"),
        gzip: true,
        max_retries: 2,
        flush_interval: Duration::from_millis(10),
        headers: [("Authorization".to_owned(), "Bearer t".to_owned())].into(),
        resource: [("service.name".to_owned(), "kr".to_owned())].into(),
        sleep: Some(Arc::new(move |d| {
            s.lock().push(d);
            true
        })),
        ..OtlpConfig::default()
    });
    exp.enqueue(&[exported_entry()]);
    assert!(
        wait_for(Duration::from_secs(5), || exp.stats().exported == 1),
        "exported = {}",
        exp.stats().exported
    );
    exp.stop(Duration::from_secs(1));

    assert_eq!(
        *slept.lock(),
        [Duration::from_secs(1)],
        "Retry-After honoured"
    );
    let seen = seen.lock();
    let req = &seen[1];
    assert_eq!(req.path, "/v1/logs");
    assert_eq!(req.headers["content-type"], "application/json");
    assert_eq!(req.headers["content-encoding"], "gzip");
    assert_eq!(req.headers["authorization"], "Bearer t");
    let mut json = String::new();
    flate2::read::GzDecoder::new(&req.body[..])
        .read_to_string(&mut json)
        .unwrap();
    let body: serde_json::Value = serde_json::from_str(&json).unwrap();
    let rl = &body["resourceLogs"][0];
    assert_eq!(rl["resource"]["attributes"][0]["key"], "service.name");
    let sl = &rl["scopeLogs"][0];
    assert_eq!(sl["scope"]["name"], SCOPE_NAME);
    let lr = &sl["logRecords"][0];
    assert_eq!(lr["timeUnixNano"], "1700000000000123000", "decimal string");
    assert_eq!(lr["severityNumber"], 9);
    assert_eq!(lr["eventName"], "keirouter.audit.keys.delete");
    assert_eq!(lr["traceId"], "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_eq!(lr["spanId"], "00f067aa0ba902b7");
    assert_eq!(
        lr["body"]["stringValue"],
        "dashboard session:ab keys.delete key_9 -> success"
    );
    let attrs: HashMap<&str, &serde_json::Value> = lr["attributes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| (a["key"].as_str().unwrap(), &a["value"]))
        .collect();
    for (k, want) in [
        ("user.id", "session:ab"),
        ("client.address", "10.0.0.1"),
        ("http.route", "/api/keys/{id}"),
        ("http.response.status_code", "200"),
        ("keirouter.audit.chain.seq", "7"),
        ("keirouter.audit.detail.fields", "name"),
    ] {
        let v = attrs
            .get(k)
            .unwrap_or_else(|| panic!("attribute {k} missing"));
        let got = v["stringValue"]
            .as_str()
            .or_else(|| v["intValue"].as_str())
            .unwrap_or_default();
        assert_eq!(got, want, "attribute {k}");
    }
}

// go: internal/audit/otlp_test.go::TestOTLPExporterDropsOnPermanentError
#[test]
fn otlp_exporter_drops_on_permanent_error() {
    let (url, _, calls) = collector(|_| (400, None));
    let exp = OtlpExporter::new(OtlpConfig {
        url,
        max_retries: 5,
        flush_interval: Duration::from_millis(5),
        ..OtlpConfig::default()
    });
    let mut e = exported_entry();
    e.event.action = "x".into();
    exp.enqueue(&[e]);
    assert!(
        wait_for(Duration::from_secs(5), || exp.stats().failed == 1),
        "failed = {}",
        exp.stats().failed
    );
    exp.stop(Duration::from_secs(1));
    assert_eq!(calls.load(Ordering::SeqCst), 1, "4xx is not retried");
    assert!(
        !exp.stats().last_error.is_empty(),
        "last_error empty after a permanent failure"
    );
}

// go: internal/audit/otlp_test.go::TestRecorderExportsOnlyCommittedRows
#[test]
fn recorder_exports_only_committed_rows() {
    let (url, seen, _) = collector(|_| (200, None));
    let store = Arc::new(FakeStore::default());
    let exp = Arc::new(OtlpExporter::new(OtlpConfig {
        url,
        gzip: false,
        flush_interval: Duration::from_millis(5),
        ..OtlpConfig::default()
    }));
    let r = Recorder::new(
        store.clone(),
        Some(exp.clone() as Arc<dyn Exporter>),
        Config {
            flush_size: 1,
            ..Config::default()
        },
    );
    store.fail.store(true, Ordering::SeqCst);
    r.record(NewEvent {
        action: "lost".into(),
        ..NewEvent::default()
    });
    r.flush(Duration::from_secs(2));
    store.fail.store(false, Ordering::SeqCst);
    r.record(NewEvent {
        action: "kept".into(),
        ..NewEvent::default()
    });
    r.flush(Duration::from_secs(2));
    r.stop(Duration::from_secs(2));

    let mut exported = 0;
    for req in seen.lock().iter() {
        let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
        exported += body["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
            .as_array()
            .unwrap()
            .len();
    }
    assert_eq!(exported, 1, "only the committed row");
}
