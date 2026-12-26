//! Video Bridge broker: one authenticated internal loopback path that extracts
//! subtitles (`?subtitles=1`), audio (`?mode=audio`) or sampled frames
//! (default / `?mode=frames`) from an uploaded video so a text-only model can
//! serve a video request. Every failure is surfaced with its own status.

use std::{
    future::Future,
    net::SocketAddr,
    sync::{Arc, LazyLock},
    time::Duration,
};

use axum::{
    Router,
    extract::{ConnectInfo, Request},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use futures::StreamExt;
use serde_json::json;

use super::{
    video_bridge_queue::VideoExtractionQueue,
    video_bridge_runtime::{
        self as runtime, ExtractError, Extractors, FfmpegExtractors, FocusBounds,
    },
};
use crate::ApiState;

pub(crate) const VIDEO_BRIDGE_PATH: &str = "/api/modality-bridge/video/extract";
pub(crate) const BROKER_HEADER: &str = "x-9router-video-bridge-broker";
const MAX_INPUT_BYTES: usize = 50 << 20;
const TIMEOUT_MIN_MS: u64 = 1_000;
const TIMEOUT_MAX_MS: u64 = 120_000;
const QUEUE_CONCURRENCY: usize = 1;
const QUEUE_MAX_PENDING: usize = 4;
const QUEUE_MAX_BYTES: usize = 100 << 20;
/// Parameters only the frame path accepts; audio mode refuses them.
const FRAME_ONLY_KEYS: [&str; 4] = ["frames", "samplingPolicy", "start", "end"];

/// Process-local secret minted once; internal callers read it through
/// [`broker_headers`] and subtitle probes echo it back as `fingerprint`.
static TOKEN: LazyLock<String> = LazyLock::new(|| hex::encode(rand::random::<[u8; 16]>()));

#[cfg(test)]
pub(crate) fn broker_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    if let Ok(value) = HeaderValue::from_str(&TOKEN) {
        headers.insert(BROKER_HEADER, value);
    }
    headers
}

pub(crate) fn broker_fingerprint() -> &'static str {
    &TOKEN
}

/// Only a loopback peer carrying the process-local token is admitted.
fn verify_broker_request(peer: Option<SocketAddr>, headers: &HeaderMap) -> bool {
    let Some(peer) = peer else {
        return false;
    };
    if !peer.ip().to_canonical().is_loopback() {
        return false;
    }
    let provided = headers
        .get(BROKER_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .unwrap_or_default();
    let expected = TOKEN.as_bytes();
    provided.len() == expected.len()
        && provided
            .bytes()
            .zip(expected)
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

/// Wall clock granted to one extraction; `VIDEO_BRIDGE_TIMEOUT_MS` overrides
/// it, clamped to the reference's [1s, 120s] window.
fn broker_timeout(raw: Option<&str>) -> Duration {
    let ms = raw
        .and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(TIMEOUT_MAX_MS as i64)
        .clamp(TIMEOUT_MIN_MS as i64, TIMEOUT_MAX_MS as i64);
    Duration::from_millis(ms as u64)
}

pub(crate) struct VideoBridge {
    queue: VideoExtractionQueue,
    extractors: Arc<dyn Extractors>,
    timeout: Duration,
}

static BRIDGE: LazyLock<VideoBridge> = LazyLock::new(|| {
    VideoBridge::new(
        Arc::new(FfmpegExtractors),
        std::env::var("VIDEO_BRIDGE_TIMEOUT_MS").ok().as_deref(),
    )
});

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route(VIDEO_BRIDGE_PATH, post(extract))
}

async fn extract(ConnectInfo(_): ConnectInfo<SocketAddr>, request: Request) -> Response {
    // Axum drops this future when the client disconnects, which is the abort.
    BRIDGE.handle(request, std::future::pending()).await
}

enum Operation {
    Frames {
        count: usize,
        policy: String,
        focus: Option<FocusBounds>,
    },
    Audio,
    Subtitles,
}

impl VideoBridge {
    pub(crate) fn new(extractors: Arc<dyn Extractors>, timeout_env: Option<&str>) -> Self {
        Self {
            queue: VideoExtractionQueue::new(QUEUE_CONCURRENCY, QUEUE_MAX_PENDING, QUEUE_MAX_BYTES),
            extractors,
            timeout: broker_timeout(timeout_env),
        }
    }

    #[cfg(test)]
    pub(crate) fn queue(&self) -> &VideoExtractionQueue {
        &self.queue
    }

    /// Serves one broker request; `abort` resolving means the client went away.
    pub(crate) async fn handle(
        &self,
        request: Request,
        abort: impl Future<Output = ()>,
    ) -> Response {
        if request.method() != axum::http::Method::POST || request.uri().path() != VIDEO_BRIDGE_PATH
        {
            return invalid(StatusCode::NOT_FOUND, "Invalid Video Bridge broker request");
        }
        let peer = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0);
        if !verify_broker_request(peer, request.headers()) {
            return invalid(
                StatusCode::FORBIDDEN,
                "This endpoint requires an authenticated internal loopback request",
            );
        }
        let octet_stream = request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.eq_ignore_ascii_case("application/octet-stream"));
        if !octet_stream {
            return invalid(
                StatusCode::BAD_REQUEST,
                "Video Bridge broker requires application/octet-stream",
            );
        }
        let query: Vec<(String, String)> =
            url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
                .into_owned()
                .collect();
        let has = |key: &str| query.iter().any(|(name, _)| name == key);
        let first = |key: &str| {
            query
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str())
        };
        let (operation, timeout) = if first("subtitles") == Some("1") {
            if query.iter().any(|(name, _)| name != "subtitles") {
                return invalid(
                    StatusCode::BAD_REQUEST,
                    "Video Bridge subtitle probe accepts no other parameters",
                );
            }
            (Operation::Subtitles, runtime::SUBTITLE_DEADLINE)
        } else {
            let mode = if has("mode") {
                first("mode").unwrap_or_default()
            } else {
                "frames"
            };
            if !matches!(mode, "frames" | "audio") {
                return invalid(
                    StatusCode::BAD_REQUEST,
                    "Video Bridge broker mode must be frames or audio",
                );
            }
            if mode == "audio" {
                if FRAME_ONLY_KEYS.iter().any(|key| has(key)) {
                    return invalid(
                        StatusCode::BAD_REQUEST,
                        "Video Bridge audio mode does not accept frame parameters",
                    );
                }
                (Operation::Audio, self.timeout)
            } else {
                let Some(count) = parse_frame_count(&query) else {
                    return invalid(
                        StatusCode::BAD_REQUEST,
                        "Video Bridge frame count must be between 1 and 16",
                    );
                };
                let Some(focus) = parse_focus_window(&query) else {
                    return invalid(
                        StatusCode::BAD_REQUEST,
                        "Video Bridge focus window bounds are invalid",
                    );
                };
                let policy = first("samplingPolicy").unwrap_or("uniform");
                (
                    Operation::Frames {
                        count,
                        policy: policy.to_owned(),
                        focus,
                    },
                    self.timeout,
                )
            }
        };
        let input = match read_validated_body(request).await {
            Ok(input) => input,
            Err((status, message)) => return invalid(status, message),
        };
        let work = self.queue.run(input.len(), async {
            match &operation {
                Operation::Frames {
                    count,
                    policy,
                    focus,
                } => self
                    .extractors
                    .frames(&input, *count, policy, *focus)
                    .await
                    .map(|result| json!(result)),
                Operation::Audio => self.extractors.audio(&input).await.map(|r| json!(r)),
                Operation::Subtitles => self.extractors.subtitles(&input).await.map(|result| {
                    let mut value = json!(result);
                    value["fingerprint"] = json!(broker_fingerprint());
                    value
                }),
            }
        });
        tokio::pin!(work);
        let outcome = tokio::select! {
            biased;
            () = abort => return invalid(
                StatusCode::from_u16(499).unwrap_or(StatusCode::BAD_REQUEST),
                "Video extraction was aborted",
            ),
            () = tokio::time::sleep(timeout) => return invalid(
                StatusCode::GATEWAY_TIMEOUT,
                "Video extraction deadline exceeded",
            ),
            outcome = &mut work => outcome,
        };
        match outcome {
            Err(_) => {
                let mut response = invalid(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Video extraction capacity is temporarily unavailable",
                );
                response
                    .headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
                response
            }
            Ok(Err(ExtractError::RuntimeUnavailable(_))) => invalid(
                StatusCode::SERVICE_UNAVAILABLE,
                "Video extraction runtime is unavailable",
            ),
            Ok(Err(ExtractError::DurationExceeded)) => invalid(
                StatusCode::BAD_REQUEST,
                "Video Bridge input exceeds the duration limit",
            ),
            Ok(Err(ExtractError::Failed(_))) => {
                invalid(StatusCode::UNPROCESSABLE_ENTITY, "Video extraction failed")
            }
            Ok(Ok(value)) => (
                StatusCode::OK,
                [(header::CACHE_CONTROL, "no-store")],
                axum::Json(value),
            )
                .into_response(),
        }
    }
}

/// Enforces the input byte budget like the reference: declared length first
/// (413 before the body is read), bounded read, then actual-size and
/// declared-vs-actual checks.
async fn read_validated_body(request: Request) -> Result<Vec<u8>, (StatusCode, &'static str)> {
    const TOO_LARGE: (StatusCode, &str) = (
        StatusCode::PAYLOAD_TOO_LARGE,
        "Video Bridge input exceeds the byte limit",
    );
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .map(|value| value.to_str().ok().and_then(|raw| raw.parse::<i64>().ok()));
    if let Some(declared) = declared
        && !declared.is_some_and(|length| (1..=MAX_INPUT_BYTES as i64).contains(&length))
    {
        return Err(TOO_LARGE);
    }
    let mut stream = request.into_body().into_data_stream();
    let mut input = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                "Video Bridge input could not be read",
            )
        })?;
        input.extend_from_slice(&chunk);
        if input.len() > MAX_INPUT_BYTES {
            return Err(TOO_LARGE);
        }
    }
    if input.is_empty() || declared.is_some_and(|length| length != Some(input.len() as i64)) {
        return Err(TOO_LARGE);
    }
    Ok(input)
}

fn parse_frame_count(query: &[(String, String)]) -> Option<usize> {
    if query.iter().any(|(name, _)| {
        !matches!(
            name.as_str(),
            "mode" | "frames" | "samplingPolicy" | "start" | "end"
        )
    }) {
        return None;
    }
    let raw = &query.iter().find(|(name, _)| name == "frames")?.1;
    if raw.is_empty() || raw.len() > 2 || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let count = raw.parse::<usize>().ok().filter(|v| (1..=16).contains(v))?;
    if let Some((_, policy)) = query.iter().find(|(name, _)| name == "samplingPolicy")
        && !matches!(policy.as_str(), "uniform" | "scene_aware" | "segment_aware")
    {
        return None;
    }
    Some(count)
}

/// Present-but-invalid bounds fail (`None`); an empty value reads as unset.
fn parse_focus_window(query: &[(String, String)]) -> Option<Option<FocusBounds>> {
    let find = |key: &str| query.iter().find(|(name, _)| name == key);
    let (start, end) = (find("start"), find("end"));
    if start.is_none() && end.is_none() {
        return Some(None);
    }
    let parse = |entry: Option<&(String, String)>| -> Option<f64> {
        let Some((_, raw)) = entry else {
            return Some(0.0);
        };
        if raw.is_empty() {
            return Some(0.0);
        }
        raw.parse::<f64>().ok().filter(|value| *value >= 0.0)
    };
    Some(Some(FocusBounds {
        start_seconds: parse(start)?,
        end_seconds: parse(end)?,
    }))
}

fn invalid(status: StatusCode, message: &str) -> Response {
    (
        status,
        axum::Json(
            json!({"error":{"message":message,"type":"invalid_request","code":"invalid_request"}}),
        ),
    )
        .into_response()
}

#[cfg(test)]
#[path = "video_bridge_test.rs"]
mod video_bridge_test;
