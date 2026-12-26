//! A fixed-size load profile against one URL (Go `internal/bench`): throughput,
//! latency percentiles and failures. `bench` wraps this.

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

/// One load profile. Workers draw from a shared request budget until it is spent.
#[derive(Clone, Debug, Default)]
pub struct Config {
    pub url: String,
    pub method: String,
    pub body: Option<Vec<u8>>,
    pub headers: Vec<(String, String)>,
    pub concurrency: usize,
    pub requests: usize,
    /// Bounds one request, not the whole run (zero = no bound).
    pub timeout: Duration,
}

#[derive(Clone, Debug, Default)]
pub struct BenchResult {
    pub total: usize,
    pub success: usize,
    pub failed: usize,
    pub duration: Duration,
    pub rps: f64,
    pub min: Duration,
    pub avg: Duration,
    pub p50: Duration,
    pub p95: Duration,
    pub p99: Duration,
    pub max: Duration,
    /// HTTP status counts; a transport error records 0.
    pub statuses: BTreeMap<u16, usize>,
}

/// Executes the profile and returns once every request finished.
pub async fn run(cfg: &Config) -> Result<BenchResult, String> {
    if cfg.url.is_empty() {
        return Err("bench: target URL is empty".into());
    }
    let concurrency = cfg.concurrency.max(1);
    let requests = cfg.requests.max(1);
    let method = if cfg.method.is_empty() {
        "GET"
    } else {
        cfg.method.as_str()
    };
    let method =
        reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| format!("bench: {e}"))?;
    let mut builder = reqwest::Client::builder().pool_max_idle_per_host(concurrency);
    if !cfg.timeout.is_zero() {
        builder = builder.timeout(cfg.timeout);
    }
    let client = builder.build().map_err(|e| format!("bench: {e}"))?;
    let next = Arc::new(AtomicUsize::new(0));
    let cfg = Arc::new(cfg.clone());
    let started = Instant::now();
    let mut workers = tokio::task::JoinSet::new();
    for _ in 0..concurrency {
        let (client, next, cfg, method) =
            (client.clone(), next.clone(), cfg.clone(), method.clone());
        workers.spawn(async move {
            let mut samples: Vec<(u16, Option<Duration>)> = Vec::new();
            while next.fetch_add(1, Ordering::Relaxed) < requests {
                samples.push(one(&client, &method, &cfg).await);
            }
            samples
        });
    }
    let mut latencies: Vec<Duration> = Vec::new();
    let mut statuses = BTreeMap::new();
    let mut done = 0;
    while let Some(joined) = workers.join_next().await {
        for (status, latency) in joined.map_err(|e| format!("bench: {e}"))? {
            done += 1;
            *statuses.entry(status).or_insert(0) += 1;
            // Only a completed, non-error response enters the percentiles.
            if let Some(l) = latency {
                latencies.push(l);
            }
        }
    }
    let elapsed = started.elapsed();
    latencies.sort();
    let mut res = BenchResult {
        total: done,
        failed: done - latencies.len(),
        success: latencies.len(),
        duration: elapsed,
        statuses,
        ..Default::default()
    };
    if !elapsed.is_zero() {
        res.rps = done as f64 / elapsed.as_secs_f64();
    }
    if let (Some(first), Some(last)) = (latencies.first(), latencies.last()) {
        let n = latencies.len();
        res.min = *first;
        res.max = *last;
        res.avg = latencies.iter().sum::<Duration>() / n as u32;
        res.p50 = latencies[n * 50 / 100];
        res.p95 = latencies[n * 95 / 100];
        res.p99 = latencies[n * 99 / 100];
    }
    Ok(res)
}

/// One request: its status (0 on a transport error) and, for a completed
/// response below 400, its latency.
async fn one(
    client: &reqwest::Client,
    method: &reqwest::Method,
    cfg: &Config,
) -> (u16, Option<Duration>) {
    let mut request = client.request(method.clone(), &cfg.url);
    for (k, v) in &cfg.headers {
        request = request.header(k, v);
    }
    if let Some(body) = &cfg.body {
        request = request.body(body.clone());
    }
    let started = Instant::now();
    let Ok(response) = request.send().await else {
        return (0, None);
    };
    let status = response.status().as_u16();
    // Drain fully so the connection returns to the pool reusable.
    let _ = response.bytes().await;
    ((status), (status < 400).then(|| started.elapsed()))
}

fn round(d: Duration, unit: Duration) -> Duration {
    let u = unit.as_nanos().max(1);
    Duration::from_nanos((((d.as_nanos() + u / 2) / u) * u) as u64)
}

/// Go `time.Duration.String` for the magnitudes a report shows.
fn go_duration(d: Duration) -> String {
    let ns = d.as_nanos();
    if ns == 0 {
        "0s".into()
    } else if ns < 1_000 {
        format!("{ns}ns")
    } else if ns < 1_000_000 {
        trim_float(ns as f64 / 1_000.0, "µs")
    } else if ns < 1_000_000_000 {
        trim_float(ns as f64 / 1_000_000.0, "ms")
    } else if ns < 60_000_000_000 {
        trim_float(ns as f64 / 1_000_000_000.0, "s")
    } else {
        let secs = d.as_secs();
        let rem = trim_float(
            (ns - u128::from(secs / 60) * 60_000_000_000) as f64 / 1e9,
            "s",
        );
        format!("{}m{rem}", secs / 60)
    }
}

fn trim_float(v: f64, unit: &str) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    format!("{s}{unit}")
}

/// The ASCII table the CLI prints.
pub fn report(r: &BenchResult) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "  requests:   {} total, {} ok, {} failed\n",
        r.total, r.success, r.failed
    ));
    out.push_str(&format!(
        "  duration:   {}\n",
        go_duration(round(r.duration, Duration::from_millis(1)))
    ));
    out.push_str(&format!("  throughput: {:.1} req/s\n", r.rps));
    if r.success > 0 {
        let us = Duration::from_micros(1);
        out.push_str(&format!(
            "  latency:    min {}  avg {}  p50 {}  p95 {}  p99 {}  max {}\n",
            go_duration(round(r.min, us)),
            go_duration(round(r.avg, us)),
            go_duration(round(r.p50, us)),
            go_duration(round(r.p95, us)),
            go_duration(round(r.p99, us)),
            go_duration(round(r.max, us)),
        ));
    }
    if !r.statuses.is_empty() {
        let parts: Vec<String> = r
            .statuses
            .iter()
            .map(|(code, n)| {
                if *code == 0 {
                    format!("transport-error:{n}")
                } else {
                    format!("{code}:{n}")
                }
            })
            .collect();
        out.push_str(&format!("  statuses:    {}\n", parts.join("  ")));
    }
    out
}
