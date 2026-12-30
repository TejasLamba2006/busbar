//! The MITM TLS proxy on `127.0.0.1:443` (Go `internal/mitm/server.go`): SNI picks the
//! leaf certificate, the Host header picks the tool handler.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use http_body_util::{BodyExt, Limited};
use hyper::{Request, Response, body::Incoming, service::service_fn};
use hyper_util::rt::TokioIo;
use rustls::{
    ServerConfig,
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

use super::{
    cert::{self, RootCa},
    handlers::{self, Inbound, MAX_BODY_BYTES, Router},
};

pub const LISTEN_ADDR: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 443);

/// Resolves a leaf certificate for intercepted SNI names only.
struct LeafResolver {
    base_dir: PathBuf,
    ca: RootCa,
}

impl std::fmt::Debug for LeafResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LeafResolver")
    }
}

impl ResolvesServerCert for LeafResolver {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let name = hello.server_name()?;
        handlers::handler_for(name)?;
        let leaf =
            cert::get_or_create_leaf_cert(&self.base_dir, &name.to_lowercase(), &self.ca).ok()?;
        let key_der = rustls::pki_types::PrivateKeyDer::try_from(
            rcgen::KeyPair::from_pem(&leaf.key_pem)
                .ok()?
                .serialize_der(),
        )
        .ok()?;
        let signing = rustls::crypto::ring::sign::any_supported_type(&key_der).ok()?;
        Some(Arc::new(CertifiedKey::new(
            vec![leaf.cert_der.into()],
            signing,
        )))
    }
}

pub struct Server {
    base_dir: PathBuf,
    install_trust: bool,
    router: Router,
    running: Arc<AtomicBool>,
    stop: Mutex<Option<tokio::sync::watch::Sender<bool>>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Server {
    /// Creates the root CA when it does not exist yet.
    pub fn new(base_dir: &Path) -> Result<Server, String> {
        Server::new_with(base_dir, true)
    }

    /// [`Server::new`], choosing whether a new root CA is installed into the trust store.
    pub fn new_with(base_dir: &Path, install_trust: bool) -> Result<Server, String> {
        cert::ensure_root_ca_with(base_dir, install_trust)
            .map_err(|e| format!("mitm root CA: {e}"))?;
        Ok(Server {
            base_dir: base_dir.to_owned(),
            install_trust,
            router: Router::local(),
            running: Arc::new(AtomicBool::new(false)),
            stop: Mutex::new(None),
            task: Mutex::new(None),
        })
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Binds loopback only: an open proxy on every interface would let any LAN
    /// client use it unauthenticated.
    pub async fn start(&self) -> Result<(), String> {
        self.start_on(LISTEN_ADDR)
            .await
            .map(drop)
    }

    pub async fn start_on(&self, addr: SocketAddr) -> Result<SocketAddr, String> {
        if self.running.swap(true, Ordering::SeqCst) {
            return Err("MITM server already running".into());
        }
        let started = self.bind(addr).await;
        if started.is_err() {
            self.running.store(false, Ordering::SeqCst);
        }
        started
    }

    #[allow(deprecated)]
    async fn bind(&self, addr: SocketAddr) -> Result<SocketAddr, String> {
        let ca = cert::ensure_root_ca_with(&self.base_dir, self.install_trust)
            .map_err(|e| format!("ensure root CA: {e}"))?;
        let mut config =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(|e| e.to_string())?
                .with_no_client_auth()
                .with_cert_resolver(Arc::new(LeafResolver {
                    base_dir: self.base_dir.clone(),
                    ca,
                }));
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|e| format!("listen {addr}: {e} (try: sudo or CAP_NET_BIND_SERVICE)"))?;
        let local = listener.local_addr().map_err(|e| e.to_string())?;
        let (tx, mut rx) = tokio::sync::watch::channel(false);
        *self.stop.lock().map_err(|e| e.to_string())? = Some(tx);
        let router = self.router.clone();
        let running = self.running.clone();
        let task = tokio::spawn(async move {
            let mut conns = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    _ = rx.changed() => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else {
                            if !running.load(Ordering::SeqCst) { break }
                            continue;
                        };
                        let (acceptor, router, mut stop) = (acceptor.clone(), router.clone(), rx.clone());
                        conns.spawn(async move {
                            let Ok(tls) = acceptor.accept(stream).await else { return };
                            let sni = tls.get_ref().1.server_name().map(str::to_owned);
                            let service = service_fn(move |req| serve_one(router.clone(), sni.clone(), req));
                            let conn = hyper::server::conn::http1::Builder::new()
                                .serve_connection(TokioIo::new(tls), service);
                            tokio::select! {
                                _ = conn => {}
                                _ = stop.changed() => {}
                            }
                        });
                    }
                }
            }
            // Close live connections so Stop does not leak in-flight handlers.
            conns.shutdown().await;
        });
        *self.task.lock().map_err(|e| e.to_string())? = Some(task);
        Ok(local)
    }

    /// Closes the listener and live connections and waits for in-flight handlers.
    pub async fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(tx) = self.stop.lock().ok().and_then(|mut s| s.take()) {
            let _ = tx.send(true);
        }
        let task = self.task.lock().ok().and_then(|mut t| t.take());
        if let Some(task) = task {
            let _ = task.await;
        }
    }
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// One intercepted request. An unintercepted host or an oversize body drops the
/// connection (an error from the service), exactly as the Go server does.
async fn serve_one(
    router: Router,
    sni: Option<String>,
    request: Request<Incoming>,
) -> Result<Response<reqwest::Body>, BoxError> {
    let (parts, body) = request.into_parts();
    let host = parts
        .headers
        .get("host")
        .and_then(|h| h.to_str().ok())
        .filter(|h| !h.is_empty())
        .map(str::to_owned)
        .or(sni)
        .unwrap_or_default();
    let tool = handlers::handler_for(&host).ok_or("host not intercepted")?;
    let body = Limited::new(body, MAX_BODY_BYTES + 1)
        .collect()
        .await?
        .to_bytes();
    if body.len() > MAX_BODY_BYTES {
        return Err("body too large".into());
    }
    let url = parts.uri.to_string();
    let reply = tool
        .handle(
            &router,
            &Inbound {
                url: &url,
                headers: &parts.headers,
                body: &body,
            },
        )
        .await;
    Ok(Response::builder()
        .status(reply.status)
        .header("content-type", reply.content_type)
        .body(reply.body)?)
}
