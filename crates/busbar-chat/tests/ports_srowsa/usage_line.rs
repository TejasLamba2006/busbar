//! The Go `usage` Info line: which pool the turn left through, and the stream's rate fields.

use std::io::Write;
use std::sync::Arc;

use busbar_db::repo::ProxyPoolData;
use parking_lot::Mutex;
use serde_json::json;

use crate::common::{Reply, call, chat, fixture, spawn_mock};

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;
    fn make_writer(&'a self) -> Captured {
        self.clone()
    }
}

impl Captured {
    fn usage_lines(&self) -> Vec<String> {
        String::from_utf8_lossy(&self.0.lock())
            .lines()
            .filter(|line| line.contains("tag=\"usage\""))
            .map(str::to_owned)
            .collect()
    }
}

fn capture() -> (Captured, tracing::subscriber::DefaultGuard) {
    let logs = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .finish();
    (logs, tracing::subscriber::set_default(subscriber))
}

#[tokio::test]
async fn the_usage_line_names_the_proxy_pool_the_turn_left_through() {
    let (logs, _guard) = capture();
    // The pool's proxy answers for the provider: nothing else listens at the provider address.
    let proxy = spawn_mock(|_, _| Reply::ok("via proxy")).await;
    let f = fixture();
    let pool = f
        .repo
        .insert_proxy_pool_data(&ProxyPoolData {
            name: "eu-pool".into(),
            proxy_url: proxy.url.clone(),
            no_proxy: String::new(),
            r#type: "http".into(),
            strict_proxy: false,
            last_tested_at: None,
            last_error: None,
            is_active: None,
        })
        .expect("pool");
    let data = json!({
        "apiKey": "sk-1", "baseUrl": "http://provider.invalid", "allowPrivateNetworking": true,
        "providerSpecificData": {"proxyPoolId": pool["id"]}
    });
    f.insert_conn("openai-compatible-ok", "conn-1", 0, &data.to_string());
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("openai-compatible-ok/gpt-4o")).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(proxy.hits(), 1);
    let lines = logs.usage_lines();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains(r#"egress="eu-pool""#), "{}", lines[0]);
}

#[tokio::test]
async fn a_direct_turn_logs_direct_and_a_stream_reports_its_rate() {
    let (logs, _guard) = capture();
    let up = spawn_mock(|_, _| {
        Reply::json(
            200,
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":5}}\n\ndata: [DONE]\n\n",
        )
        .header("content-type", "text/event-stream")
    })
    .await;
    let f = fixture();
    f.upstream_conn("openai", "conn-1", 1, &up.url);
    let body = json!({"model":"openai/gpt-4o","stream":true,"messages":[{"role":"user","content":"hello"}]});
    let (status, _, text) = call(&f.app(), "/chat/completions", &body).await;
    assert_eq!(status, 200, "{text}");
    let lines = logs.usage_lines();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains(r#"egress="direct""#), "{}", lines[0]);
    assert!(lines[0].contains("completion=5") && lines[0].contains("max_gap_ms="), "{}", lines[0]);
    assert!(lines[0].contains("tok_per_sec="), "{}", lines[0]);
}
