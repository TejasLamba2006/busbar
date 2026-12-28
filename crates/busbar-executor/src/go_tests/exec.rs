//! Shared request/response plumbing for the ported executor-level Go tests.

use std::time::Instant;

use futures::StreamExt;
use busbar_core::ClientFormat;
use busbar_providers::registry::{AuthScheme, ProviderFormat};
use serde_json::{Map, Value};
use tokio::io::AsyncWriteExt;

use super::support::{RawServer, raw_server, read_http_request};
use crate::{ExecBody, ExecRequest, ExecResponse, Upstream};

/// A request aimed at a loopback mock (private networking allowed).
pub(crate) fn exec(
    provider: &str,
    model: &str,
    url: &str,
    format: ProviderFormat,
    client_format: ClientFormat,
    body: Value,
    stream: bool,
) -> ExecRequest {
    let mut conn_data = Map::new();
    conn_data.insert("allowPrivateNetworking".into(), Value::Bool(true));
    ExecRequest {
        provider: provider.into(),
        model: model.into(),
        upstream: Upstream {
            url: url.into(),
            format,
            auth_header: None,
            auth_scheme: AuthScheme::Bearer,
            headers: Vec::new(),
        },
        credential: "key".into(),
        body,
        stream,
        client_format,
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: false,
        connection_id: String::new(),
        auth_type: String::new(),
        api_key_id: String::new(),
        session_id: String::new(),
        conn_data,
        proxy_url: None,
        started: Instant::now(),
    }
}

/// Drains a response: the body text and whether the stream ended in an error item.
pub(crate) async fn drain(response: ExecResponse) -> (String, bool) {
    match response.body {
        ExecBody::Buffered(bytes) => (String::from_utf8_lossy(&bytes).into_owned(), false),
        ExecBody::Stream(mut stream) => {
            let mut out = Vec::new();
            let mut failed = false;
            while let Some(chunk) = stream.next().await {
                match chunk {
                    Ok(chunk) => out.extend_from_slice(&chunk),
                    Err(_) => {
                        failed = true;
                        break;
                    }
                }
            }
            (String::from_utf8_lossy(&out).into_owned(), failed)
        }
    }
}

/// An SSE upstream that sends `body` as one chunk and then drops the connection without the
/// terminating chunk, so the client sees a read error after the data (Go `cancelAfterBytesReader`).
pub(super) async fn sse_then_abort(body: &'static str) -> RawServer {
    raw_server(move |_, mut stream| async move {
        read_http_request(&mut stream).await;
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n";
        let chunk = format!("{:x}\r\n{body}\r\n", body.len());
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.write_all(chunk.as_bytes()).await;
        let _ = stream.flush().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    })
    .await
}
