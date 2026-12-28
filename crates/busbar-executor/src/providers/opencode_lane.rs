//! Shared plumbing of the OpenCode lanes (Go `opencode_retry.go`, `opencode_retry_cooldown.go`,
//! `opencode_first_event.go`): the gate's refusal vocabulary, the single direct replay, the
//! overload backoff, the spent-session rotation and the first-event gate.

use std::{
    cell::Cell,
    pin::Pin,
    time::{Duration, Instant},
};

use bytes::Bytes;
use futures::{Stream, StreamExt};
use http::HeaderMap;
use tokio_util::sync::CancellationToken;

/// Go `constants.UpstreamErrLimit`: 1MB cap for upstream error body reads.
pub(crate) const UPSTREAM_ERR_LIMIT: usize = 1 << 20;

pub(crate) type RawStream = Pin<Box<dyn Stream<Item = Result<Bytes, String>> + Send>>;

/// Go `proxy.UpstreamError`: the status the fallback layer acts on, plus the body and headers
/// (Retry-After lives only there).
#[derive(Clone, Debug)]
pub(crate) struct UpstreamError {
    pub status: u16,
    pub body: Bytes,
    #[allow(dead_code)] // Retry-After lives only here; read by the fallback layer
    pub headers: HeaderMap,
    /// Produced locally (the credential was never used), so it must not cool an account.
    #[allow(dead_code)]
    pub local: bool,
}

impl UpstreamError {
    pub(crate) fn new(status: u16, body: impl Into<Bytes>) -> Self {
        Self {
            status,
            body: body.into(),
            headers: HeaderMap::new(),
            local: false,
        }
    }
}

/// An upstream answer whose body has not been read yet (Go `*http.Response`).
pub(crate) struct LaneResponse {
    pub status: u16,
    pub headers: HeaderMap,
    pub body: RawStream,
}

impl LaneResponse {
    pub(crate) fn from_reqwest(response: reqwest::Response) -> Self {
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let body = Box::pin(
            response
                .bytes_stream()
                .map(|chunk| chunk.map_err(|error| error.to_string())),
        );
        Self {
            status,
            headers,
            body,
        }
    }
}

#[derive(Debug)]
pub(crate) enum LaneError {
    Upstream(UpstreamError),
    Other(busbar_core::Error),
}

impl LaneError {
    pub(crate) fn upstream(&self) -> Option<&UpstreamError> {
        match self {
            Self::Upstream(error) => Some(error),
            Self::Other(_) => None,
        }
    }
}

impl From<LaneError> for busbar_core::Error {
    fn from(error: LaneError) -> Self {
        match error {
            LaneError::Upstream(upstream) => Self::Upstream {
                status: upstream.status,
                body: String::from_utf8_lossy(&upstream.body).into_owned(),
            },
            LaneError::Other(other) => other,
        }
    }
}

impl From<UpstreamError> for LaneError {
    fn from(error: UpstreamError) -> Self {
        Self::Upstream(error)
    }
}

impl From<busbar_core::Error> for LaneError {
    fn from(error: busbar_core::Error) -> Self {
        Self::Other(error)
    }
}

/// The caller's context: cancellation (Go `ctx.Done()`) and the strict-proxy verdict
/// (`proxy.StrictProxy(ctx)`).
#[derive(Clone, Default)]
pub(crate) struct LaneCtx {
    pub cancel: CancellationToken,
    pub strict_proxy: bool,
}

/// Go `openCodeRetryDelay`: short enough that a waiting caller does not notice it, long enough
/// that the repeat is not issued into the same instant as the refusal.
pub(crate) const RETRY_DELAY: Duration = Duration::from_millis(200);
/// Go `openCodeRefusalToken`: matched as a token because the prose has been reworded before.
const REFUSAL_TOKEN: &[u8] = b"FreeTierError";
const USAGE_LIMIT_TOKEN: &[u8] = b"FreeUsageLimitError";
const OVERLOAD_TOKEN: &str = "overloaded";
/// Go `openCodeOverloadAttempts`: first try plus retries; the schedule covers ~20 s of bursts.
pub(crate) const OVERLOAD_ATTEMPTS: u32 = 8;

const ABUSE_PHRASES: [&str; 3] = [
    "detected abusive traffic",
    "abuse traffic",
    "abuse of traffic",
];
const NETWORK_ABUSE_PAIR: [&str; 2] = ["free models aren't available", "from your current network"];

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    needle.is_empty()
        || haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// Go `containsFoldASCII`: allocation-free, because the body may be the whole 1 MiB cap.
fn contains_fold(haystack: &[u8], needle: &str) -> bool {
    let needle = needle.as_bytes();
    needle.is_empty()
        || haystack
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
}

/// Go `isOpenCodeRefusal`: the gate refusing this request, as opposed to a genuine account,
/// quota or auth error. Only this refusal is retried.
pub(crate) fn is_refusal(error: Option<&UpstreamError>) -> bool {
    error.is_some_and(|error| error.status == 403 && contains(&error.body, REFUSAL_TOKEN))
}

/// Go `isOpenCodeTerminalRefusal`: the egress-level abuse flag, which no client-side change
/// can clear. The phrase list is deliberately narrow: a bare "abuse" match would make any body
/// mentioning "anti-abuse" terminal and discard a legitimate recovery.
pub(crate) fn is_terminal_refusal(error: Option<&UpstreamError>) -> bool {
    let Some(error) = error.filter(|error| is_refusal(Some(error))) else {
        return false;
    };
    ABUSE_PHRASES
        .iter()
        .any(|phrase| contains_fold(&error.body, phrase))
        || (contains_fold(&error.body, NETWORK_ABUSE_PAIR[0])
            && contains_fold(&error.body, NETWORK_ABUSE_PAIR[1]))
}

/// Go `isOpencodeUsageLimit`: the budget of the upstream session the request traveled on is
/// spent, as opposed to a per-egress or per-key rate limit no session change cures.
pub(crate) fn is_usage_limit(error: Option<&UpstreamError>) -> bool {
    error.is_some_and(|error| error.status == 429 && contains(&error.body, USAGE_LIMIT_TOKEN))
}

/// Go `isOpenCodeOverload`: the transient 429 the official CLI retries.
pub(crate) fn is_overload(error: Option<&UpstreamError>) -> bool {
    error.is_some_and(|error| error.status == 429 && contains_fold(&error.body, OVERLOAD_TOKEN))
}

/// Go `isOpenCodeSpentSession`: a 403 or non-overload 429 means the session the request traveled
/// on is spent or flagged, so the caller must drop it (#5559).
pub(crate) fn is_spent_session(error: Option<&UpstreamError>) -> bool {
    error.is_some_and(|error| {
        error.status == 403 || (error.status == 429 && !is_overload(Some(error)))
    })
}

/// Reads at most `limit` bytes of a body.
pub(crate) async fn read_capped(body: &mut RawStream, limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(Ok(chunk)) = body.next().await {
        out.extend_from_slice(&chunk);
        if out.len() >= limit {
            out.truncate(limit);
            break;
        }
    }
    out
}

/// Go `refusedResponseToError`: moves a gate answer (403/429) from the response position into
/// the error position, with its headers (a spent allowance announces its reset in Retry-After).
pub(crate) async fn refused_response_to_error(
    mut response: LaneResponse,
) -> Result<LaneResponse, UpstreamError> {
    if response.status != 403 && response.status != 429 {
        return Ok(response);
    }
    let body = read_capped(&mut response.body, UPSTREAM_ERR_LIMIT).await;
    Err(UpstreamError {
        status: response.status,
        body: body.into(),
        headers: response.headers,
        local: false,
    })
}

// ---- retry cooldown (Go opencode_retry_cooldown.go) ----

/// How long a refusal suppresses the replay after a full-shape retry was itself refused.
const RETRY_COOLDOWN: Duration = Duration::from_secs(30);

thread_local! {
    static COOLDOWN_OVERRIDE: Cell<Option<Duration>> = const { Cell::new(None) };
    static OVERLOAD_BASE_OVERRIDE: Cell<Option<Duration>> = const { Cell::new(None) };
    static OVERLOAD_MAX_OVERRIDE: Cell<Option<Duration>> = const { Cell::new(None) };
}

fn retry_cooldown() -> Duration {
    COOLDOWN_OVERRIDE.with(Cell::get).unwrap_or(RETRY_COOLDOWN)
}

fn overload_base_delay() -> Duration {
    OVERLOAD_BASE_OVERRIDE
        .with(Cell::get)
        .unwrap_or(Duration::from_millis(800))
}

fn overload_max_delay() -> Duration {
    OVERLOAD_MAX_OVERRIDE
        .with(Cell::get)
        .unwrap_or(Duration::from_secs(4))
}

#[cfg(not(test))]
static REFUSED_UNTIL_GLOBAL: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

#[cfg(test)]
thread_local! {
    static REFUSED_UNTIL: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn refused_until() -> Option<Instant> {
    #[cfg(test)]
    {
        REFUSED_UNTIL.with(Cell::get)
    }
    #[cfg(not(test))]
    {
        *REFUSED_UNTIL_GLOBAL
            .lock()
            .expect("OpenCode cooldown mutex poisoned")
    }
}

fn set_refused_until(value: Instant) {
    #[cfg(test)]
    REFUSED_UNTIL.with(|cell| cell.set(Some(value)));
    #[cfg(not(test))]
    {
        *REFUSED_UNTIL_GLOBAL
            .lock()
            .expect("OpenCode cooldown mutex poisoned") = Some(value);
    }
}

/// Go `openCodeRetryCoolingDown`: expiry is lazy (checked on read), so no task runs for this.
pub(crate) fn retry_cooling_down(now: Instant) -> bool {
    refused_until().is_some_and(|until| now < until)
}

/// Go `noteOpenCodeRetryRefused`: starts the cooldown window. It extends an existing window
/// rather than shortening it, so concurrent refusals cannot race the deadline backwards.
pub(crate) fn note_retry_refused(now: Instant) {
    let until = now + retry_cooldown();
    if refused_until().is_none_or(|current| until > current) {
        set_refused_until(until);
    }
}

fn note_refused_replay(error: &LaneError) {
    if is_refusal(error.upstream()) {
        note_retry_refused(Instant::now());
    }
}

/// Go `forwardOpenCode`: issues the request and returns the settled result, performing the
/// single retry and nothing more. The repeat goes out over `send_direct`, a DIRECT egress: the
/// refusal is the gate declining this address, so a replay through the same proxy repeats it.
pub(crate) async fn forward_open_code<S, SF, D, DF>(
    ctx: &LaneCtx,
    send: &S,
    send_direct: &D,
) -> Result<LaneResponse, LaneError>
where
    S: Fn() -> SF,
    SF: Future<Output = Result<LaneResponse, LaneError>>,
    D: Fn() -> DF,
    DF: Future<Output = Result<LaneResponse, LaneError>>,
{
    let refused = match send().await {
        Ok(response) => match refused_response_to_error(response).await {
            Ok(response) => return Ok(response),
            // The response is consumed; the refusal now lives in the error position.
            Err(refusal) => LaneError::Upstream(refusal),
        },
        Err(error) => error,
    };
    let refusal = match &refused {
        LaneError::Upstream(error) if is_refusal(Some(error)) => error.clone(),
        _ => return Err(refused),
    };
    // The egress-level abuse flag is terminal: no header, session or body change clears it, so
    // a replay only extends the penalty. Answer before the strict-proxy check and the sleep.
    if is_terminal_refusal(Some(&refusal)) || ctx.strict_proxy {
        return Err(refused);
    }
    // A replay that was itself refused says this egress is out, not that the request shape was
    // stale; replaying again within the cooldown cannot succeed.
    if retry_cooling_down(Instant::now()) {
        return Err(LaneError::Upstream(refusal));
    }
    tokio::select! {
        // The caller went away: report the refusal rather than sleep for a retry nobody awaits.
        () = ctx.cancel.cancelled() => return Err(LaneError::Upstream(refusal)),
        () = tokio::time::sleep(RETRY_DELAY) => {}
    }
    match send_direct().await {
        // The replay failed too: the gate's refusal is the actionable answer.
        Err(error) => {
            note_refused_replay(&error);
            Err(LaneError::Upstream(refusal))
        }
        Ok(response) => match refused_response_to_error(response).await {
            Err(replay) => {
                note_refused_replay(&LaneError::Upstream(replay));
                Err(LaneError::Upstream(refusal))
            }
            Ok(response) => Ok(response),
        },
    }
}

/// Go `sleepOpenCode`: false when the context ended first.
pub(crate) async fn sleep_open_code(ctx: &LaneCtx, delay: Duration) -> bool {
    tokio::select! {
        () = ctx.cancel.cancelled() => false,
        () = tokio::time::sleep(delay) => true,
    }
}

/// Go `forwardOpenCodeRotating`: the forward plus the two recoveries the free tier needs.
///
/// * Transient load shedding: the lane answers 429 "overloaded" once it is busy and the
///   official CLI retries that; only that wording is retried, so a quota 429 is reported at once.
/// * A spent session: quota is accounted per upstream session, and the CLI recovers by opening a
///   fresh one. Every router-minted stable session carries a rotation hook; a client-supplied
///   session travels with `rotate == None` and is never swapped behind its back.
///
/// A 403 or non-overload 429 also drops the stable session (#5559). Each recovery is bounded:
/// the overload backoff covers [`OVERLOAD_ATTEMPTS`] attempts, the rotation runs once.
pub(crate) async fn forward_rotating<S, SF, D, DF>(
    ctx: &LaneCtx,
    send: &S,
    send_direct: &D,
    rotate: Option<&(dyn Fn() + Sync)>,
    drop_session: Option<&(dyn Fn() + Sync)>,
) -> Result<LaneResponse, LaneError>
where
    S: Fn() -> SF,
    SF: Future<Output = Result<LaneResponse, LaneError>>,
    D: Fn() -> DF,
    DF: Future<Output = Result<LaneResponse, LaneError>>,
{
    let mut attempt = 1u32;
    loop {
        let error = match forward_open_code(ctx, send, send_direct).await {
            Ok(response) => return Ok(response),
            Err(error) => error,
        };
        let Some(upstream) = error.upstream().cloned() else {
            return Err(error);
        };
        if is_spent_session(Some(&upstream))
            && let Some(drop_session) = drop_session
        {
            drop_session();
        }
        if is_overload(Some(&upstream)) && attempt < OVERLOAD_ATTEMPTS {
            let delay = (overload_base_delay() * attempt).min(overload_max_delay());
            tracing::debug!(target: "opencode", attempt, max_attempts = OVERLOAD_ATTEMPTS, ?delay, "free lane overloaded, retrying with backoff");
            if !sleep_open_code(ctx, delay).await {
                return Err(LaneError::Upstream(upstream));
            }
            attempt += 1;
            continue;
        }
        if let Some(rotate) = rotate
            && is_usage_limit(Some(&upstream))
        {
            tracing::warn!(target: "opencode", attempt, "free session budget spent, rotating session and replaying once");
            rotate();
            return match forward_open_code(ctx, send, send_direct).await {
                Ok(response) => {
                    tracing::info!(target: "opencode", attempt, "free session rotation recovered the request");
                    Ok(response)
                }
                Err(replay) => {
                    // A fresh session refused too: upstream accounts the allowance per egress as
                    // well as per session, so name which one this is.
                    if is_usage_limit(replay.upstream()) {
                        tracing::warn!(target: "opencode", class = "egress_quota", attempt, "free egress quota exhausted; a fresh session was also refused");
                    } else {
                        tracing::warn!(target: "opencode", class = "replay_failed", attempt, "free session rotation replay failed");
                    }
                    Err(replay)
                }
            };
        }
        return Err(error);
    }
}

// ---- first-event gate (Go opencode_first_event.go) ----

/// Go `openCodeFirstEventTimeout`: well inside a caller's patience but long enough to clear a
/// slow model's think-before-first-token delay.
pub(crate) const FIRST_EVENT_TIMEOUT: Duration = Duration::from_secs(20);

pub(crate) const PRELUDE_TOO_LARGE: &str = "opencode: first-event prelude exceeded 1048576 bytes";

/// Go `openCodeFrameComplete`: a `data:` line followed by the blank line that ends the frame.
pub(crate) fn frame_complete(head: &[u8]) -> bool {
    head.windows(5)
        .position(|window| window == b"data:")
        .is_some_and(|index| contains(&head[index..], b"\n\n"))
}

/// Go `openCodeInBandRefusal`: lifts a gate refusal out of the prelude, with the status the
/// token implies, not the one the HTTP response carried (it said 200).
pub(crate) fn in_band_refusal(head: &[u8]) -> Option<UpstreamError> {
    if contains(head, USAGE_LIMIT_TOKEN) {
        Some(UpstreamError::new(429, Bytes::copy_from_slice(head)))
    } else if contains(head, REFUSAL_TOKEN) {
        Some(UpstreamError::new(403, Bytes::copy_from_slice(head)))
    } else {
        None
    }
}

/// Go `readFirstOpenCodeFrame`: accumulates bytes until one data frame is complete, the prelude
/// cap is hit, or the reader fails.
pub(crate) async fn read_first_frame(body: &mut RawStream) -> Result<Vec<u8>, String> {
    let mut head = Vec::with_capacity(4096);
    loop {
        match body.next().await {
            Some(Ok(chunk)) => {
                head.extend_from_slice(&chunk);
                if frame_complete(&head) {
                    return Ok(head);
                }
                if head.len() >= UPSTREAM_ERR_LIMIT {
                    return Err(PRELUDE_TOO_LARGE.to_owned());
                }
            }
            // A stream that ends before its first complete frame is a failure, not a short success.
            None => return Err("opencode: first event: EOF".to_owned()),
            Some(Err(error)) => return Err(format!("opencode: first event: {error}")),
        }
    }
}

/// Go `awaitOpenCodeFirstEvent`: reads up to the first complete SSE data frame and returns a
/// stream replaying those bytes ahead of the live one. The free-tier gate sometimes answers a
/// refusal inside a 200 frame, or stalls before its first one; once the head is on the wire no
/// failover is possible, so this runs before the response is committed. Only an event stream has
/// frames to wait for; a JSON answer to a streamed request is handed back as is.
pub(crate) async fn await_first_event(
    ctx: &LaneCtx,
    headers: &HeaderMap,
    mut body: RawStream,
    timeout: Duration,
) -> Result<RawStream, LaneError> {
    let event_stream = headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("text/event-stream"));
    if !event_stream {
        return Ok(body);
    }
    let timeout = if timeout.is_zero() {
        FIRST_EVENT_TIMEOUT
    } else {
        timeout
    };
    let idle = crate::stall::resolve_stall_timeout();
    let head = tokio::select! {
        () = ctx.cancel.cancelled() => return Err(LaneError::Other(busbar_core::Error::Transport("opencode: first event: request cancelled".into()))),
        result = tokio::time::timeout(timeout, read_first_frame(&mut body)) => match result {
            Err(_) => return Err(LaneError::Other(busbar_core::Error::Transport("opencode: first event: stream stall timeout".into()))),
            Ok(Err(error)) => return Err(LaneError::Other(busbar_core::Error::Transport(error))),
            Ok(Ok(head)) => head,
        },
    };
    if let Some(refusal) = in_band_refusal(&head) {
        return Err(LaneError::Upstream(refusal));
    }
    let cancel = ctx.cancel.clone();
    Ok(Box::pin(async_stream::stream! {
        yield Ok(Bytes::from(head));
        let mut body = body;
        loop {
            tokio::select! {
                () = cancel.cancelled() => { yield Err("request cancelled".to_owned()); return; }
                next = tokio::time::timeout(idle, body.next()) => match next {
                    Err(_) => { yield Err("stream stall timeout".to_owned()); return; }
                    Ok(None) => return,
                    Ok(Some(chunk)) => yield chunk,
                },
            }
        }
    }))
}

/// Test seams: the cooldown and the backoff are process-global in Go and reset per test. Tests
/// keep them on their own thread instead so parallel tests cannot leak a window into each other.
#[cfg(test)]
pub(crate) mod seams {
    use super::*;

    pub(crate) fn set_cooldown(value: Option<Duration>) {
        COOLDOWN_OVERRIDE.with(|cell| cell.set(value));
    }

    pub(crate) fn set_overload_delays(base: Option<Duration>, max: Option<Duration>) {
        OVERLOAD_BASE_OVERRIDE.with(|cell| cell.set(base));
        OVERLOAD_MAX_OVERRIDE.with(|cell| cell.set(max));
    }

    pub(crate) fn set_refused_until(value: Option<Instant>) {
        super::REFUSED_UNTIL.with(|cell| cell.set(value));
    }
}
