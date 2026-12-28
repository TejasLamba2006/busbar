use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{Router, extract::State, http::HeaderMap, routing::get};

use super::{await_deno_revision, is_deno_terminal_status, poll_deploy_status};
use crate::media::test_support::serve;

#[derive(Clone)]
struct Counter {
    calls: Arc<AtomicUsize>,
    /// Number of "building" answers before the terminal body.
    building: usize,
    terminal: &'static str,
}

async fn status(State(counter): State<Counter>, headers: HeaderMap) -> String {
    assert_eq!(headers["authorization"], "Bearer tok");
    let call = counter.calls.fetch_add(1, Ordering::SeqCst) + 1;
    if call <= counter.building {
        r#"{"status":"building"}"#.into()
    } else {
        counter.terminal.into()
    }
}

async fn upstream(building: usize, terminal: &'static str) -> (String, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let address = serve(Router::new().route("/", get(status)).with_state(Counter {
        calls: calls.clone(),
        building,
        terminal,
    }))
    .await;
    (format!("http://{address}/"), calls)
}

// go: internal/handlers/media/deploy_test.go::TestPollDeployStatus
#[tokio::test]
async fn poll_deploy_status_polls_until_check_passes() {
    let (url, calls) = upstream(2, r#"{"status":"succeeded","url":"x"}"#).await;
    let client = reqwest::Client::new();
    let got = poll_deploy_status(&client, &url, "tok", Duration::from_millis(1), 10, |data| {
        Ok(data.get("status").and_then(|v| v.as_str()) == Some("succeeded"))
    })
    .await
    .unwrap();
    assert_eq!(got["url"], "x");
    assert!(calls.load(Ordering::SeqCst) >= 3);

    // A check error surfaces immediately.
    let error = poll_deploy_status(&client, &url, "tok", Duration::from_millis(1), 3, |_| {
        Err("boom".into())
    })
    .await
    .unwrap_err();
    assert_eq!(error, "boom");

    // Zero attempts: immediate timeout.
    let error = poll_deploy_status(
        &client,
        "http://x",
        "tok",
        Duration::from_millis(1),
        0,
        |_| Ok(false),
    )
    .await
    .unwrap_err();
    assert_eq!(error, "deployment timed out");
}

// go: internal/handlers/media/deploy_test.go::TestIsDenoTerminalStatus
#[test]
fn deno_terminal_statuses() {
    for (status, want) in [
        ("succeeded", true),
        ("failed", true),
        ("cancelled", true),
        ("canceled", true),
        ("error", true),
        ("queued", false),
        ("building", false),
        ("", false),
    ] {
        assert_eq!(is_deno_terminal_status(status), want, "{status:?}");
    }
}

// go: internal/handlers/media/deploy_test.go::TestAwaitDenoRevisionSkipsPollWhenAlreadyTerminal
#[tokio::test]
async fn await_deno_revision_skips_poll_when_already_terminal() {
    // Port 1 refuses connections: any poll would surface an error.
    for status in ["failed", "cancelled", "error"] {
        let got = await_deno_revision(
            &reqwest::Client::new(),
            "http://127.0.0.1:1/revisions/x",
            "tok",
            status,
            Duration::from_millis(1),
            3,
        )
        .await
        .unwrap();
        assert_eq!(got, status);
    }
}

// go: internal/handlers/media/deploy_test.go::TestAwaitDenoRevisionPollsUntilTerminal
#[tokio::test]
async fn await_deno_revision_polls_until_terminal() {
    let (url, calls) = upstream(2, r#"{"status":"succeeded"}"#).await;
    let got = await_deno_revision(
        &reqwest::Client::new(),
        &url,
        "tok",
        "queued",
        Duration::from_millis(1),
        30,
    )
    .await
    .unwrap();
    assert_eq!(got, "succeeded");
    assert!(calls.load(Ordering::SeqCst) >= 3);
}

// go: internal/handlers/media/deploy_test.go::TestAwaitDenoRevisionReportsFailureNotTimeout
#[tokio::test]
async fn await_deno_revision_reports_failure_not_timeout() {
    let (url, calls) = upstream(0, r#"{"status":"failed"}"#).await;
    let got = await_deno_revision(
        &reqwest::Client::new(),
        &url,
        "tok",
        "building",
        Duration::from_millis(1),
        30,
    )
    .await
    .unwrap();
    assert_eq!(got, "failed");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// Runs one relay template under node with a fake `fetch` and returns the header names it
/// forwarded for a request carrying what a platform edge adds.
fn relayed_headers(file: &str, template: &str, invoke: &str) -> Vec<String> {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(file), template).expect("template");
    let harness = format!(
        r#"
const sent = {{
  "x-relay-target": "https://api.example.com", "x-relay-path": "/v1/chat", "host": "relay.example",
  "authorization": "Bearer k", "content-type": "application/json", "anthropic-beta": "b",
  "cf-connecting-ip": "203.0.113.7", "x-forwarded-for": "203.0.113.7", "x-real-ip": "203.0.113.7",
  "forwarded": "for=203.0.113.7", "x-vercel-forwarded-for": "203.0.113.7",
  "x-nf-client-connection-ip": "203.0.113.7",
}};
let forwarded;
globalThis.fetch = async (_url, init) => {{
  forwarded = [...new Headers(init.headers).keys()].sort();
  return new Response("ok");
}};
const request = () => new Request("https://relay.example/", {{ headers: sent }});
{invoke}
console.log(forwarded.join(","));
"#
    );
    std::fs::write(dir.path().join("run.mjs"), harness).expect("harness");
    let out = std::process::Command::new("node")
        .arg("run.mjs")
        .current_dir(dir.path())
        .output()
        .expect("node");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().split(',').map(str::to_owned).collect()
}

#[test]
fn relay_workers_do_not_forward_the_callers_address() {
    if std::process::Command::new("node").arg("--version").output().is_err() {
        eprintln!("skipped: node is not installed");
        return;
    }
    let cases = [
        (
            "vercel.mjs",
            super::VERCEL_RELAY_CODE,
            r#"await (await import("./vercel.mjs")).default(request());"#,
        ),
        (
            "cloudflare.mjs",
            super::CLOUDFLARE_RELAY_CODE,
            r#"await (await import("./cloudflare.mjs")).default.fetch(request());"#,
        ),
        (
            "deno.mjs",
            super::DENO_RELAY_CODE,
            r#"let handler; globalThis.Deno = { serve: (f) => (handler = f) };
await import("./deno.mjs"); await handler(request());"#,
        ),
        (
            "netlify.cjs",
            super::super::tools_netlify::FUNCTION,
            r#"await (await import("./netlify.cjs")).default.handler({ httpMethod: "GET", headers: sent });"#,
        ),
    ];
    for (file, template, invoke) in cases {
        assert_eq!(
            relayed_headers(file, template, invoke),
            ["anthropic-beta", "authorization", "content-type"],
            "{file}"
        );
    }
}
