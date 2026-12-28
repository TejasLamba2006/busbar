//! Auth-lease client for the MiniMax Code desktop broker, plus the in-process lease
//! cache (Go `internal/proxy/executor/mcodelease`).
//!
//! Wire protocol: each request/response is a JSON payload prefixed with a 4-byte
//! big-endian length, carried over a unix domain socket next to the desktop app's data
//! dir. The broker is the running desktop app and owns token refresh; only the
//! broker-published capability file and the socket are touched. Lease mode lets a
//! connection ride the desktop app's sign-in instead of holding a single-use refresh
//! token of its own.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const PROTOCOL_VERSION: u32 = 1;
/// Bound on one frame's JSON payload; a larger value is a protocol error.
pub const MAX_FRAME_BYTES: usize = 64 * 1024;
/// Caps how long a lease may be asked to stay valid, so a caller cannot pin a rotated token.
pub const MAX_MIN_VALIDITY_MS: i64 = 5 * 60 * 1000;
/// `connections.authType` of a desktop-lease connection.
pub const LEASE_AUTH_TYPE: &str = "mcode-lease";

const SOCKET_FILE: &str = "mcode-auth-lease-v1.sock";
const CAPABILITY_FILE: &str = "mcode-auth-lease-v1.cap";
const WINDOWS_PIPE_GLOB: &str = r"\\.\pipe\mcode-auth-lease-";
const CAPABILITY_LEN: usize = 43;
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
const LEASE_TIMEOUT: Duration = Duration::from_secs(10);
/// A cached lease is reused until it is this close to expiry.
const REFRESH_MARGIN: Duration = Duration::from_secs(60);

pub const CODE_AUTH_REQUIRED: &str = "AUTH_REQUIRED";
pub const CODE_BROKER_UNAVAILABLE: &str = "BROKER_UNAVAILABLE";
pub const CODE_CAPABILITY_REJECT: &str = "CAPABILITY_REJECTED";
pub const CODE_PROTOCOL_MISMATCH: &str = "PROTOCOL_MISMATCH";
pub const CODE_INVALID_REQUEST: &str = "INVALID_REQUEST";
pub const CODE_INTERNAL_ERROR: &str = "INTERNAL_ERROR";

fn error_message(code: &str) -> Option<&'static str> {
    Some(match code {
        CODE_AUTH_REQUIRED => "Desktop authentication is required.",
        CODE_BROKER_UNAVAILABLE => "Desktop authentication integration is unavailable.",
        CODE_CAPABILITY_REJECT => "Desktop authentication capability was rejected.",
        CODE_PROTOCOL_MISMATCH => "Desktop authentication protocol is incompatible.",
        CODE_INVALID_REQUEST => "Desktop authentication request is invalid.",
        CODE_INTERNAL_ERROR => "Desktop authentication request failed.",
        _ => return None,
    })
}

/// A lease failure carrying the broker's own code, so "not signed in" (an operator fix)
/// stays distinguishable from "broker not running" (a start-the-app fix).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthLeaseError {
    pub code: String,
    msg: String,
}

impl AuthLeaseError {
    #[cfg(test)]
    fn error_code<'a>(error: Option<&'a (dyn std::error::Error + 'static)>) -> &'a str {
        error
            .and_then(|error| error.downcast_ref::<Self>())
            .map_or("", |error| error.code.as_str())
    }
}

impl std::fmt::Display for AuthLeaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !self.msg.is_empty() {
            f.write_str(&self.msg)
        } else {
            f.write_str(error_message(&self.code).unwrap_or("auth lease failed"))
        }
    }
}


impl std::error::Error for AuthLeaseError {}

fn lease_error(code: &str, message: impl Into<String>) -> AuthLeaseError {
    AuthLeaseError {
        code: code.to_owned(),
        msg: message.into(),
    }
}


#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusResult {
    pub status: String,
    pub generation: i64,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseResult {
    pub access_token: String,
    pub expires_at_ms: i64,
    pub generation: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Pipe,
    Unix,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub transport: Transport,
    pub address: PathBuf,
    pub capability_file: PathBuf,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct LeaseRequest {
    version: u32,
    request_id: String,
    capability: String,
    method: String,
    #[serde(default, rename = "minValidityMs", skip_serializing_if = "is_zero")]
    min_validity: i64,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

#[derive(Deserialize, Serialize, Default)]
struct LeaseResponse {
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    error: Option<ResponseError>,
    #[serde(default)]
    result: Option<ResponseResult>,
}

#[derive(Deserialize, Serialize, Default)]
struct ResponseError {
    #[serde(default)]
    code: String,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct ResponseResult {
    #[serde(default)]
    status: String,
    #[serde(default)]
    generation: i64,
    #[serde(default)]
    expires_at_ms: i64,
    #[serde(default)]
    access_token: String,
}

pub fn is_lease_auth_type(auth_type: &str) -> bool {
    auth_type == LEASE_AUTH_TYPE
}

/// Reads `providerSpecificData.authType`; prefer [`is_lease_auth_type`] on the real column.
pub fn is_lease_connection(provider_specific_data: Option<&Map<String, Value>>) -> bool {
    provider_specific_data
        .and_then(|data| data.get("authType"))
        .and_then(Value::as_str)
        .is_some_and(is_lease_auth_type)
}

pub fn default_data_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map_or_else(|| PathBuf::from("."), PathBuf::from)
        .join(".minimax")
}

fn resolve_absolute(dir: &str) -> Result<PathBuf, AuthLeaseError> {
    let path = Path::new(dir);
    if !path.is_absolute() {
        return Err(lease_error(
            CODE_INVALID_REQUEST,
            "dataDir must be an absolute path.",
        ));
    }
    Ok(path.components().collect())
}

/// Per-connection override, then the environment, then the default install location.
pub fn resolve_data_dir(
    provider_specific_data: Option<&Map<String, Value>>,
) -> Result<PathBuf, AuthLeaseError> {
    resolve_data_dir_with_env(
        provider_specific_data,
        std::env::var("MINIMAX_DESKTOP_DATA_DIR").ok().as_deref(),
    )
}

pub fn resolve_data_dir_with_env(
    provider_specific_data: Option<&Map<String, Value>>,
    env_dir: Option<&str>,
) -> Result<PathBuf, AuthLeaseError> {
    let configured = provider_specific_data
        .and_then(|data| data.get("mcodeDataDir"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|dir| !dir.is_empty());
    if let Some(dir) = configured {
        return resolve_absolute(dir);
    }
    if let Some(dir) = env_dir.map(str::trim).filter(|dir| !dir.is_empty()) {
        return resolve_absolute(dir);
    }
    Ok(default_data_dir())
}

/// Maps a data dir to the broker transport. The Windows pipe is named after the lowercased,
/// win32-normalised data dir, exactly like the official client.
pub fn resolve_endpoint(data_dir: &Path) -> Result<Endpoint, AuthLeaseError> {
    if !data_dir.is_absolute() {
        return Err(lease_error(
            CODE_INVALID_REQUEST,
            "dataDir must be an absolute path.",
        ));
    }
    let raw = data_dir.to_string_lossy();
    let canonical = raw.trim_end_matches(['/', '\\']);
    if cfg!(windows) {
        let digest = hex::encode(Sha256::digest(canonical.to_lowercase().as_bytes()));
        return Ok(Endpoint {
            transport: Transport::Pipe,
            address: PathBuf::from(format!("{WINDOWS_PIPE_GLOB}{}", &digest[..16])),
            capability_file: Path::new(canonical).join("run").join(CAPABILITY_FILE),
        });
    }
    let run = Path::new(canonical).join("run");
    Ok(Endpoint {
        transport: Transport::Unix,
        address: run.join(SOCKET_FILE),
        capability_file: run.join(CAPABILITY_FILE),
    })
}

fn is_base64url(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The capability file's exact shape (43 base64url characters) is the broker's identity.
fn read_capability(endpoint: &Endpoint) -> Result<String, AuthLeaseError> {
    let raw = std::fs::read_to_string(&endpoint.capability_file).map_err(|error| {
        lease_error(
            CODE_BROKER_UNAVAILABLE,
            format!(
                "Cannot read capability file {}. Is the MiniMax Code desktop app installed and logged in on this machine? ({error})",
                endpoint.capability_file.display()
            ),
        )
    })?;
    let capability = raw.trim();
    if capability.len() != CAPABILITY_LEN || !is_base64url(capability) {
        return Err(lease_error(
            CODE_BROKER_UNAVAILABLE,
            "Capability file has unexpected content.",
        ));
    }
    Ok(capability.to_owned())
}

fn encode_frame<T: Serialize>(value: &T) -> Result<Vec<u8>, AuthLeaseError> {
    let payload = serde_json::to_vec(value)
        .map_err(|error| lease_error(CODE_INTERNAL_ERROR, format!("marshal request: {error}")))?;
    if payload.is_empty() || payload.len() > MAX_FRAME_BYTES {
        return Err(lease_error(
            CODE_INVALID_REQUEST,
            "Frame payload out of bounds.",
        ));
    }
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// One length-prefixed JSON request out, one length-prefixed JSON response in. Cancelling
/// the future abandons the exchange; `timeout` is the backstop for a broker that stops
/// answering mid-exchange.
async fn exchange_frame<C>(
    conn: &mut C,
    request: &LeaseRequest,
    timeout: Duration,
) -> Result<LeaseResponse, AuthLeaseError>
where
    C: AsyncRead + AsyncWrite + Unpin,
{
    let work = async {
        let frame = encode_frame(request)?;
        conn.write_all(&frame).await.map_err(|error| {
            lease_error(
                CODE_BROKER_UNAVAILABLE,
                format!("Cannot write to auth broker: {error}"),
            )
        })?;
        let early_close = |error: std::io::Error| {
            lease_error(
                CODE_BROKER_UNAVAILABLE,
                format!("Broker closed the connection early: {error}"),
            )
        };
        let mut header = [0u8; 4];
        conn.read_exact(&mut header).await.map_err(early_close)?;
        let length = u32::from_be_bytes(header) as usize;
        if length == 0 || length > MAX_FRAME_BYTES {
            return Err(lease_error(
                CODE_PROTOCOL_MISMATCH,
                "Broker sent an invalid frame length.",
            ));
        }
        let mut payload = vec![0u8; length];
        conn.read_exact(&mut payload).await.map_err(early_close)?;
        serde_json::from_slice(&payload)
            .map_err(|_| lease_error(CODE_PROTOCOL_MISMATCH, "Broker sent a non-JSON frame."))
    };
    tokio::time::timeout(timeout, work).await.map_err(|_| {
        lease_error(
            CODE_BROKER_UNAVAILABLE,
            "Broker closed the connection early: i/o timeout",
        )
    })?
}

async fn send_request(
    endpoint: &Endpoint,
    request: LeaseRequest,
    timeout: Duration,
) -> Result<LeaseResponse, AuthLeaseError> {
    #[cfg(unix)]
    {
        let unavailable = |error: String| {
            lease_error(
                CODE_BROKER_UNAVAILABLE,
                format!(
                    "Cannot reach auth broker at {}: {error}. Is the MiniMax Code desktop app running?",
                    endpoint.address.display()
                ),
            )
        };
        let connect = tokio::net::UnixStream::connect(&endpoint.address);
        let mut stream = match tokio::time::timeout(timeout, connect).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => return Err(unavailable(error.to_string())),
            Err(_) => return Err(unavailable("connect timeout".into())),
        };
        exchange_frame(&mut stream, &request, timeout).await
    }
    #[cfg(windows)]
    {
        let mut pipe = tokio::net::windows::named_pipe::ClientOptions::new()
            .open(&endpoint.address)
            .map_err(|error| {
                lease_error(
                    CODE_BROKER_UNAVAILABLE,
                    format!(
                        "Cannot reach auth broker at {}: {error}. Is the MiniMax Code desktop app running?",
                        endpoint.address.display()
                    ),
                )
            })?;
        exchange_frame(&mut pipe, &request, timeout).await
    }
}

/// An `ok` response, or the broker's own error code (unknown codes degrade to INTERNAL_ERROR).
fn assert_ok(response: LeaseResponse) -> Result<LeaseResponse, AuthLeaseError> {
    if response.ok {
        return Ok(response);
    }
    if let Some(error) = &response.error
        && error_message(&error.code).is_some()
    {
        return Err(lease_error(&error.code, ""));
    }
    Err(lease_error(CODE_INTERNAL_ERROR, ""))
}

fn request_id(prefix: &str) -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("{prefix}{}", to_base36(millis))
}

fn to_base36(mut value: u128) -> String {
    if value == 0 {
        return "0".into();
    }
    let mut digits = Vec::new();
    while value > 0 {
        digits.push(char::from_digit((value % 36) as u32, 36).unwrap_or('0'));
        value /= 36;
    }
    digits.iter().rev().collect()
}

/// Asks the broker whether the desktop app is installed, running and signed in. Leases nothing.
pub async fn status(data_dir: &Path) -> Result<StatusResult, AuthLeaseError> {
    let endpoint = resolve_endpoint(data_dir)?;
    let capability = read_capability(&endpoint)?;
    let response = send_request(
        &endpoint,
        LeaseRequest {
            version: PROTOCOL_VERSION,
            request_id: request_id("9r-status-"),
            capability,
            method: "status".into(),
            min_validity: 0,
        },
        STATUS_TIMEOUT,
    )
    .await?;
    let result = assert_ok(response)?
        .result
        .ok_or_else(|| lease_error(CODE_PROTOCOL_MISMATCH, "Broker sent no result for status."))?;
    Ok(StatusResult {
        status: result.status,
        generation: result.generation,
        expires_at_ms: result.expires_at_ms,
    })
}

/// Borrows an access token valid for at least `min_validity_ms`, clamped to
/// [`MAX_MIN_VALIDITY_MS`].
pub async fn lease(data_dir: &Path, min_validity_ms: i64) -> Result<LeaseResult, AuthLeaseError> {
    let endpoint = resolve_endpoint(data_dir)?;
    let capability = read_capability(&endpoint)?;
    let response = send_request(
        &endpoint,
        LeaseRequest {
            version: PROTOCOL_VERSION,
            request_id: request_id("9r-lease-"),
            capability,
            method: "lease".into(),
            min_validity: min_validity_ms.clamp(0, MAX_MIN_VALIDITY_MS),
        },
        LEASE_TIMEOUT,
    )
    .await?;
    let result = assert_ok(response)?
        .result
        .filter(|result| !result.access_token.is_empty())
        .ok_or_else(|| lease_error(CODE_PROTOCOL_MISMATCH, "Broker sent no access token."))?;
    Ok(LeaseResult {
        access_token: result.access_token,
        expires_at_ms: result.expires_at_ms,
        generation: result.generation,
    })
}

type LeaseFuture = Pin<Box<dyn Future<Output = Result<LeaseResult, AuthLeaseError>> + Send>>;
type LeaseFn = Arc<dyn Fn(PathBuf, i64) -> LeaseFuture + Send + Sync>;
type FlightResult = Option<Result<LeaseResult, AuthLeaseError>>;

#[derive(Default)]
struct ManagerState {
    cached: Option<LeaseResult>,
    flight: Option<tokio::sync::watch::Receiver<FlightResult>>,
}

/// Caches leased tokens and serialises lease requests (single flight). The desktop broker
/// owns refresh: a token valid for [`MAX_MIN_VALIDITY_MS`] is kept while fresh and dropped
/// on upstream 401.
#[derive(Default)]
pub struct Manager {
    state: Mutex<ManagerState>,
    /// Replaces the broker call so the cache and single-flight invariants are testable
    /// without a desktop install.
    lease_fn: Option<LeaseFn>,
}

/// Clears the in-flight marker even when the leader's future is dropped mid-lease.
struct FlightGuard<'a> {
    manager: &'a Manager,
}

impl Drop for FlightGuard<'_> {
    fn drop(&mut self) {
        self.manager.state.lock().flight = None;
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

impl Manager {
    #[cfg(test)]
    pub fn with_lease_fn<F, Fut>(lease_fn: F) -> Self
    where
        F: Fn(PathBuf, i64) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<LeaseResult, AuthLeaseError>> + Send + 'static,
    {
        Self {
            state: Mutex::default(),
            lease_fn: Some(Arc::new(move |dir, min| Box::pin(lease_fn(dir, min)))),
        }
    }

    pub fn cached(&self) -> Option<LeaseResult> {
        self.state.lock().cached.clone()
    }

    #[cfg(test)]
    pub fn set_cached(&self, lease: Option<LeaseResult>) {
        self.state.lock().cached = lease;
    }

    async fn call_lease(&self, data_dir: &Path) -> Result<LeaseResult, AuthLeaseError> {
        match &self.lease_fn {
            Some(lease_fn) => lease_fn(data_dir.to_path_buf(), MAX_MIN_VALIDITY_MS).await,
            None => lease(data_dir, MAX_MIN_VALIDITY_MS).await,
        }
    }

    pub async fn get_token(&self, data_dir: &Path) -> Result<LeaseResult, AuthLeaseError> {
        enum Role {
            Cached(LeaseResult),
            Follower(tokio::sync::watch::Receiver<FlightResult>),
            Leader(tokio::sync::watch::Sender<FlightResult>),
        }
        // The lock is released before any await: the guard never lives across one.
        let role = {
            let mut state = self.state.lock();
            if let Some(cached) = state.cached.clone().filter(|cached| {
                cached.expires_at_ms - now_ms() > REFRESH_MARGIN.as_millis() as i64
            }) {
                Role::Cached(cached)
            } else if let Some(flight) = state.flight.clone() {
                Role::Follower(flight)
            } else {
                let (sender, receiver) = tokio::sync::watch::channel(None);
                state.flight = Some(receiver);
                Role::Leader(sender)
            }
        };
        let sender = match role {
            Role::Cached(cached) => return Ok(cached),
            Role::Follower(flight) => return Self::await_flight(flight).await,
            Role::Leader(sender) => sender,
        };
        let guard = FlightGuard { manager: self };
        let outcome = self.call_lease(data_dir).await;
        {
            let mut state = self.state.lock();
            if let Ok(lease) = &outcome {
                state.cached = Some(lease.clone());
            }
            state.flight = None;
        }
        drop(guard);
        sender.send_replace(Some(outcome.clone()));
        outcome
    }

    async fn await_flight(
        mut flight: tokio::sync::watch::Receiver<FlightResult>,
    ) -> Result<LeaseResult, AuthLeaseError> {
        match flight.wait_for(Option::is_some).await {
            Ok(done) => done.clone().unwrap_or_else(|| {
                Err(lease_error(
                    CODE_INTERNAL_ERROR,
                    "lease finished without a token",
                ))
            }),
            Err(_) => Err(lease_error(
                CODE_INTERNAL_ERROR,
                "lease finished without a token",
            )),
        }
    }

    pub fn invalidate(&self) {
        self.state.lock().cached = None;
    }
}

/// One manager per desktop install. The key comes from the connection row or the env var,
/// never from a request, so the map grows with operator actions rather than traffic.
static MANAGERS: LazyLock<Mutex<HashMap<PathBuf, Arc<Manager>>>> = LazyLock::new(Default::default);

fn manager_for(data_dir: &Path) -> Arc<Manager> {
    MANAGERS
        .lock()
        .entry(data_dir.to_path_buf())
        .or_default()
        .clone()
}

/// A cached-lease token for a connection's desktop install.
pub async fn get_lease_token(
    provider_specific_data: Option<&Map<String, Value>>,
) -> Result<LeaseResult, AuthLeaseError> {
    let data_dir = resolve_data_dir(provider_specific_data)?;
    manager_for(&data_dir).get_token(&data_dir).await
}

/// Drops the cached token so the next request takes a fresh lease; called on upstream 401.
pub fn invalidate_lease_token(provider_specific_data: Option<&Map<String, Value>>) {
    if let Ok(data_dir) = resolve_data_dir(provider_specific_data) {
        manager_for(&data_dir).invalidate();
    }
}

#[cfg(all(test, unix))]
#[path = "mcodelease_go_test.rs"]
mod go_tests_mcodelease;
