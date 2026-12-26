//! Closed-loop HTTP load generator: `concurrency` workers share `requests`,
//! each request reads the whole body (streams included) before it counts.
//! Prints one JSON line with throughput and latency percentiles.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use clap::Parser;
use futures::StreamExt;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    url: String,
    #[arg(long, default_value = "POST")]
    method: String,
    #[arg(long)]
    body: Option<String>,
    #[arg(long)]
    api_key: Option<String>,
    #[arg(short, long, default_value_t = 10)]
    concurrency: usize,
    #[arg(short = 'n', long, default_value_t = 1000)]
    requests: usize,
    #[arg(long, default_value_t = 30)]
    timeout: u64,
}

struct Outcome {
    latency: Duration,
    ok: bool,
    bytes: usize,
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(args.concurrency)
        .timeout(Duration::from_secs(args.timeout))
        .build()
        .expect("client");
    let method: reqwest::Method = args.method.parse().expect("method");
    let next = Arc::new(AtomicUsize::new(0));
    let args = Arc::new(args);
    let started = Instant::now();
    let workers = (0..args.concurrency).map(|_| {
        let (client, next, args, method) = (client.clone(), next.clone(), args.clone(), method.clone());
        tokio::spawn(async move {
            let mut out = Vec::new();
            while next.fetch_add(1, Ordering::Relaxed) < args.requests {
                let t = Instant::now();
                let mut req = client.request(method.clone(), &args.url);
                if let Some(key) = &args.api_key {
                    req = req.bearer_auth(key);
                }
                if let Some(body) = &args.body {
                    req = req.header("content-type", "application/json").body(body.clone());
                }
                let (ok, bytes) = match req.send().await {
                    Ok(resp) => {
                        let status = resp.status().is_success();
                        let mut stream = resp.bytes_stream();
                        let (mut n, mut clean) = (0, true);
                        while let Some(chunk) = stream.next().await {
                            match chunk {
                                Ok(c) => n += c.len(),
                                Err(_) => {
                                    clean = false;
                                    break;
                                }
                            }
                        }
                        (status && clean && n > 0, n)
                    }
                    Err(_) => (false, 0),
                };
                out.push(Outcome { latency: t.elapsed(), ok, bytes });
            }
            out
        })
    });
    let mut all: Vec<Outcome> = Vec::with_capacity(args.requests);
    for w in futures::future::join_all(workers).await {
        all.extend(w.expect("worker"));
    }
    let wall = started.elapsed().as_secs_f64();
    let errors = all.iter().filter(|o| !o.ok).count();
    let mut lat: Vec<f64> = all.iter().filter(|o| o.ok).map(|o| o.latency.as_secs_f64() * 1e3).collect();
    lat.sort_by(f64::total_cmp);
    let pct = |p: f64| if lat.is_empty() { 0.0 } else { lat[((lat.len() as f64 - 1.0) * p).round() as usize] };
    let avg = if lat.is_empty() { 0.0 } else { lat.iter().sum::<f64>() / lat.len() as f64 };
    let bytes: usize = all.iter().map(|o| o.bytes).sum();
    println!(
        "{}",
        serde_json::json!({
            "requests": all.len(), "errors": errors, "wall_s": wall,
            "rps": (all.len() - errors) as f64 / wall,
            "avg_ms": avg, "p50_ms": pct(0.5), "p90_ms": pct(0.9), "p99_ms": pct(0.99), "max_ms": pct(1.0),
            "bytes": bytes,
        })
    );
}
