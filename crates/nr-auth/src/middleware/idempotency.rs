//! Replays the answer to a duplicated write inside a short window (Go `middleware/idempotency.go`).
//! It runs behind each route group's authentication, and an answer replays only to the same
//! authenticated key on the same method and path.
//!
//! POST and PUT carrying an `Idempotency-Key` (or `X-Request-Id`) run once; a duplicate that
//! arrives while the first is in flight waits for it, and one that arrives after it finished gets
//! the stored answer with `Idempotent-Replay: true`. Streams and oversized bodies are never stored.

use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, header},
    middleware::Next,
    response::Response,
};
use http_body::{Body as HttpBody, Frame, SizeHint};
use std::{
    collections::HashMap,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::sync::watch;

pub const DEFAULT_WINDOW: Duration = Duration::from_secs(5);
pub const MAX_ENTRIES: usize = 4096;
pub const MAX_STORED_BODY: usize = 1 << 20;
pub const WAIT_CEILING: Duration = Duration::from_secs(30);

/// The caller-supplied dedupe key: `Idempotency-Key`, else `X-Request-Id`, trimmed.
pub fn idempotency_key(headers: &HeaderMap) -> String {
    ["idempotency-key", "x-request-id"]
        .iter()
        .filter_map(|name| headers.get(*name))
        .filter_map(|value| value.to_str().ok())
        .map(str::trim)
        .find(|value| !value.is_empty())
        .unwrap_or_default()
        .to_owned()
}

struct Entry {
    status: StatusCode,
    content_type: Option<HeaderValue>,
    body: Vec<u8>,
    expires_at: Instant,
}

type Outcome = Option<Option<Arc<Entry>>>;

#[derive(Default)]
struct StoreInner {
    live: HashMap<String, watch::Receiver<Outcome>>,
    done: HashMap<String, Arc<Entry>>,
}

/// Shared by every request through one [`idempotency`] layer.
#[derive(Clone)]
pub struct IdempotencyState {
    store: Arc<Mutex<StoreInner>>,
    window: Arc<dyn Fn() -> Duration + Send + Sync>,
}

impl IdempotencyState {
    /// `window` is read per request; zero disables deduplication.
    pub fn new(window: impl Fn() -> Duration + Send + Sync + 'static) -> Self {
        Self {
            store: Arc::default(),
            window: Arc::new(window),
        }
    }

    fn lock(&self) -> MutexGuard<'_, StoreInner> {
        self.store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Holds the in-flight claim on a key. Dropping it without [`Claim::finish`] (a crashed handler, a
/// dropped connection) releases waiters with no stored answer.
struct Claim {
    state: IdempotencyState,
    key: String,
    window: Duration,
    publish: watch::Sender<Outcome>,
    settled: bool,
}

impl Claim {
    fn finish(mut self, entry: Option<Entry>) {
        self.settled = true;
        let mut stored = None;
        let mut inner = self.state.lock();
        if let Some(mut entry) = entry {
            let now = Instant::now();
            inner.done.retain(|_, done| now < done.expires_at);
            if inner.done.len() < MAX_ENTRIES {
                entry.expires_at = now + self.window;
                let entry = Arc::new(entry);
                inner.done.insert(self.key.clone(), Arc::clone(&entry));
                stored = Some(entry);
            }
        }
        inner.live.remove(&self.key);
        drop(inner);
        self.publish.send_replace(Some(stored));
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        self.state.lock().live.remove(&self.key);
        self.publish.send_replace(Some(None));
    }
}

fn replay(entry: &Entry) -> Response {
    let mut response = Response::new(Body::from(entry.body.clone()));
    *response.status_mut() = entry.status;
    if let Some(content_type) = &entry.content_type {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type.clone());
    }
    response
        .headers_mut()
        .insert("idempotent-replay", HeaderValue::from_static("true"));
    response
}

/// Copies the body to the client untouched while keeping up to [`MAX_STORED_BODY`] bytes of it;
/// settles the claim when the body ends or is dropped.
struct Recorder {
    inner: Body,
    claim: Option<Claim>,
    status: StatusCode,
    content_type: Option<HeaderValue>,
    stream: bool,
    buffer: Vec<u8>,
    oversize: bool,
    ended: bool,
}

impl Recorder {
    fn settle(&mut self) {
        let Some(claim) = self.claim.take() else {
            return;
        };
        let replayable = self.ended && !self.stream && !self.oversize && !self.buffer.is_empty();
        claim.finish(replayable.then(|| Entry {
            status: self.status,
            content_type: self.content_type.take(),
            body: std::mem::take(&mut self.buffer),
            expires_at: Instant::now(),
        }));
    }
}

impl HttpBody for Recorder {
    type Data = <Body as HttpBody>::Data;
    type Error = <Body as HttpBody>::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = &mut *self;
        let polled = Pin::new(&mut this.inner).poll_frame(cx);
        match &polled {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref()
                    && !this.stream
                    && !this.oversize
                {
                    if this.buffer.len() + data.len() > MAX_STORED_BODY {
                        this.oversize = true;
                        this.buffer = Vec::new();
                    } else {
                        this.buffer.extend_from_slice(data);
                    }
                }
            }
            Poll::Ready(None) => {
                this.ended = true;
                this.settle();
            }
            Poll::Ready(Some(Err(_))) => this.settle(),
            Poll::Pending => {}
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.settle();
    }
}

fn is_event_stream(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains("text/event-stream"))
}

enum Step {
    Replay(Arc<Entry>),
    Wait(watch::Receiver<Outcome>),
    Run(Claim),
}

/// The store decision, taken under the lock and never held across an await.
fn claim_or_replay(state: &IdempotencyState, key: String, window: Duration) -> Step {
    let mut inner = state.lock();
    if let Some(entry) = inner
        .done
        .get(&key)
        .filter(|entry| Instant::now() < entry.expires_at)
    {
        return Step::Replay(Arc::clone(entry));
    }
    if let Some(finished) = inner.live.get(&key) {
        return Step::Wait(finished.clone());
    }
    let (publish, watcher) = watch::channel(None);
    inner.live.insert(key.clone(), watcher);
    Step::Run(Claim {
        state: state.clone(),
        key,
        window,
        publish,
        settled: false,
    })
}

/// What the caller itself sent as its dedupe key. Taken before the server stamps its own
/// `X-Request-Id`, which the authenticated [`idempotency`] layer behind it would mistake for one.
#[derive(Clone)]
pub struct CallerKey(String);

pub async fn capture_caller_key(mut request: Request<Body>, next: Next) -> Response {
    let key = idempotency_key(request.headers());
    request.extensions_mut().insert(CallerKey(key));
    next.run(request).await
}

pub async fn idempotency(
    State(state): State<IdempotencyState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if request.method() != Method::POST && request.method() != Method::PUT {
        return next.run(request).await;
    }
    let key = match request.extensions().get::<CallerKey>() {
        Some(CallerKey(key)) if !key.is_empty() => key.clone(),
        _ => return next.run(request).await,
    };
    let window = (state.window)();
    if window.is_zero() {
        return next.run(request).await;
    }
    // An answer belongs to the key that earned it, on the route it was asked of; a caller
    // that only knows or collides with the id never reads another's.
    // A signed-in client is its own owner too, never the operator's "".
    let owner = match request.extensions().get::<crate::client_routes::Principal>() {
        Some(crate::client_routes::Principal::Client(session)) => &session.key_id,
        _ => request
            .extensions()
            .get::<crate::AuthenticatedApiKey>()
            .map_or("", |key| key.0.id.as_str()),
    };
    let key = format!("{owner}\n{}\n{}\n{key}", request.method(), request.uri().path());

    let claim = match claim_or_replay(&state, key, window) {
        Step::Replay(entry) => return replay(&entry),
        Step::Wait(mut finished) => {
            // The `watch::Ref` guard is not `Send`; copy the entry out before awaiting again.
            let entry = match tokio::time::timeout(WAIT_CEILING, finished.wait_for(Option::is_some))
                .await
            {
                Ok(Ok(outcome)) => (*outcome).clone().flatten(),
                _ => None,
            };
            if let Some(entry) = entry.filter(|entry| Instant::now() < entry.expires_at) {
                return replay(&entry);
            }
            return next.run(request).await;
        }
        Step::Run(claim) => claim,
    };

    let response = next.run(request).await;
    let (parts, body) = response.into_parts();
    let recorder = Recorder {
        inner: body,
        claim: Some(claim),
        status: parts.status,
        content_type: parts.headers.get(header::CONTENT_TYPE).cloned(),
        stream: is_event_stream(&parts.headers),
        buffer: Vec::new(),
        oversize: false,
        ended: false,
    };
    Response::from_parts(parts, Body::new(recorder))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, middleware::from_fn_with_state, routing::any};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    fn window_5s() -> Duration {
        DEFAULT_WINDOW
    }

    fn app<H, T>(state: IdempotencyState, handler: H) -> Router
    where
        H: axum::handler::Handler<T, ()>,
        T: 'static,
    {
        Router::new()
            .fallback(any(handler))
            .layer(from_fn_with_state(state, idempotency))
            .layer(axum::middleware::from_fn(capture_caller_key))
    }

    fn post(key: Option<&str>, request_id: Option<&str>, body: &str) -> Request<Body> {
        let mut builder = Request::post("/v1/chat/completions");
        if let Some(key) = key {
            builder = builder.header("idempotency-key", key);
        }
        if let Some(id) = request_id {
            builder = builder.header("x-request-id", id);
        }
        builder.body(Body::from(body.to_owned())).unwrap()
    }

    async fn run(router: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, String) {
        let response = router.clone().oneshot(request).await.unwrap();
        let (status, headers) = (response.status(), response.headers().clone());
        let body = axum::body::to_bytes(response.into_body(), 4 << 20)
            .await
            .unwrap();
        (status, headers, String::from_utf8_lossy(&body).into_owned())
    }

    fn counting<F>(
        calls: &Arc<AtomicUsize>,
        respond: F,
    ) -> impl Fn() -> std::future::Ready<Response> + Clone + Send + Sync + 'static
    where
        F: Fn() -> Response + Clone + Send + Sync + 'static,
    {
        let calls = Arc::clone(calls);
        move || {
            calls.fetch_add(1, Ordering::SeqCst);
            std::future::ready(respond())
        }
    }

    fn json_created() -> Response {
        let mut response = Response::new(Body::from(r#"{"ok":true}"#));
        *response.status_mut() = StatusCode::CREATED;
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        response
    }

    // go: internal/middleware/idempotency_test.go::TestIdempotencyKeyDeduplicatesWrites
    #[tokio::test]
    async fn the_key_deduplicates_writes() {
        let calls = Arc::new(AtomicUsize::new(0));
        let router = app(
            IdempotencyState::new(window_5s),
            counting(&calls, json_created),
        );
        let (status, headers, _) = run(&router, post(Some("key-1"), None, "{}")).await;
        assert_eq!(status, StatusCode::CREATED);
        assert!(
            headers.get("idempotent-replay").is_none(),
            "first write must not be a replay"
        );
        let (status, headers, body) = run(&router, post(Some("key-1"), None, "{}")).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body, r#"{"ok":true}"#, "the first response verbatim");
        assert_eq!(headers["idempotent-replay"], "true");
        assert_eq!(headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "handler runs");
    }

    // go: internal/middleware/idempotency_test.go::TestIdempotencyKeyHeaderPrecedence
    #[test]
    fn key_header_precedence() {
        let headers = |pairs: &[(&str, &str)]| {
            let mut map = HeaderMap::new();
            for (name, value) in pairs {
                map.insert(
                    axum::http::HeaderName::try_from(*name).unwrap(),
                    HeaderValue::from_str(value).unwrap(),
                );
            }
            map
        };
        assert_eq!(
            idempotency_key(&headers(&[
                ("idempotency-key", "idem"),
                ("x-request-id", "req")
            ])),
            "idem",
            "idempotency key wins over request id"
        );
        assert_eq!(idempotency_key(&headers(&[("x-request-id", "req")])), "req");
        assert_eq!(idempotency_key(&headers(&[])), "");
        assert_eq!(
            idempotency_key(&headers(&[
                ("idempotency-key", "  "),
                ("x-request-id", " req ")
            ])),
            "req",
            "a blank key falls back and values are trimmed"
        );
    }

    // go: internal/middleware/idempotency_test.go::TestIdempotencyIgnoresReads
    #[tokio::test]
    async fn reads_are_never_deduplicated() {
        let calls = Arc::new(AtomicUsize::new(0));
        let router = app(
            IdempotencyState::new(window_5s),
            counting(&calls, || StatusCode::OK.into_response_for_test()),
        );
        for _ in 0..2 {
            let request = Request::get("/v1/models")
                .header("idempotency-key", "read-key")
                .body(Body::empty())
                .unwrap();
            run(&router, request).await;
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "a read must never be deduplicated"
        );
    }

    trait IntoResponseForTest {
        fn into_response_for_test(self) -> Response;
    }

    impl IntoResponseForTest for StatusCode {
        fn into_response_for_test(self) -> Response {
            let mut response = Response::new(Body::from("x"));
            *response.status_mut() = self;
            response
        }
    }

    fn plain(body: &'static str) -> impl Fn() -> Response + Clone + Send + Sync + 'static {
        move || Response::new(Body::from(body))
    }

    // go: internal/middleware/idempotency_test.go::TestIdempotencyWindowExpiry
    #[tokio::test]
    async fn the_window_closes() {
        let calls = Arc::new(AtomicUsize::new(0));
        let router = app(
            IdempotencyState::new(|| Duration::from_millis(20)),
            counting(&calls, plain("x")),
        );
        run(&router, post(Some("expiry"), None, "{}")).await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        run(&router, post(Some("expiry"), None, "{}")).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "handler runs after the window closed"
        );
    }

    // go: internal/middleware/idempotency_test.go::TestIdempotencyStreamNotStored
    #[tokio::test]
    async fn streams_are_not_stored() {
        let calls = Arc::new(AtomicUsize::new(0));
        let sse = || {
            let mut response = Response::new(Body::from("data: {}\n\n"));
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/event-stream"),
            );
            response
        };
        let router = app(IdempotencyState::new(window_5s), counting(&calls, sse));
        let (_, _, first) = run(
            &router,
            post(Some("stream-key"), None, r#"{"stream":true}"#),
        )
        .await;
        let (_, headers, _) = run(
            &router,
            post(Some("stream-key"), None, r#"{"stream":true}"#),
        )
        .await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "a stream must not be stored for replay"
        );
        assert!(headers.get("idempotent-replay").is_none());
        assert_eq!(first, "data: {}\n\n", "the handler's own output");
    }

    // go: internal/middleware/idempotency_test.go::TestIdempotencyOversizeNotStored
    #[tokio::test]
    async fn oversize_bodies_are_not_stored() {
        let calls = Arc::new(AtomicUsize::new(0));
        let big = || Response::new(Body::from("a".repeat(MAX_STORED_BODY + 1)));
        let router = app(IdempotencyState::new(window_5s), counting(&calls, big));
        run(&router, post(Some("big"), None, "{}")).await;
        run(&router, post(Some("big"), None, "{}")).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "an unstorable response runs again"
        );
    }

    // go: internal/middleware/idempotency_test.go::TestIdempotencyZeroWindowDisables
    #[tokio::test]
    async fn a_zero_window_disables() {
        let calls = Arc::new(AtomicUsize::new(0));
        let router = app(
            IdempotencyState::new(|| Duration::ZERO),
            counting(&calls, plain("x")),
        );
        run(&router, post(Some("off"), None, "{}")).await;
        run(&router, post(Some("off"), None, "{}")).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2, "window disabled");
    }

    // go: internal/middleware/idempotency_test.go::TestIdempotencyFailureStatusReplayed
    #[tokio::test]
    async fn a_failure_status_is_replayed() {
        let calls = Arc::new(AtomicUsize::new(0));
        let limited = || {
            let mut response = Response::new(Body::from(r#"{"error":"rate limited"}"#));
            *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
            response
        };
        let router = app(IdempotencyState::new(window_5s), counting(&calls, limited));
        let (first, ..) = run(&router, post(Some("fail"), None, "{}")).await;
        let (second, ..) = run(&router, post(Some("fail"), None, "{}")).await;
        assert_eq!(
            (first, second),
            (StatusCode::TOO_MANY_REQUESTS, StatusCode::TOO_MANY_REQUESTS)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    // go: internal/middleware/idempotency_test.go::TestIdempotencyPanicReleasesTheGate
    #[tokio::test]
    async fn a_crashed_write_releases_the_gate() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let router = app(
            IdempotencyState::new(|| Duration::from_secs(60)),
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
                async { panic!("upstream exploded") }
            },
        );
        let crashed = {
            let router = router.clone();
            tokio::spawn(async move { router.oneshot(post(Some("crash"), None, "{}")).await })
        };
        assert!(crashed.await.is_err(), "the handler panic must surface");
        let second = tokio::time::timeout(Duration::from_secs(5), {
            let router = router.clone();
            tokio::spawn(async move { router.oneshot(post(Some("crash"), None, "{}")).await })
        })
        .await
        .expect("the duplicate waited on a crashed write: the gate was not released");
        assert!(
            second.is_err(),
            "the duplicate runs fresh (and crashes) instead of replaying"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    // go: internal/middleware/idempotency_test.go::TestIdempotencyInFlightDuplicateWaits
    #[tokio::test]
    async fn an_in_flight_duplicate_waits_for_the_first() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let router = app(
            IdempotencyState::new(|| Duration::from_secs(1)),
            move || {
                let first = counter.fetch_add(1, Ordering::SeqCst) == 0;
                async move {
                    if first {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                    }
                    "done"
                }
            },
        );
        let first = {
            let router = router.clone();
            tokio::spawn(async move { run(&router, post(Some("inflight"), None, "{}")).await })
        };
        tokio::time::sleep(Duration::from_millis(10)).await;
        let (_, headers, body) = run(&router, post(Some("inflight"), None, "{}")).await;
        first.await.unwrap();
        assert_eq!(body, "done", "the first write's answer");
        assert_eq!(headers["idempotent-replay"], "true");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "the duplicate must not call the provider again"
        );
    }
}
