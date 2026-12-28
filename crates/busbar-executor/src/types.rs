use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Instant;

use async_trait::async_trait;
use bytes::Bytes;
use futures::Stream;
use http::HeaderMap;
use busbar_core::{ClientFormat, Result, Usage};
use busbar_providers::registry::{AuthScheme, ProviderFormat};
use parking_lot::Mutex;
use serde_json::{Map, Value};

/// Fully resolved upstream target: built by the chat layer from the static provider config
/// *or* from a user-defined provider node (custom OpenAI/Anthropic-compatible endpoint).
#[derive(Debug, Clone)]
pub struct Upstream {
    /// Full URL of the chat/messages/responses endpoint.
    pub url: String,
    pub format: ProviderFormat,
    /// Header carrying the credential, e.g. `Authorization`, `x-api-key`; `None` = no auth.
    pub auth_header: Option<String>,
    pub auth_scheme: AuthScheme,
    /// Static headers from provider config plus connection/node custom headers.
    pub headers: Vec<(String, String)>,
}

/// One upstream attempt.
#[derive(Debug, Clone)]
pub struct ExecRequest {
    /// Canonical provider id (`openai`, `claude`, `kr`, ...), used for provider-scoped wire rules.
    pub provider: String,
    /// Model name as the upstream expects it (prefix already stripped).
    pub model: String,
    pub upstream: Upstream,
    /// API key or OAuth access token.
    pub credential: String,
    /// Request body in the **client** format (`client_format`); the executor translates.
    pub body: Value,
    pub stream: bool,
    pub client_format: ClientFormat,
    pub stream_recovery_enabled: bool,
    pub stream_length_continuation_enabled: bool,
    pub connection_id: String,
    /// Connection auth type column (`oauth`, `apikey`, ...).
    pub auth_type: String,
    pub api_key_id: String,
    pub session_id: String,
    /// `providerSpecificData` of the connection.
    pub conn_data: Map<String, Value>,
    /// Egress proxy URL (`http://`, `https://`, `socks5://`), `None` = direct.
    pub proxy_url: Option<String>,
    pub started: Instant,
}

pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes>> + Send + 'static>>;

pub enum ExecBody {
    /// Complete body (non-stream success in client format as JSON bytes, or any error body).
    Buffered(Bytes),
    /// SSE stream in the client format.
    Stream(ByteStream),
}

pub struct ExecResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: ExecBody,
    pub metrics: Arc<ExecMetrics>,
}

/// Shared request metrics written by the executor/stream adapter, read by the usage recorder.
#[derive(Debug, Default)]
pub struct ExecMetrics {
    usage: Mutex<Option<Usage>>,
    ttft_ms: AtomicI64,
}

impl ExecMetrics {
    pub fn set_usage(&self, usage: Usage) {
        *self.usage.lock() = Some(usage);
    }
    pub fn usage(&self) -> Option<Usage> {
        *self.usage.lock()
    }
    pub fn mark_ttft(&self, started: Instant) {
        let ms = started.elapsed().as_millis().min(i64::MAX as u128) as i64;
        let _ = self
            .ttft_ms
            .compare_exchange(0, ms.max(1), Ordering::Relaxed, Ordering::Relaxed);
    }
    pub fn ttft_ms(&self) -> i64 {
        self.ttft_ms.load(Ordering::Relaxed)
    }
}

/// Provider-specific upstream adapter.
#[async_trait]
pub trait Executor: Send + Sync {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse>;
}
