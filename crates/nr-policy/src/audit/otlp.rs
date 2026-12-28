//! OTLP/HTTP JSON log export of committed audit rows.
//!
//! Hand-rolled instead of pulling the OpenTelemetry SDK: the surface is one POST
//! of a documented JSON shape (`/v1/logs`), and the exporter has to be driven by
//! the audit recorder's commit point, not by a tracing pipeline.

use super::Entry;
use super::recorder::Exporter;
use chrono::{DateTime, Utc};
use parking_lot::{Condvar, Mutex};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const SCOPE_NAME: &str = "busbar/proxy/internal/audit";
/// Prefix of every exported `event.name`.
pub const EVENT_NAME_PREFIX: &str = "busbar.audit.";
const DEFAULT_SERVICE_NAME: &str = "busbar";

/// Called to wait out a retry backoff; `false` aborts the retry (shutdown).
pub type SleepFn = Arc<dyn Fn(Duration) -> bool + Send + Sync>;

/// Exporter settings; zero values take the defaults.
#[derive(Clone, Default)]
pub struct OtlpConfig {
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub gzip: bool,
    pub timeout: Duration,
    pub batch_size: usize,
    pub flush_interval: Duration,
    pub max_retries: u32,
    pub queue_size: usize,
    /// Resource attributes, notably `service.name`.
    pub resource: BTreeMap<String, String>,
    pub scope: String,
    pub scope_version: String,
    /// Replaces the real backoff wait; tests only.
    pub sleep: Option<SleepFn>,
}

/// Build the exporter config from the standard `OTEL_EXPORTER_OTLP_*` env vars.
/// `Ok(None)` means no endpoint is configured; `Err` means one is configured but
/// cannot work (gRPC-only, malformed URL) and must be reported, not silently used.
pub fn resolve_otlp_config(
    version: &str,
    instance_id: &str,
    getenv: &dyn Fn(&str) -> String,
) -> Result<Option<OtlpConfig>, String> {
    let mut endpoint = getenv("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT");
    if endpoint.is_empty() {
        let base = getenv("OTEL_EXPORTER_OTLP_ENDPOINT");
        if !base.is_empty() {
            endpoint = logs_url(&base);
        }
    }
    if endpoint.is_empty() {
        return Ok(None);
    }
    let logs_protocol = getenv("OTEL_EXPORTER_OTLP_LOGS_PROTOCOL");
    if logs_protocol == "grpc"
        || (logs_protocol.is_empty() && getenv("OTEL_EXPORTER_OTLP_PROTOCOL") == "grpc")
    {
        return Err("audit: OTLP export supports http/json and http/protobuf endpoints only; \
            OTEL_EXPORTER_OTLP_PROTOCOL=grpc is set — set OTEL_EXPORTER_OTLP_LOGS_ENDPOINT to the collector's HTTP port (4318)"
            .to_owned());
    }
    match url::Url::parse(&endpoint) {
        Ok(u) if matches!(u.scheme(), "http" | "https") && u.host().is_some() => {}
        _ => return Err(format!("audit: invalid OTLP endpoint {endpoint:?}")),
    }
    let mut headers = parse_kv(&getenv("OTEL_EXPORTER_OTLP_HEADERS"));
    headers.extend(parse_kv(&getenv("OTEL_EXPORTER_OTLP_LOGS_HEADERS")));
    let mut resource = parse_kv(&getenv("OTEL_RESOURCE_ATTRIBUTES"));
    let service = getenv("OTEL_SERVICE_NAME");
    if !service.is_empty() {
        resource.insert("service.name".into(), service);
    } else if resource.get("service.name").is_none_or(String::is_empty) {
        resource.insert("service.name".into(), DEFAULT_SERVICE_NAME.into());
    }
    if !version.is_empty() && resource.get("service.version").is_none_or(String::is_empty) {
        resource.insert("service.version".into(), version.into());
    }
    if !instance_id.is_empty()
        && resource
            .get("service.instance.id")
            .is_none_or(String::is_empty)
    {
        resource.insert("service.instance.id".into(), instance_id.into());
    }
    Ok(Some(OtlpConfig {
        url: endpoint,
        headers,
        gzip: true,
        timeout: Duration::from_secs(10),
        batch_size: 256,
        flush_interval: Duration::from_secs(2),
        max_retries: 3,
        queue_size: 8192,
        resource,
        scope: SCOPE_NAME.into(),
        scope_version: version.into(),
        sleep: None,
    }))
}

/// The collector's per-signal URL for a base endpoint.
fn logs_url(base: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    if base.ends_with("/v1/logs") {
        base.to_owned()
    } else {
        format!("{base}/v1/logs")
    }
}

fn parse_kv(s: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for pair in s.split(',') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        let k = k.trim();
        if k.is_empty() {
            continue;
        }
        let v = v.trim();
        out.insert(
            k.to_owned(),
            query_unescape(v)
                .unwrap_or_else(|| v.to_owned())
                .trim()
                .to_owned(),
        );
    }
    out
}

/// Go's `url.QueryUnescape`: `+` is a space, `%XX` is a byte; malformed input is `None`.
fn query_unescape(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hex = s.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// Exporter counters for the dashboard.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ExporterStats {
    pub endpoint: String,
    pub queued: usize,
    pub exported: i64,
    pub failed: i64,
    pub dropped: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_ok: Option<String>,
}

struct Queue {
    entries: VecDeque<Entry>,
    stop: bool,
}

struct Inner {
    cfg: OtlpConfig,
    resource: Value,
    scope: Value,
    queue: Mutex<Queue>,
    wake: Condvar,
    client: reqwest::Client,
    exported: AtomicI64,
    failed: AtomicI64,
    dropped: AtomicI64,
    last: Mutex<(String, Option<DateTime<Utc>>)>,
}

/// Ships committed audit rows to an OTLP/HTTP collector. Enqueue never blocks:
/// a full queue drops and counts. A transient failure (429/502/503/504,
/// transport error) is retried with jittered exponential backoff, honouring
/// `Retry-After`; anything else is dropped after one attempt.
pub struct OtlpExporter {
    inner: Arc<Inner>,
    done: Mutex<Option<mpsc::Receiver<()>>>,
}

impl OtlpExporter {
    pub fn new(mut cfg: OtlpConfig) -> Self {
        if cfg.batch_size == 0 {
            cfg.batch_size = 256;
        }
        if cfg.flush_interval.is_zero() {
            cfg.flush_interval = Duration::from_secs(2);
        }
        if cfg.timeout.is_zero() {
            cfg.timeout = Duration::from_secs(10);
        }
        if cfg.queue_size == 0 {
            cfg.queue_size = 8192;
        }
        if cfg.max_retries == 0 {
            cfg.max_retries = 3;
        }
        if cfg.scope.is_empty() {
            cfg.scope = SCOPE_NAME.into();
        }
        let client = reqwest::Client::builder()
            .timeout(cfg.timeout)
            .build()
            .expect("the HTTP client has no fallible settings");
        let mut scope = json!({"name": cfg.scope});
        if !cfg.scope_version.is_empty() {
            scope["version"] = Value::String(cfg.scope_version.clone());
        }
        let inner = Arc::new(Inner {
            resource: json!({"attributes": string_attrs(&cfg.resource)}),
            scope,
            cfg,
            queue: Mutex::new(Queue {
                entries: VecDeque::new(),
                stop: false,
            }),
            wake: Condvar::new(),
            client,
            exported: AtomicI64::new(0),
            failed: AtomicI64::new(0),
            dropped: AtomicI64::new(0),
            last: Mutex::new((String::new(), None)),
        });
        let (tx, rx) = mpsc::channel();
        let worker = inner.clone();
        std::thread::spawn(move || {
            worker.run();
            let _ = tx.send(());
        });
        Self {
            inner,
            done: Mutex::new(Some(rx)),
        }
    }

    pub fn endpoint(&self) -> &str {
        &self.inner.cfg.url
    }
}

impl Exporter for OtlpExporter {
    fn enqueue(&self, entries: &[Entry]) {
        let mut q = self.inner.queue.lock();
        for e in entries {
            if q.entries.len() >= self.inner.cfg.queue_size {
                self.inner.dropped.fetch_add(1, Ordering::Relaxed);
            } else {
                q.entries.push_back(e.clone());
            }
        }
        if q.entries.len() >= self.inner.cfg.batch_size {
            self.inner.wake.notify_one();
        }
    }

    fn stop(&self, deadline: Duration) {
        self.inner.queue.lock().stop = true;
        self.inner.wake.notify_all();
        if let Some(rx) = self.done.lock().take()
            && rx.recv_timeout(deadline).is_err()
        {
            tracing::warn!(scope = %self.inner.cfg.scope, "OTLP exporter drain timed out");
        }
    }

    fn stats(&self) -> Option<ExporterStats> {
        Some(self.inner.stats())
    }
}

impl OtlpExporter {
    pub fn stats(&self) -> ExporterStats {
        self.inner.stats()
    }
}

impl Inner {
    fn stats(&self) -> ExporterStats {
        let last = self.last.lock();
        ExporterStats {
            endpoint: self.cfg.url.clone(),
            queued: self.queue.lock().entries.len(),
            exported: self.exported.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
            last_error: last.0.clone(),
            last_ok: last
                .1
                .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)),
        }
    }

    fn run(&self) {
        // The exporter owns a plain thread, so its requests need a runtime of their own.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("start the audit export runtime");
        let mut next_tick = Instant::now() + self.cfg.flush_interval;
        loop {
            let (batch, stopping) = {
                let mut q = self.queue.lock();
                while !q.stop && q.entries.len() < self.cfg.batch_size && Instant::now() < next_tick
                {
                    self.wake.wait_until(&mut q, next_tick);
                }
                if Instant::now() >= next_tick {
                    next_tick = Instant::now() + self.cfg.flush_interval;
                }
                let n = if q.stop {
                    q.entries.len()
                } else {
                    q.entries.len().min(self.cfg.batch_size)
                };
                (q.entries.drain(..n).collect::<Vec<_>>(), q.stop)
            };
            for chunk in batch.chunks(self.cfg.batch_size) {
                self.export(&runtime, chunk, stopping);
            }
            if stopping {
                return;
            }
        }
    }

    /// Ship one batch, retrying transient failures. `cancelled` is set while
    /// shutting down: one attempt, no waiting.
    fn export(&self, runtime: &tokio::runtime::Runtime, batch: &[Entry], cancelled: bool) {
        let body = self.encode(batch);
        let mut backoff = Duration::from_millis(500);
        let mut attempt = 0;
        loop {
            match runtime.block_on(self.post(&body)) {
                Ok(()) => {
                    self.exported
                        .fetch_add(batch.len() as i64, Ordering::Relaxed);
                    *self.last.lock() = (String::new(), Some(Utc::now()));
                    return;
                }
                Err(e) => {
                    if e.permanent || attempt >= self.cfg.max_retries || cancelled {
                        self.fail(batch.len(), &e.message);
                        return;
                    }
                    let jitter = rand::random::<u64>() % (backoff.as_millis() as u64 / 2 + 1);
                    let wait = if e.retry_after > Duration::ZERO {
                        e.retry_after.min(Duration::from_secs(60))
                    } else {
                        backoff + Duration::from_millis(jitter)
                    };
                    if !self.sleep(wait) {
                        self.fail(batch.len(), &e.message);
                        return;
                    }
                    backoff = (backoff * 2).min(Duration::from_secs(8));
                    attempt += 1;
                }
            }
        }
    }

    fn sleep(&self, d: Duration) -> bool {
        if let Some(s) = &self.cfg.sleep {
            return s(d);
        }
        let deadline = Instant::now() + d;
        let mut q = self.queue.lock();
        while !q.stop && Instant::now() < deadline {
            self.wake.wait_until(&mut q, deadline);
        }
        !q.stop
    }

    fn fail(&self, n: usize, msg: &str) {
        self.failed.fetch_add(n as i64, Ordering::Relaxed);
        self.last.lock().0 = msg.to_owned();
        tracing::warn!(scope = %self.cfg.scope, records = n, err = msg, "OTLP export failed");
    }

    async fn post(&self, body: &[u8]) -> Result<(), PostError> {
        let payload = if self.cfg.gzip {
            let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            let _ = z.write_all(body);
            z.finish().unwrap_or_default()
        } else {
            body.to_vec()
        };
        let mut req = self
            .client
            .post(&self.cfg.url)
            .header("Content-Type", "application/json");
        if self.cfg.gzip {
            req = req.header("Content-Encoding", "gzip");
        }
        for (k, v) in &self.cfg.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req
            .body(payload)
            .send()
            .await
            // The dashboard shows this text, and the address may carry credentials.
            .map_err(|e| PostError::transient(e.without_url().to_string(), Duration::ZERO))?;
        let status = resp.status();
        match status.as_u16() {
            200..=299 => Ok(()),
            429 | 502 | 503 | 504 => {
                let after = resp
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .map(parse_retry_after)
                    .unwrap_or_default();
                Err(PostError::transient(
                    format!("collector returned {}", status_line(status)),
                    after,
                ))
            }
            _ => Err(PostError {
                message: format!("collector returned {}", status_line(status)),
                retry_after: Duration::ZERO,
                permanent: true,
            }),
        }
    }

    fn encode(&self, batch: &[Entry]) -> Vec<u8> {
        let observed = Utc::now()
            .timestamp_nanos_opt()
            .unwrap_or_default()
            .to_string();
        let records: Vec<Value> = batch.iter().map(|e| log_record(e, &observed)).collect();
        let data = json!({"resourceLogs": [{
            "resource": self.resource,
            "scopeLogs": [{"scope": self.scope, "logRecords": records}],
        }]});
        serde_json::to_vec(&data).unwrap_or_default()
    }
}

struct PostError {
    message: String,
    retry_after: Duration,
    permanent: bool,
}

impl PostError {
    fn transient(message: String, retry_after: Duration) -> Self {
        Self {
            message,
            retry_after,
            permanent: false,
        }
    }
}

fn status_line(s: reqwest::StatusCode) -> String {
    format!("{} {}", s.as_u16(), s.canonical_reason().unwrap_or(""))
        .trim_end()
        .to_owned()
}

fn parse_retry_after(v: &str) -> Duration {
    let v = v.trim();
    if let Ok(secs) = v.parse::<u64>()
        && secs > 0
    {
        return Duration::from_secs(secs);
    }
    if let Ok(t) = DateTime::parse_from_rfc2822(v)
        && let Ok(d) = (t.with_timezone(&Utc) - Utc::now()).to_std()
    {
        return d;
    }
    Duration::ZERO
}

fn str_val(s: &str) -> Value {
    json!({"stringValue": s})
}

fn int_val(n: i64) -> Value {
    json!({"intValue": n.to_string()})
}

fn string_attrs(m: &BTreeMap<String, String>) -> Vec<Value> {
    m.iter()
        .map(|(k, v)| json!({"key": k, "value": str_val(v)}))
        .collect()
}

fn severity_number(text: &str) -> i64 {
    match text {
        super::SEVERITY_WARN => 13,
        super::SEVERITY_ERROR => 17,
        _ => 9,
    }
}

fn valid_hex_id(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit()) && s.bytes().any(|b| b != b'0')
}

fn log_record(en: &Entry, observed: &str) -> Value {
    let ev = &en.event;
    let event_name = format!("{EVENT_NAME_PREFIX}{}", ev.action);
    let mut attrs: Vec<Value> = Vec::with_capacity(20);
    let mut add = |k: &str, v: &str| {
        if !v.is_empty() {
            attrs.push(json!({"key": k, "value": str_val(v)}));
        }
    };
    add("event.name", &event_name);
    add("log.record.uid", &en.id);
    add("busbar.audit.action", &ev.action);
    add("busbar.audit.outcome", &ev.outcome);
    add("busbar.tenant.id", &en.tenant_id);
    add("user.id", &ev.actor);
    add("busbar.audit.actor.type", &ev.actor_type);
    add("busbar.audit.resource.type", &ev.resource_type);
    add("busbar.audit.resource.id", &ev.target);
    add("client.address", &ev.client_ip);
    add("user_agent.original", &ev.user_agent);
    add("http.request.method", &ev.http_method);
    add("http.route", &ev.http_route);
    if ev.status_code > 0 {
        attrs.push(json!({"key": "http.response.status_code", "value": int_val(i64::from(ev.status_code))}));
    }
    let mut add = |k: &str, v: &str| {
        if !v.is_empty() {
            attrs.push(json!({"key": k, "value": str_val(v)}));
        }
    };
    add("busbar.request.id", &ev.request_id);
    add("busbar.audit.chain.id", &en.chain_id);
    if en.chain_seq > 0 {
        attrs.push(json!({"key": "busbar.audit.chain.seq", "value": int_val(en.chain_seq)}));
    }
    let mut add = |k: &str, v: &str| {
        if !v.is_empty() {
            attrs.push(json!({"key": k, "value": str_val(v)}));
        }
    };
    add("busbar.audit.hash", &en.hash);
    // Details are a string map; anything else is not exported.
    if let Value::Object(details) = &ev.detail
        && details.values().all(Value::is_string)
    {
        for (k, v) in details {
            attrs.push(json!({
                "key": format!("busbar.audit.detail.{k}"),
                "value": str_val(v.as_str().unwrap_or_default()),
            }));
        }
    }
    let nanos = DateTime::parse_from_rfc3339(&en.created_at)
        .ok()
        .and_then(|t| t.timestamp_nanos_opt())
        .unwrap_or_default();
    let mut rec = Map::new();
    rec.insert("timeUnixNano".into(), Value::String(nanos.to_string()));
    rec.insert(
        "observedTimeUnixNano".into(),
        Value::String(observed.to_owned()),
    );
    rec.insert(
        "severityNumber".into(),
        json!(severity_number(&en.severity)),
    );
    rec.insert("severityText".into(), Value::String(en.severity.clone()));
    rec.insert("eventName".into(), Value::String(event_name));
    rec.insert("body".into(), str_val(&summary(en)));
    rec.insert("attributes".into(), Value::Array(attrs));
    if valid_hex_id(&ev.trace_id, 32) {
        rec.insert("traceId".into(), Value::String(ev.trace_id.clone()));
        if valid_hex_id(&ev.span_id, 16) {
            rec.insert("spanId".into(), Value::String(ev.span_id.clone()));
        }
    }
    Value::Object(rec)
}

/// One-line human summary used as the log body.
fn summary(en: &Entry) -> String {
    let ev = &en.event;
    let mut b = String::new();
    if !ev.actor_type.is_empty() {
        b.push_str(&ev.actor_type);
        b.push(' ');
    }
    if !ev.actor.is_empty() {
        b.push_str(&ev.actor);
        b.push(' ');
    }
    b.push_str(&ev.action);
    if !ev.target.is_empty() {
        b.push(' ');
        b.push_str(&ev.target);
    }
    b.push_str(" -> ");
    b.push_str(&ev.outcome);
    b
}
