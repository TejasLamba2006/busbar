//! Application-wide constants (HTTP vocabulary, limits) and upstream transport tuning.

mod transport;

pub use transport::*;

pub const CONTENT_TYPE_JSON: &str = "application/json";
pub const CONTENT_TYPE_EVENT_STREAM: &str = "text/event-stream";

pub const HEADER_AUTHORIZATION: &str = "Authorization";
pub const HEADER_CONTENT_TYPE: &str = "Content-Type";
pub const HEADER_CACHE_CONTROL: &str = "Cache-Control";
pub const HEADER_CONNECTION: &str = "Connection";
pub const HEADER_ACCEPT: &str = "Accept";
pub const HEADER_X_API_KEY: &str = "X-API-Key";
pub const HEADER_USER_AGENT: &str = "User-Agent";

/// Authorization header prefix (includes the trailing space).
pub const AUTH_PREFIX_BEARER: &str = "Bearer ";

/// User-Agent for upstreams without an identity of their own. Load-bearing: Cloudflare answers
/// the absent/default agent with 403 "Attention Required!" for some providers (e.g. Nous).
pub const DEFAULT_CLIENT_USER_AGENT: &str = "node";

pub const AUTH_SCHEME_BEARER: &str = "bearer";
pub const AUTH_SCHEME_RAW: &str = "raw";

pub const CACHE_NO_CACHE: &str = "no-cache";
pub const CONN_KEEP_ALIVE: &str = "keep-alive";

pub const FILE_PERM_DIR: u32 = 0o755;
pub const FILE_PERM_FILE: u32 = 0o644;
pub const FILE_PERM_KEY: u32 = 0o600;

/// Seconds an account stays locked after a 429.
pub const DEFAULT_LOCK_DURATION_429: u64 = 60;
/// Seconds an account stays locked after a 401.
pub const DEFAULT_LOCK_DURATION_401: u64 = 120;

pub const MAX_RESPONSE_CONTENT_LEN: usize = 10_000;
pub const MAX_MESSAGE_CONTENT_LEN: usize = 500;
pub const MAX_LOGGED_MESSAGES: usize = 20;

/// Cap for upstream response reads (10 MiB).
pub const MAX_UPSTREAM_BODY_BYTES: usize = 10 << 20;
/// Cap for upstream error body reads (1 MiB).
pub const UPSTREAM_ERR_LIMIT: usize = 1 << 20;

pub const STREAM_READ_BUFFER: usize = 4096;

/// SSE data frame template.
pub const SSE_FORMAT: &str = "data: %s\n\n";
