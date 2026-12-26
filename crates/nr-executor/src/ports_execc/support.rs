//! Fixtures shared by the ExecC Go-test ports: a loopback upstream (Go `httptest.NewServer`)
//! and an error-frame reader.

use std::sync::Arc;

use axum::{Router, body::Body, extract::Request, response::Response, routing::any};
use parking_lot::Mutex;
use serde_json::Value;
use tokio::{net::TcpListener, task::JoinHandle};

/// One request as the loopback upstream saw it.
#[derive(Clone, Debug)]
pub(super) struct Recorded {
    pub path: String,
}

pub(super) struct Mock {
    pub url: String,
    requests: Arc<Mutex<Vec<Recorded>>>,
    task: JoinHandle<()>,
}

impl Mock {
    pub(super) fn last(&self) -> Recorded {
        self.requests
            .lock()
            .last()
            .cloned()
            .expect("the upstream received no request")
    }

    pub(super) fn addr(&self) -> String {
        self.url.trim_start_matches("http://").trim_end_matches('/').to_owned()
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Loopback upstream that always answers the same JSON body.
pub(super) async fn fixed(status: u16, body: &'static str) -> Mock {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new().fallback(any({
        let requests = requests.clone();
        move |request: Request| {
            let requests = requests.clone();
            async move {
                requests.lock().push(Recorded { path: request.uri().path().to_owned() });
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .expect("mock response")
            }
        }
    }));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback upstream");
    let address = listener.local_addr().expect("upstream address");
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Mock {
        url: format!("http://{address}/"),
        requests,
        task,
    }
}

/// The first `data:` frame whose JSON carries a non-empty `error.message`: `(message, code)`.
pub(super) fn error_frame(stream: &str) -> Option<(String, String)> {
    stream.split('\n').find_map(|line| {
        let payload = line.trim().strip_prefix("data:")?;
        let value: Value = serde_json::from_str(payload.trim()).ok()?;
        let message = value.pointer("/error/message")?.as_str()?.to_owned();
        let code = value
            .pointer("/error/code")
            .and_then(Value::as_str)
            .unwrap_or_default();
        (!message.is_empty()).then(|| (message, code.to_owned()))
    })
}
