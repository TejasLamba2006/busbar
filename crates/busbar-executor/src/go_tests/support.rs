//! Shared fixtures for the ported Go tests.

use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
};

use crate::{
    sse_copy::{Patcher, SseCopier, SseCopyError},
    sse_error::StreamErrorFormat,
};

/// Go `mockResponseWriter`: a lock-guarded buffer that records whether it was flushed.
#[derive(Clone, Default)]
pub(super) struct SharedBuf(Arc<Mutex<(Vec<u8>, bool)>>);

impl SharedBuf {
    pub(super) fn string(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap().0).into_owned()
    }

    pub(super) fn was_flushed(&self) -> bool {
        self.0.lock().unwrap().1
    }
}

impl Write for SharedBuf {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.lock().unwrap().1 = true;
        Ok(())
    }
}

pub(super) type Reads = Vec<Result<Vec<u8>, String>>;

/// The whole stream delivered by a single read.
pub(super) fn whole(stream: &str) -> Reads {
    vec![Ok(stream.as_bytes().to_vec())]
}

/// Go `iotest.OneByteReader`.
pub(super) fn one_byte(stream: &str) -> Reads {
    stream.bytes().map(|byte| Ok(vec![byte])).collect()
}

/// Go `SSECopyFormat` against an in-memory upstream.
pub(super) fn copy_with(
    reads: Reads,
    format: StreamErrorFormat,
    patchers: Vec<Patcher>,
) -> (String, Result<(), SseCopyError>) {
    let mut copier = SseCopier::new(format, patchers);
    let result = copier.run(reads);
    (
        String::from_utf8_lossy(&copier.take_output()).into_owned(),
        result,
    )
}

/// Go `SSECopy`: the OpenAI lane, no patchers.
pub(super) fn copy(reads: Reads) -> (String, Result<(), SseCopyError>) {
    copy_with(reads, StreamErrorFormat::OpenAi, Vec::new())
}

/// The first `data:` frame whose JSON carries a non-empty `error.message`: `(message, code)`.
pub(super) fn error_frame(stream: &str) -> Option<(String, String)> {
    stream.split('\n').find_map(|line| {
        let payload = line.trim().strip_prefix("data:")?;
        let value: serde_json::Value = serde_json::from_str(payload.trim()).ok()?;
        let message = value.pointer("/error/message")?.as_str()?.to_owned();
        let code = value
            .pointer("/error/code")
            .and_then(|code| code.as_str())
            .unwrap_or_default();
        (!message.is_empty()).then(|| (message, code.to_owned()))
    })
}

// ---- mock HTTP upstream (Go `httptest.NewServer`) ----

use std::{
    net::SocketAddr,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use axum::{Router, body::Body, extract::Request, response::Response, routing::any};
use tokio::{net::TcpListener, task::JoinHandle};

/// One request as the mock upstream saw it.
#[derive(Clone, Debug)]
pub(crate) struct Recorded {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: http::HeaderMap,
    pub body: Vec<u8>,
}

impl Recorded {
    pub(crate) fn header(&self, name: &str) -> &str {
        self.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    }

    pub(crate) fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|error| {
            panic!(
                "request body is not JSON: {error}: {}",
                String::from_utf8_lossy(&self.body)
            )
        })
    }
}

pub(crate) struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Body,
    pub delay: Duration,
}

impl Reply {
    pub(crate) fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Body::from(body.into()),
            delay: Duration::ZERO,
        }
    }

    pub(crate) fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub(super) fn delayed(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

pub(crate) struct Mock {
    pub url: String,
    hits: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<Recorded>>>,
    task: JoinHandle<()>,
}

impl Mock {
    pub(crate) fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    pub(crate) fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A loopback upstream; `handler(n, request)` answers the n-th (1-based) request.
pub(crate) async fn mock(
    handler: impl Fn(usize, &Recorded) -> Reply + Send + Sync + 'static,
) -> Mock {
    let hits = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let handler = Arc::new(handler);
    let app = Router::new().fallback(any({
        let (hits, requests) = (hits.clone(), requests.clone());
        move |request: Request| {
            let (hits, requests, handler) = (hits.clone(), requests.clone(), handler.clone());
            async move {
                let (parts, body) = request.into_parts();
                let body = axum::body::to_bytes(body, usize::MAX)
                    .await
                    .unwrap_or_default()
                    .to_vec();
                let recorded = Recorded {
                    method: parts.method.to_string(),
                    path: parts.uri.path().to_owned(),
                    query: parts.uri.query().unwrap_or_default().to_owned(),
                    headers: parts.headers,
                    body,
                };
                let n = hits.fetch_add(1, Ordering::SeqCst) + 1;
                requests.lock().unwrap().push(recorded.clone());
                let reply = handler(n, &recorded);
                if !reply.delay.is_zero() {
                    tokio::time::sleep(reply.delay).await;
                }
                let mut response = Response::builder().status(reply.status);
                for (name, value) in &reply.headers {
                    response = response.header(name, value);
                }
                response.body(reply.body).expect("mock response")
            }
        }
    }));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock upstream");
    let address: SocketAddr = listener.local_addr().expect("mock address");
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Mock {
        url: format!("http://{address}"),
        hits,
        requests,
        task,
    }
}

/// A mock that answers every request the same way.
pub(crate) async fn mock_fixed(status: u16, body: &'static str) -> Mock {
    mock(move |_, _| Reply::new(status, body)).await
}

// ---- raw TCP / TLS upstreams ----

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

/// Reads one HTTP/1.1 request (head and `content-length` body) off `stream`.
pub(super) async fn read_http_request<S: AsyncReadExt + Unpin>(stream: &mut S) -> Vec<u8> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let read = match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return buffer,
            Ok(read) => read,
        };
        buffer.extend_from_slice(&chunk[..read]);
        let Some(head_end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&buffer[..head_end]).to_lowercase();
        let length = head
            .lines()
            .find_map(|line| {
                line.strip_prefix("content-length:")?
                    .trim()
                    .parse::<usize>()
                    .ok()
            })
            .unwrap_or(0);
        if buffer.len() >= head_end + 4 + length {
            return buffer;
        }
    }
}

pub(super) struct RawServer {
    pub url: String,
    pub port: u16,
    task: JoinHandle<()>,
}

impl Drop for RawServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A loopback TCP upstream: `handler(n, stream)` owns the n-th (1-based) connection.
pub(super) async fn raw_server<F, Fut>(handler: F) -> RawServer
where
    F: Fn(usize, TcpStream) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind raw upstream");
    let port = listener.local_addr().expect("raw address").port();
    let handler = Arc::new(handler);
    let task = tokio::spawn(async move {
        let mut accepted = 0;
        while let Ok((stream, _)) = listener.accept().await {
            accepted += 1;
            tokio::spawn(handler.clone()(accepted, stream));
        }
    });
    RawServer {
        url: format!("http://127.0.0.1:{port}"),
        port,
        task,
    }
}

pub(super) const OK_JSON_RESPONSE: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 11\r\nconnection: close\r\n\r\n{\"ok\":true}";

/// Go `blackholeEdge`: reads the request of the first `blackhole` connections, then hangs up
/// without a status line; serves normally afterwards. The counter counts requests read.
pub(super) async fn blackhole_edge(blackhole: usize) -> (RawServer, Arc<AtomicUsize>) {
    let served = Arc::new(AtomicUsize::new(0));
    let counter = served.clone();
    let server = raw_server(move |_, mut stream| {
        let served = counter.clone();
        async move {
            read_http_request(&mut stream).await;
            if served.fetch_add(1, Ordering::SeqCst) < blackhole {
                tokio::time::sleep(Duration::from_millis(5)).await;
                return;
            }
            let _ = stream.write_all(OK_JSON_RESPONSE).await;
            let _ = stream.shutdown().await;
        }
    })
    .await;
    (server, served)
}

/// A self-signed HTTPS upstream (Go `httptest.NewTLSServer`); the counter counts completed requests.
pub(super) async fn tls_server() -> (RawServer, Arc<AtomicUsize>) {
    let certified =
        rcgen::generate_simple_self_signed(vec!["localhost".to_owned(), "127.0.0.1".to_owned()])
            .expect("self-signed certificate");
    let key = tokio_rustls::rustls::pki_types::PrivateKeyDer::Pkcs8(
        certified.key_pair.serialize_der().into(),
    );
    #[allow(deprecated, reason = "test server explicitly exercises the ring provider")]
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let config = tokio_rustls::rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(vec![certified.cert.der().clone()], key)
        .expect("server certificate");
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let mut server = raw_server(move |_, stream| {
        let (acceptor, hits) = (acceptor.clone(), counter.clone());
        async move {
            let Ok(mut tls) = acceptor.accept(stream).await else {
                return;
            };
            read_http_request(&mut tls).await;
            hits.fetch_add(1, Ordering::SeqCst);
            let _ = tls
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                .await;
            let _ = tls.shutdown().await;
        }
    })
    .await;
    server.url = format!("https://127.0.0.1:{}", server.port);
    (server, hits)
}

// ---- the gateway's web lanes (Go `Request.WebSearch`) ----

struct ScriptedWeb {
    searches: Arc<Mutex<Vec<String>>>,
    answer: String,
}

#[async_trait::async_trait]
impl crate::WebTools for ScriptedWeb {
    async fn search(&self, query: &str) -> Result<String, String> {
        self.searches.lock().unwrap().push(query.to_owned());
        Ok(self.answer.clone())
    }

    async fn fetch(&self, _url: &str) -> Result<String, String> {
        Err("fetch is not scripted".into())
    }
}

/// The hosted-web lanes are process-wide, so a test that installs them owns them until dropped.
static WEB_LANES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Holds the scripted web lanes for one test; `searches` lists every query the gateway ran.
pub(crate) struct WebSession {
    _lanes: tokio::sync::MutexGuard<'static, ()>,
    pub searches: Arc<Mutex<Vec<String>>>,
}

impl Drop for WebSession {
    fn drop(&mut self) {
        crate::set_web_tools(None);
    }
}

/// Installs a web lane that answers every search with `answer`.
pub(crate) async fn install_web_search(answer: &str) -> WebSession {
    let lanes = WEB_LANES.lock().await;
    let searches = Arc::new(Mutex::new(Vec::new()));
    crate::set_web_tools(Some(Arc::new(ScriptedWeb {
        searches: searches.clone(),
        answer: answer.to_owned(),
    })));
    WebSession {
        _lanes: lanes,
        searches,
    }
}
