//! Usage and failure logging for one upstream attempt (Go `fallback_forward.go` tail): every
//! attempt writes exactly one row, a served turn through `log_usage`, a failed or aborted one
//! through `log_failure`. A streamed body is wrapped so that row is written when the stream
//! ends, errors, or is dropped by a client that hung up.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;

use bytes::Bytes;
use futures::Stream;
use busbar_core::Usage;
use busbar_db::repo::ProviderConnection;
use busbar_executor::{ByteStream, ExecBody, ExecMetrics, ExecResponse};
use serde_json::Value;

use crate::attempt_recorder::record_attempt;
use crate::stream_metrics::{RESPONSE_CAPTURE_MAX, ResponseBuf, StreamMetrics};
use crate::usage_log::{LogContext, UsageLogInfo};
use crate::{ChatRequest, ChatState};

/// The client's request path as stored with its usage.
fn usage_endpoint(endpoint: &str) -> &'static str {
    match endpoint {
        "/messages" => "/v1/messages",
        "/responses" | "/responses/compact" => "/v1/responses",
        _ => "/v1/chat/completions",
    }
}

fn protocol_of(endpoint: &str) -> &'static str {
    if endpoint == "/v1/messages" {
        "Claude-Messages"
    } else if endpoint.contains("gemini") {
        "Gemini"
    } else {
        "OpenAI-Chat"
    }
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(&bytes[..bytes.len().min(RESPONSE_CAPTURE_MAX)]).into_owned()
}

pub(crate) struct AttemptLog {
    state: ChatState,
    ctx: LogContext,
    info: UsageLogInfo,
    body: Value,
    started: Instant,
    /// Go records a served combo hop with status 0 and a served direct attempt with 200.
    served_status: i64,
    /// Held while the request runs. Released before its row is queued, so a reader that takes
    /// the ledger first and this set second never sees one request twice.
    running: Option<crate::tracker::RunningGuard>,
    /// A row was written (or deliberately skipped); a log dropped without one means the request
    /// future was dropped mid-flight, i.e. the client hung up.
    closed: bool,
}

impl Drop for AttemptLog {
    fn drop(&mut self) {
        if !self.closed {
            self.canceled(Usage::default(), "");
        }
    }
}

impl AttemptLog {
    pub(crate) fn new(
        state: &ChatState,
        request: &ChatRequest,
        connection: &ProviderConnection,
        provider: &str,
        model: &str,
        body: Value,
        credential: String,
    ) -> Self {
        let combo = !request.target.combo_models.is_empty();
        let endpoint = usage_endpoint(&request.endpoint);
        let mut info = UsageLogInfo {
            provider: provider.to_owned(),
            model: model.to_owned(),
            connection_id: connection.id.clone(),
            conn_name: crate::conn_data::conn_obj_name(Some(connection)),
            conn_email: crate::conn_data::conn_obj_email(Some(connection)),
            api_key: credential,
            endpoint: endpoint.into(),
            protocol: protocol_of(endpoint).into(),
            requested_model: request.log.requested_model.clone(),
            combo_name: if combo {
                request.target.combo_name.clone()
            } else {
                String::new()
            },
            ..UsageLogInfo::default()
        };
        if let Some(record) = &request.log.compression {
            info.original_input_tokens = record.original_tokens;
            info.saved_tokens = record.tokens_saved;
            info.saved_percent = if record.original_tokens > 0 {
                record.tokens_saved * 100 / record.original_tokens
            } else {
                0
            };
        }
        let running = (!crate::probe::is_probe()).then(|| {
            state.tracker.start_running(crate::tracker::RunningRequest {
                id: 0,
                started_ms: chrono::Utc::now().timestamp_millis(),
                provider: provider.to_owned(),
                model: model.to_owned(),
                connection_id: connection.id.clone(),
                api_key_id: request.log.key_id.clone(),
            })
        });
        Self {
            running,
            state: state.clone(),
            ctx: request.log.clone(),
            info,
            body,
            started: Instant::now(),
            served_status: if combo { 0 } else { 200 },
            closed: false,
        }
    }

    /// The attempt ended without a usage row (an admission refusal before anything was sent).
    pub(crate) fn abandon(&mut self) {
        self.closed = true;
        self.running = None;
    }

    fn latency_ms(&self) -> i64 {
        self.started.elapsed().as_millis().min(i64::MAX as u128) as i64
    }

    /// Records the proxy pool or relay this attempt leaves the host through, for the usage line.
    pub(crate) fn set_egress(&mut self, egress: String) {
        self.info.egress = egress;
    }

    fn request_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(&self.body).unwrap_or_default()
    }

    fn note_attempt(&self, status: i64, error: Option<&busbar_core::Error>, latency_ms: i64) {
        record_attempt(
            self.ctx.recorder.as_ref(),
            &self.info.connection_id,
            self.info.account_label(),
            &self.info.provider,
            &self.info.model,
            status,
            error,
            latency_ms,
        );
    }

    fn served(&mut self, usage: Usage, content: &str, ttft_ms: i64) {
        self.closed = true;
        self.running = None;
        if crate::probe::is_probe() {
            return;
        }
        let latency = self.latency_ms();
        self.info.cache_source = if usage.cached_tokens > 0 {
            "Upstream (Provider)"
        } else {
            "None"
        }
        .into();
        self.state.log_usage(
            &self.ctx,
            &self.info,
            &usage,
            latency,
            &self.request_bytes(),
            content,
            ttft_ms,
        );
        self.note_attempt(self.served_status, None, latency);
    }

    /// One failure row for this attempt; the usage the stream had already reported rides along.
    pub(crate) fn failed(&mut self, error: &busbar_core::Error, usage: Usage, content: &str) {
        self.closed = true;
        self.running = None;
        if crate::probe::is_probe() {
            return;
        }
        let latency = self.latency_ms();
        self.state.log_failure(
            &self.ctx,
            &self.info,
            &usage,
            error,
            latency,
            &self.request_bytes(),
            content,
        );
        self.note_attempt(0, Some(error), latency);
    }

    /// A non-2xx answer from the upstream.
    pub(crate) fn failed_response(&mut self, response: &ExecResponse) {
        let body = match &response.body {
            ExecBody::Buffered(body) => lossy(body),
            ExecBody::Stream(_) => String::new(),
        };
        let error = busbar_core::Error::Upstream {
            status: response.status,
            body: body.clone(),
        };
        self.failed(&error, response.metrics.usage().unwrap_or_default(), "");
    }

    fn canceled(&mut self, usage: Usage, content: &str) {
        self.ctx.client_canceled = true;
        let error = busbar_core::Error::Upstream {
            status: crate::usage_log::STATUS_CLIENT_CLOSED_REQUEST,
            body: String::new(),
        };
        self.failed(&error, usage, content);
    }

    /// Logs a served buffered answer now, or arms the stream wrapper that logs when the stream
    /// settles. The response goes to the client unchanged.
    pub(crate) fn serve(mut self, mut response: ExecResponse) -> ExecResponse {
        let metrics = Arc::clone(&response.metrics);
        match std::mem::replace(&mut response.body, ExecBody::Buffered(Bytes::new())) {
            ExecBody::Buffered(body) => {
                self.served(metrics.usage().unwrap_or_default(), &lossy(&body), 0);
                response.body = ExecBody::Buffered(body);
            }
            ExecBody::Stream(inner) => {
                response.body = ExecBody::Stream(Box::pin(LoggedStream {
                    inner,
                    buf: ResponseBuf::default(),
                    output: StreamMetrics::default(),
                    log: Some((self, metrics)),
                }));
            }
        }
        response
    }
}

struct LoggedStream {
    inner: ByteStream,
    buf: ResponseBuf,
    output: StreamMetrics,
    log: Option<(AttemptLog, Arc<ExecMetrics>)>,
}

impl LoggedStream {
    fn content(&self) -> String {
        String::from_utf8_lossy(self.buf.as_bytes()).into_owned()
    }
}

impl Stream for LoggedStream {
    type Item = busbar_core::Result<Bytes>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let polled = self.inner.as_mut().poll_next(cx);
        match &polled {
            Poll::Ready(Some(Ok(chunk))) => {
                self.output.note_output(Instant::now());
                self.buf.write(chunk);
            }
            Poll::Ready(Some(Err(error))) => {
                let content = self.content();
                if let Some((mut log, metrics)) = self.log.take() {
                    log.failed(error, metrics.usage().unwrap_or_default(), &content);
                }
            }
            Poll::Ready(None) => {
                let content = self.content();
                if let Some((mut log, metrics)) = self.log.take() {
                    let usage = metrics.usage().unwrap_or_default();
                    // Go `logUsage`: the rate is the reported completion tokens over the streamed span.
                    self.output.output_tokens = usage.completion_tokens as usize;
                    log.info.stream_rate =
                        Some((self.output.tok_per_sec(), self.output.max_gap_ms()));
                    log.served(usage, &content, metrics.ttft_ms());
                }
            }
            Poll::Pending => {}
        }
        polled
    }
}

impl Drop for LoggedStream {
    fn drop(&mut self) {
        let content = self.content();
        if let Some((mut log, metrics)) = self.log.take() {
            log.canceled(metrics.usage().unwrap_or_default(), &content);
        }
    }
}
