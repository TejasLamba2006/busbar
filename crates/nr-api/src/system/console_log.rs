use std::{
    borrow::Cow,
    collections::VecDeque,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU8, Ordering},
    },
};

use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response, Sse, sse::Event},
    routing::get,
};
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tracing::{Event as TraceEvent, Subscriber, field::Visit};
use tracing_subscriber::{Layer, layer::Context};

use crate::ApiState;

const MAX_LINES: usize = 2000;
static ANSI_SGR: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\x1b\[[0-9;]*m").expect("constant ANSI SGR regex"));

fn strip_ansi(line: &str) -> Cow<'_, str> {
    if !line.as_bytes().contains(&0x1b) {
        return Cow::Borrowed(line);
    }
    ANSI_SGR.replace_all(line, "")
}

#[derive(Clone, Debug, Serialize)]
pub struct ConsoleEntry {
    pub time: DateTime<Utc>,
    pub level: String,
    pub line: String,
}

#[derive(Clone)]
pub struct ConsoleLog(Arc<ConsoleLogState>);

struct ConsoleLogState {
    entries: Mutex<VecDeque<ConsoleEntry>>,
    level: AtomicU8,
    sender: broadcast::Sender<ConsoleMessage>,
}

#[derive(Clone, Serialize)]
#[serde(tag = "kind", content = "entry", rename_all = "lowercase")]
pub(super) enum ConsoleMessage {
    Line(ConsoleEntry),
    Clear,
}

#[derive(Clone)]
pub struct ConsoleLogLayer(ConsoleLog);

/// The level a name selects (1 error .. 4 debug, 5 trace); Go `ParseLevel` ignores case and
/// surrounding whitespace.
fn level_value(name: &str) -> Option<u8> {
    match name.trim().to_ascii_lowercase().as_str() {
        "error" => Some(1),
        "warn" => Some(2),
        "info" => Some(3),
        "debug" => Some(4),
        "trace" => Some(5),
        _ => None,
    }
}

static CONSOLE_LOG: LazyLock<ConsoleLog> = LazyLock::new(|| {
    let (sender, _) = broadcast::channel(256);
    // Go: `LOG_LEVEL` picks the starting level; anything unknown stays at info.
    let initial = std::env::var("LOG_LEVEL")
        .ok()
        .and_then(|name| level_value(&name))
        .unwrap_or(3);
    ConsoleLog(Arc::new(ConsoleLogState {
        entries: Mutex::new(VecDeque::with_capacity(MAX_LINES)),
        level: AtomicU8::new(initial),
        sender,
    }))
});

pub fn install_console_log() -> ConsoleLog {
    CONSOLE_LOG.clone()
}

/// The global filter every output shares, re-read on each event so a level set from the
/// dashboard applies to the next line. Dependencies are held at `warn` so `debug` shows this
/// server's own detail, as Go's does, not the HTTP stack's.
pub fn level_filter<S: Subscriber>() -> impl Layer<S> {
    let console = install_console_log();
    tracing_subscriber::filter::dynamic_filter_fn(move |metadata, _: &Context<'_, S>| {
        let threshold = console.0.level.load(Ordering::Relaxed);
        let own = metadata.target().starts_with("nr_") || metadata.target().starts_with("rs_router");
        let threshold = if own { threshold } else { threshold.min(2) };
        level_priority(*metadata.level()) <= threshold
    })
}

fn level_priority(level: tracing::Level) -> u8 {
    match level {
        tracing::Level::ERROR => 1,
        tracing::Level::WARN => 2,
        tracing::Level::INFO => 3,
        tracing::Level::DEBUG => 4,
        tracing::Level::TRACE => 5,
    }
}

impl ConsoleLog {
    pub fn layer(&self) -> ConsoleLogLayer {
        ConsoleLogLayer(self.clone())
    }

    pub fn entries(&self) -> Vec<ConsoleEntry> {
        self.0.entries.lock().iter().cloned().collect()
    }

    pub fn clear(&self) {
        self.0.entries.lock().clear();
        let _ = self.0.sender.send(ConsoleMessage::Clear);
    }

    pub(super) fn subscribe(&self) -> broadcast::Receiver<ConsoleMessage> {
        self.0.sender.subscribe()
    }

    pub fn level(&self) -> &'static str {
        match self.0.level.load(Ordering::Relaxed) {
            1 => "error",
            2 => "warn",
            3 => "info",
            4 => "debug",
            _ => "trace",
        }
    }

    /// Applies a level name to every output; `false` for an unknown name.
    pub fn set_level(&self, level: &str) -> bool {
        let Some(value) = level_value(level) else {
            return false;
        };
        self.0.level.store(value, Ordering::Relaxed);
        true
    }

    pub fn push(&self, entry: ConsoleEntry) {
        let mut entries = self.0.entries.lock();
        if entries.len() == MAX_LINES {
            entries.pop_front();
        }
        entries.push_back(entry.clone());
        drop(entries);
        let _ = self.0.sender.send(ConsoleMessage::Line(entry));
    }
}

impl<S> Layer<S> for ConsoleLogLayer
where
    S: Subscriber,
{
    fn on_event(&self, event: &TraceEvent<'_>, _ctx: Context<'_, S>) {
        let threshold = self.0.0.level.load(Ordering::Relaxed);
        let level = *event.metadata().level();
        if level_priority(level) > threshold {
            return;
        }
        let mut visitor = EventFields::default();
        event.record(&mut visitor);
        let line = if visitor.message.is_empty() {
            visitor.fields
        } else if visitor.fields.is_empty() {
            visitor.message
        } else {
            format!("{} {}", visitor.message, visitor.fields)
        };
        let line = match strip_ansi(&line) {
            Cow::Owned(clean) => clean,
            Cow::Borrowed(_) => line,
        };
        self.0.push(ConsoleEntry {
            time: Utc::now(),
            level: level.to_string().to_lowercase(),
            line,
        });
    }
}

#[derive(Default)]
struct EventFields {
    message: String,
    fields: String,
}

impl EventFields {
    fn push_field(&mut self, name: &str, value: &str) {
        if !self.fields.is_empty() {
            self.fields.push(' ');
        }
        self.fields.push_str(name);
        self.fields.push('=');
        self.fields.push_str(value);
    }
}

impl Visit for EventFields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let value = format!("{value:?}");
        if field.name() == "message" {
            self.message = value.trim_matches('"').to_owned();
        } else {
            self.push_field(field.name(), &value);
        }
    }

    /// Go renders every value with `fmt.Sprint`: a string stays unquoted.
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_owned();
        } else {
            self.push_field(field.name(), value);
        }
    }
}

#[derive(Deserialize)]
struct LevelRequest {
    level: String,
}

#[derive(Deserialize, Default)]
struct LogFilter {
    level: Option<String>,
    search: Option<String>,
    provider: Option<String>,
}

pub fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/api/translator/console-logs",
            get(get_logs).delete(clear_logs),
        )
        .route("/api/translator/console-logs/stream", get(stream_logs))
        .route(
            "/api/translator/console-logs/level",
            get(get_level).put(put_level),
        )
        .route("/api/translator/console-logs/export", get(export_logs))
        .route("/api/translator/console-logs/tail", get(tail_logs))
}

#[derive(Deserialize, Default)]
struct TailQuery {
    limit: Option<String>,
}

async fn tail_logs(Query(query): Query<TailQuery>) -> Response {
    tail_file(nr_core::log::app_log_file_path(), query.limit).await
}

/// The last lines of the log file at `path`; the path is a parameter so tests never touch the
/// process environment.
async fn tail_file(path: String, limit: Option<String>) -> Response {
    let limit = limit
        .and_then(|raw| raw.parse::<usize>().ok())
        .filter(|limit| *limit > 0)
        .map_or(500, |limit| limit.min(2000));
    let read = {
        let path = path.clone();
        tokio::task::spawn_blocking(move || nr_core::log::tail_file_lines(std::path::Path::new(&path), limit)).await
    };
    let lines = match read {
        Ok(Ok(lines)) => lines,
        // A missing file reads as an empty tail: the operator asked what is there.
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        _ => {
            return crate::media::error_json::json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "failed to read the app log file",
            );
        }
    };
    Json(serde_json::json!({"success":true,"path":path,"count":lines.len(),"lines":lines}))
        .into_response()
}

async fn get_logs(State(state): State<ApiState>, Query(filter): Query<LogFilter>) -> Response {
    let logs = filtered(state.console_log.entries(), &filter);
    (
        StatusCode::OK,
        Json(serde_json::json!({"success":true,"logs":logs})),
    )
        .into_response()
}

async fn clear_logs(State(state): State<ApiState>) -> Response {
    state.console_log.clear();
    (StatusCode::OK, Json(serde_json::json!({"success":true}))).into_response()
}

async fn get_level(State(state): State<ApiState>) -> Response {
    (
        StatusCode::OK,
        Json(serde_json::json!({"success":true,"level":state.console_log.level()})),
    )
        .into_response()
}

async fn put_level(State(state): State<ApiState>, body: axum::body::Bytes) -> Response {
    let request = match serde_json::from_slice::<LevelRequest>(&body) {
        Ok(request) if !request.level.is_empty() => request,
        _ => {
            return crate::media::error_json::json_error(
                StatusCode::BAD_REQUEST,
                "missing log level",
            );
        }
    };
    if !matches!(
        request.level.trim().to_ascii_lowercase().as_str(),
        "debug" | "info" | "warn" | "error"
    ) {
        return crate::media::error_json::json_error(
            StatusCode::BAD_REQUEST,
            "invalid log level (debug, info, warn, error)",
        );
    }
    state.console_log.set_level(&request.level);
    tracing::info!(tag = "server", level = state.console_log.level(), "log level changed");
    (
        StatusCode::OK,
        Json(serde_json::json!({"success":true,"level":state.console_log.level()})),
    )
        .into_response()
}

async fn export_logs(State(state): State<ApiState>, Query(filter): Query<LogFilter>) -> Response {
    let logs = filtered(state.console_log.entries(), &filter);
    let stamp = Utc::now().format("%Y-%m-%d");
    let mut response = (
        StatusCode::OK,
        Json(serde_json::json!({"success":true,"count":logs.len(),"logs":logs})),
    )
        .into_response();
    response.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!(
            "attachment; filename=\"{}-console-logs-{stamp}.json\"",
            if state.config.busbar { "busbar" } else { "9router" }
        ))
        .expect("valid header"),
    );
    response
}

async fn stream_logs(State(state): State<ApiState>, Query(filter): Query<LogFilter>) -> Response {
    let init = filtered(state.console_log.entries(), &filter);
    let mut receiver = state.console_log.subscribe();
    let stream = async_stream::stream! {
        if !init.is_empty()
            && let Ok(data) = serde_json::to_string(&serde_json::json!({"type":"init","entries":init})) {
                yield Ok::<Event, std::convert::Infallible>(Event::default().data(data));
            }
        loop {
            match receiver.recv().await {
                Ok(ConsoleMessage::Line(entry)) if accepts(&entry, &filter) => {
                    if let Ok(data) = serde_json::to_string(&serde_json::json!({"type":"line","entry":entry})) {
                        yield Ok(Event::default().data(data));
                    }
                }
                Ok(ConsoleMessage::Clear) => yield Ok(Event::default().data(r#"{"type":"clear"}"#)),
                Ok(ConsoleMessage::Line(_)) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    };
    Sse::new(stream)
        .keep_alive(
            axum::response::sse::KeepAlive::new().interval(std::time::Duration::from_secs(25)),
        )
        .into_response()
}

fn filtered(entries: Vec<ConsoleEntry>, filter: &LogFilter) -> Vec<ConsoleEntry> {
    entries
        .into_iter()
        .filter(|entry| accepts(entry, filter))
        .collect()
}

fn accepts(entry: &ConsoleEntry, filter: &LogFilter) -> bool {
    filter
        .level
        .as_deref()
        .is_none_or(|level| entry.level.eq_ignore_ascii_case(level))
        && filter
            .search
            .as_deref()
            .is_none_or(|needle| entry.line.contains(needle))
        && filter.provider.as_deref().is_none_or(|provider| {
            entry.line.contains(&format!("\"provider\":\"{provider}\""))
                || entry
                    .line
                    .split_whitespace()
                    .any(|field| field.strip_prefix("provider=") == Some(provider))
        })
}

#[cfg(test)]
mod provider_filter_tests {
    use super::*;

    async fn tail_json(path: &std::path::Path, limit: Option<&str>) -> serde_json::Value {
        let response = tail_file(path.to_string_lossy().into_owned(), limit.map(str::to_owned)).await;
        assert_eq!(response.status(), StatusCode::OK, "tail expected 200");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("body");
        serde_json::from_slice(&body).expect("tail body is JSON")
    }

    // go: internal/handlers/consolelog_file_test.go::TestConsoleLogsTailReadsTheEndOfTheLogFile
    #[tokio::test]
    async fn tail_reads_the_end_of_the_log_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.log");
        let content: String = (0..40).map(|i| format!("line-{i:02}\n")).collect();
        std::fs::write(&path, content).unwrap();
        let got = tail_json(&path, Some("7")).await;
        let lines = got["lines"].as_array().expect("lines");
        assert_eq!(lines.len(), 7, "tail returned {} lines, want 7: {lines:?}", lines.len());
        assert!(lines[0] == "line-33" && lines[6] == "line-39", "tail kept the wrong window: {lines:?}");
    }

    // go: internal/handlers/consolelog_file_test.go::TestConsoleLogsTailToleratesAMissingLogFile
    #[tokio::test]
    async fn tail_tolerates_a_missing_log_file() {
        let dir = tempfile::tempdir().unwrap();
        let got = tail_json(&dir.path().join("missing.log"), None).await;
        assert!(
            got["lines"].as_array().is_some_and(Vec::is_empty),
            "a missing log file must read as empty, got {}",
            got["lines"]
        );
    }

    // The live path matches the same two line shapes the buffer does: a JSON field under
    // LOG_FORMAT=json, a key=value pair in the default text shape.
    // go: internal/handlers/consolelog_provider_filter_test.go::TestConsoleProviderFilterLineShapes
    #[test]
    fn provider_filter_matches_both_line_shapes() {
        for (line, provider, want) in [
            ("INF [proxy] x provider=openai", "openai", true),
            ("INF [proxy] x provider=openai y=1", "openai", true),
            ("INF [proxy] x provider=opencode-zen", "openai", false),
            ("INF [proxy] x provider=deepseek", "openai", false),
            (r#"{"tag":"proxy","provider":"openai"}"#, "openai", true),
            (r#"{"tag":"proxy","provider":"opencode-zen"}"#, "openai", false),
        ] {
            let filter = LogFilter {
                provider: Some(provider.into()),
                ..LogFilter::default()
            };
            let entry = ConsoleEntry {
                time: Utc::now(),
                level: "info".into(),
                line: line.into(),
            };
            assert_eq!(accepts(&entry, &filter), want, "filter({line:?}, {provider:?})");
        }
    }
}
