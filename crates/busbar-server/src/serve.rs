use std::{
    convert::Infallible,
    future::Future,
    io,
    net::SocketAddr,
    pin::{Pin, pin},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use axum::{
    body::{Body, Bytes},
    extract::{ConnectInfo, Request},
    response::Response,
};
use hyper::{
    StatusCode,
    body::{Body as HttpBody, Frame, Incoming, SizeHint},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    time::Sleep,
};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

use crate::{AppState, routes::try_build_router};

/// Go `serverReadHeaderTimeout`, `serverIdleTimeout`, `serverMaxHeaderBytes`. There is no write
/// deadline on purpose: an SSE stream may idle for the stall timeout and a deadline would cut it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectionLimits {
    /// How long a client may take to deliver one request head, counted from its first byte (or from
    /// the connect, for the first request of a connection).
    pub read_header_timeout: Duration,
    /// How long a keep-alive connection may wait for its next request.
    pub idle_timeout: Duration,
    pub max_header_bytes: usize,
    /// How long requests in flight may still run after a stop. New ones are refused meanwhile, so one
    /// long stream must not keep the gateway down until the service manager kills it.
    pub drain_timeout: Duration,
}

impl Default for ConnectionLimits {
    fn default() -> Self {
        Self {
            read_header_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(120),
            max_header_bytes: 1 << 20,
            drain_timeout: Duration::from_secs(10),
        }
    }
}

pub async fn serve(state: AppState) -> anyhow::Result<()> {
    let mut stop = state.shutdown.subscribe();
    let draining = state.draining.clone();
    let usage_writer = state.chat.usage_writer.clone();
    let listener = TcpListener::bind((state.config.bind_host(), state.config.port)).await?;
    serve_with_limits(
        listener,
        try_build_router(state).map_err(anyhow::Error::msg)?,
        ConnectionLimits::default(),
        async move {
            if !draining.load(Ordering::SeqCst) {
                let _ = stop.recv().await;
            }
        },
    )
    .await?;
    // Live streams end on the same signal, outside any HTTP connection, and write their rows then.
    let _ = tokio::time::timeout(Duration::from_secs(5), busbar_api::media::live_streams_closed()).await;
    let _ =
        tokio::task::spawn_blocking(move || usage_writer.flush(std::time::Duration::from_secs(5)))
            .await;
    Ok(())
}

/// Serves `app` on `listener` until `stop` resolves, then stops accepting and lets every request in
/// flight finish within `limits.drain_timeout`. Replaces `axum::serve`, which exposes none of the hyper limits.
pub async fn serve_with_limits<S>(
    listener: TcpListener,
    app: S,
    limits: ConnectionLimits,
    stop: impl Future<Output = ()>,
) -> io::Result<()>
where
    S: tower::Service<Request, Response = Response, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send,
{
    let mut stop = pin!(stop);
    let quit = CancellationToken::new();
    let mut connections = tokio::task::JoinSet::new();
    loop {
        let (stream, peer) = tokio::select! {
            () = &mut stop => break,
            accepted = listener.accept() => match accepted {
                Ok(accepted) => accepted,
                Err(error) => {
                    if !matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset
                    ) {
                        // Out of descriptors and the like: back off instead of spinning.
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    continue;
                }
            },
        };
        while connections.try_join_next().is_some() {}
        connections.spawn(serve_connection(stream, peer, app.clone(), limits, quit.clone()));
    }
    drop(listener);
    quit.cancel();
    let drained = async { while connections.join_next().await.is_some() {} };
    if tokio::time::timeout(limits.drain_timeout, drained).await.is_err() {
        connections.shutdown().await;
    }
    Ok(())
}

async fn serve_connection<S>(
    stream: TcpStream,
    peer: SocketAddr,
    app: S,
    limits: ConnectionLimits,
    quit: CancellationToken,
) where
    S: tower::Service<Request, Response = Response, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send,
{
    // Replies go out in several small writes (head, chunks, end). Nagle would hold each one until
    // the client's delayed ACK, about 40 ms, or one round trip on a remote link.
    let _ = stream.set_nodelay(true);
    let shared = Arc::new(Dispatch::default());
    let io = TokioIo::new(HeadGuard::new(stream, shared.clone(), limits.read_header_timeout));
    let service = service_fn(move |request: hyper::Request<Incoming>| {
        let app = app.clone();
        let shared = shared.clone();
        async move {
            shared.started.fetch_add(1, Ordering::SeqCst);
            shared.in_flight.fetch_add(1, Ordering::SeqCst);
            let mut slot = InFlight { shared, counted: true };
            let mut request = request.map(Body::new);
            request.extensions_mut().insert(ConnectInfo(peer));
            let response = app.oneshot(request).await.unwrap_or_else(|never| match never {});
            let (parts, body) = response.into_parts();
            if parts.status == StatusCode::SWITCHING_PROTOCOLS {
                // The socket now belongs to the upgraded protocol, which has no request heads.
                slot.counted = false;
            }
            Ok::<_, Infallible>(hyper::Response::from_parts(parts, Held { body, _slot: slot }))
        }
    });
    // hyper's header timer also runs while a keep-alive connection waits, so it carries the idle
    // limit; the stricter slow-head limit is `HeadGuard`.
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(limits.idle_timeout)
        .max_buf_size(limits.max_header_bytes)
        .serve_connection(io, service)
        .with_upgrades();
    let mut connection = pin!(connection);
    tokio::select! {
        _ = connection.as_mut() => return,
        () = quit.cancelled() => connection.as_mut().graceful_shutdown(),
    }
    let _ = connection.await;
}

#[derive(Default)]
struct Dispatch {
    /// Requests handed to the router so far on this connection.
    started: AtomicUsize,
    /// Requests whose response (body included) is still being produced or sent.
    in_flight: AtomicUsize,
}

struct InFlight {
    shared: Arc<Dispatch>,
    counted: bool,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        if self.counted {
            self.shared.in_flight.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Response body that keeps its request counted as in flight until the body is dropped.
struct Held {
    body: Body,
    _slot: InFlight,
}

impl HttpBody for Held {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

/// Go `ReadHeaderTimeout`: a request head must arrive within `limit` of its first byte. The timer
/// is armed by a read that finds no request in flight and disarmed once the router has been handed
/// a request, so request bodies, streamed responses and upgraded sockets are never timed.
struct HeadGuard {
    stream: TcpStream,
    shared: Arc<Dispatch>,
    limit: Duration,
    armed: Option<(usize, Pin<Box<Sleep>>)>,
}

impl HeadGuard {
    fn new(stream: TcpStream, shared: Arc<Dispatch>, limit: Duration) -> Self {
        // The first request is timed from the connect, so a silent socket cannot linger.
        let armed = Some((0, Box::pin(tokio::time::sleep(limit))));
        Self { stream, shared, limit, armed }
    }
}

impl AsyncRead for HeadGuard {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let started = this.shared.started.load(Ordering::SeqCst);
        if this.armed.as_ref().is_some_and(|(epoch, _)| *epoch != started) {
            this.armed = None;
        }
        if let Some((_, sleep)) = this.armed.as_mut()
            && sleep.as_mut().poll(cx).is_ready()
        {
            return Poll::Ready(Err(io::ErrorKind::TimedOut.into()));
        }
        let before = buf.filled().len();
        let polled = Pin::new(&mut this.stream).poll_read(cx, buf);
        if matches!(polled, Poll::Ready(Ok(())))
            && buf.filled().len() > before
            && this.armed.is_none()
            && this.shared.in_flight.load(Ordering::SeqCst) == 0
        {
            this.armed = Some((
                this.shared.started.load(Ordering::SeqCst),
                Box::pin(tokio::time::sleep(this.limit)),
            ));
        }
        polled
    }
}

impl AsyncWrite for HeadGuard {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().stream).poll_write(cx, data)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().stream).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }
}
