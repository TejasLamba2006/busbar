//! Fixtures shared by the tunnel tests: a fake host, a loopback DNS resolver and servers, and a
//! service on a temp data dir. Nothing here touches the network, the real data dir, or a real
//! cloudflared/tailscale.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use axum::Router;
use parking_lot::Mutex;

use super::cloudflared::{MIN_BINARY_SIZE, binary_name, magic_for};
use super::host::{ExecFailure, Host};
use super::manager::{Service, ServiceConfig};
use super::net::Dns;
use super::pid::save_pid;
use super::process::{SpawnEnv, SpawnOptions, SpawnResult};

/// A file `is_valid_binary` accepts: the platform's magic bytes plus the size floor.
pub fn write_fake_binary(path: &Path) {
    let mut bytes = magic_for()[0].to_vec();
    bytes.resize(bytes.len() + MIN_BINARY_SIZE as usize, 0);
    std::fs::write(path, bytes).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[derive(Clone, Debug)]
pub struct SpawnCall {
    pub quick: bool,
    pub token: String,
    pub origin: String,
}

/// Stands in for the machine: spawn starts a harmless real process so the PID file and
/// liveness probe are real, and hands back the configured tunnel URL.
pub struct FakeHost {
    pub bin: Mutex<Option<PathBuf>>,
    pub tunnel_url: Mutex<String>,
    pub spawn_error: Mutex<Option<String>>,
    pub spawns: Mutex<Vec<SpawnCall>>,
    pub kills: Mutex<Vec<u16>>,
    pub internet: AtomicBool,
}

impl FakeHost {
    pub fn new(bin: Option<PathBuf>, tunnel_url: &str) -> Arc<Self> {
        Arc::new(Self {
            bin: Mutex::new(bin),
            tunnel_url: Mutex::new(tunnel_url.to_owned()),
            spawn_error: Mutex::new(None),
            spawns: Mutex::new(Vec::new()),
            kills: Mutex::new(Vec::new()),
            internet: AtomicBool::new(true),
        })
    }
}

#[async_trait]
impl Host for FakeHost {
    fn look_path(&self, _program: &str) -> Option<PathBuf> {
        self.bin.lock().clone()
    }

    async fn spawn(
        &self,
        env: &SpawnEnv,
        _bin: &Path,
        opts: SpawnOptions,
    ) -> Result<SpawnResult, String> {
        self.spawns.lock().push(SpawnCall {
            quick: opts.quick_tunnel,
            token: opts.token.clone(),
            origin: opts.origin.clone(),
        });
        if let Some(error) = self.spawn_error.lock().clone() {
            return Err(error);
        }
        let mut child = tokio::process::Command::new("sleep")
            .arg("300")
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| e.to_string())?;
        let pid = child.id().ok_or("child exited")?;
        // Reaps the child once the service kills it, so the liveness probe sees it gone.
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        save_pid(&env.paths, pid)?;
        let tunnel_url = if opts.quick_tunnel {
            self.tunnel_url.lock().clone()
        } else {
            String::new()
        };
        Ok(SpawnResult { pid, tunnel_url })
    }

    async fn kill_by_port(&self, port: u16) {
        self.kills.lock().push(port);
    }

    async fn has_internet(&self) -> bool {
        self.internet.load(Ordering::SeqCst)
    }

    fn tailscale_bin(&self) -> Option<PathBuf> {
        None
    }

    async fn tailscale_exec(
        &self,
        _bin: &Path,
        _args: &[String],
        _timeout: Duration,
    ) -> Result<Vec<u8>, ExecFailure> {
        Err(ExecFailure {
            output: String::new(),
            error: "no tailscale in tests".into(),
        })
    }
}

/// A service on a temp data dir with a fake host, no public DNS, and a short health budget.
pub fn test_service(data_dir: &Path, host: Arc<FakeHost>) -> Arc<Service> {
    let mut config = ServiceConfig::new(data_dir, 20130);
    config.host = host;
    config.dns = Dns {
        servers: Vec::new(),
        os_fallback: false,
    };
    config.health_timeout = Duration::from_secs(2);
    Service::new(config)
}

/// A fake host with a valid fake binary under `dir`.
pub fn fake_host(dir: &Path, tunnel_url: &str) -> Arc<FakeHost> {
    let bin = dir.join(binary_name());
    write_fake_binary(&bin);
    FakeHost::new(Some(bin), tunnel_url)
}

/// Serves `router` on a loopback port for the life of the test runtime.
pub async fn serve(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    addr
}

/// Serves every request with the body `handler` returns, status 200, and returns the base URL.
pub async fn mock_api<F>(handler: F) -> String
where
    F: Fn(&axum::http::Request<axum::body::Body>) -> String + Send + Sync + 'static,
{
    let handler = Arc::new(handler);
    let router = Router::new().fallback(move |request: axum::http::Request<axum::body::Body>| {
        let handler = handler.clone();
        async move { handler(&request) }
    });
    format!("http://{}", serve(router).await)
}

/// The value of `key` in the request's query string.
pub fn query_param(request: &axum::http::Request<axum::body::Body>, key: &str) -> Option<String> {
    request.uri().query()?.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then(|| v.to_owned())
    })
}

/// Answers `/health` with 200 and anything else with 404.
pub fn health_router() -> Router {
    Router::new().route("/health", axum::routing::get(|| async { "{\"status\":\"ok\"}" }))
}

/// A synthetic DNS server on loopback so tests pin how probes and registration resolve names
/// without touching external resolvers. Answers every A query with 127.0.0.1, or NXDOMAIN.
pub async fn fake_udp_resolver(answer_loopback: bool) -> String {
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let mut buf = [0u8; 512];
        loop {
            let Ok((n, from)) = socket.recv_from(&mut buf).await else {
                return;
            };
            if let Some(reply) = fake_dns_reply(&buf[..n], answer_loopback) {
                let _ = socket.send_to(&reply, from).await;
            }
        }
    });
    addr
}

fn fake_dns_reply(req: &[u8], answer_loopback: bool) -> Option<Vec<u8>> {
    if req.len() < 12 {
        return None;
    }
    let mut pos = 12;
    while pos < req.len() {
        let len = usize::from(req[pos]);
        pos += 1;
        if len == 0 {
            break;
        }
        if pos + len > req.len() {
            return None;
        }
        pos += len;
    }
    if pos + 4 > req.len() {
        return None;
    }
    let qtype = u16::from_be_bytes([req[pos], req[pos + 1]]);
    let qend = pos + 4;
    let mut resp = req[..qend].to_vec();
    let rd = req[2] & 0x01;
    resp[4..6].copy_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    resp[6..12].fill(0);
    resp[2] = 0x80 | rd; // QR, RD copied
    if !answer_loopback {
        resp[3] = 0x83; // NXDOMAIN
        return Some(resp);
    }
    resp[3] = 0x80; // NOERROR, RA
    if qtype != 1 {
        return Some(resp);
    }
    resp[6..8].copy_from_slice(&1u16.to_be_bytes()); // one A answer
    resp.extend_from_slice(&[
        0xc0, 0x0c, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x3c, 0x00, 0x04, 127, 0, 0, 1,
    ]);
    Some(resp)
}
