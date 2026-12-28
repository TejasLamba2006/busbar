//! The OpenCode lanes' transport (Go `opencode_stealth.go` send path and `proxy.ForwardOpenAI`):
//! header building, the lane configuration the rotation hooks mutate, and the proxied/direct pair
//! of senders `forward_open_code` retries across.

use std::{collections::HashMap, sync::Mutex};

use bytes::Bytes;
use busbar_core::Error;
use busbar_providers::registry::AuthScheme;
use serde_json::Value;

use super::opencode_lane::{LaneCtx, LaneError, LaneResponse};
use crate::{ExecRequest, pool::shared_http_pool};

/// Go `providers.ProviderConfig`, reduced to what the OpenCode lanes read.
#[derive(Clone, Debug)]
pub(crate) struct LaneCfg {
    pub url: String,
    pub headers: HashMap<String, String>,
    /// `None` is Go `NoAuth`.
    pub auth_header: Option<String>,
    pub auth_scheme: AuthScheme,
    /// An edge relay fronts the connection (Go `RelayURL`).
    pub relay: bool,
}

impl LaneCfg {
    pub(crate) fn from_req(req: &ExecRequest) -> Self {
        Self {
            url: req.upstream.url.clone(),
            headers: req.upstream.headers.iter().cloned().collect(),
            auth_header: req.upstream.auth_header.clone(),
            auth_scheme: req.upstream.auth_scheme,
            relay: req
                .conn_data
                .get("relayUrl")
                .and_then(Value::as_str)
                .is_some_and(|url| !url.is_empty()),
        }
    }
}

/// The request facts every attempt shares: where it leaves from and whether private targets are allowed.
#[derive(Clone, Debug, Default)]
pub(crate) struct Egress {
    pub proxy_url: Option<String>,
    pub allow_private: bool,
    /// The edge relay every request of the connection leaves through (Go `relayClient`).
    pub relay: Option<String>,
}

impl Egress {
    pub(crate) fn from_req(req: &ExecRequest) -> Self {
        Self {
            proxy_url: req.proxy_url.clone(),
            allow_private: crate::ssrf::private_networking_allowed(&req.conn_data),
            relay: crate::relay::relay_of(&req.conn_data).map(str::to_owned),
        }
    }
}

/// Go `LaneCtx` for one request: the executor trait carries no cancellation, so only the
/// connection's strict-proxy flag applies.
pub(crate) fn lane_ctx(req: &ExecRequest) -> LaneCtx {
    LaneCtx {
        strict_proxy: req
            .conn_data
            .get("strictProxy")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        ..LaneCtx::default()
    }
}

fn has_header_fold(headers: &HashMap<String, String>, name: &str) -> bool {
    headers.keys().any(|key| key.eq_ignore_ascii_case(name))
}

/// Go `ForwardOpenAIHeaders`.
pub(crate) fn openai_headers(
    cfg: &LaneCfg,
    api_key: &str,
    stream: bool,
) -> HashMap<String, String> {
    let mut headers = HashMap::new();
    if let Some(header) = &cfg.auth_header {
        let value = match cfg.auth_scheme {
            AuthScheme::Bearer => format!("Bearer {api_key}"),
            AuthScheme::Raw => api_key.to_owned(),
        };
        headers.insert(header.clone(), value);
    }
    headers.extend(
        cfg.headers
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    if stream {
        headers.insert("Accept".into(), "text/event-stream".into());
    }
    if !has_header_fold(&headers, "User-Agent") {
        headers.insert("User-Agent".into(), "node".into());
    }
    if !has_header_fold(&headers, "Accept") {
        headers.insert("Accept".into(), "*/*".into());
    }
    if stream && !has_header_fold(&headers, "Accept-Encoding") {
        headers.insert("Accept-Encoding".into(), "identity".into());
    }
    headers
}

/// Go `opencodePlainHTTP`.
fn plain_http() -> bool {
    std::env::var("OPENCODE_PLAIN_HTTP").is_ok_and(|value| value == "1")
}

/// Go `opencodeUsesStealth`: the lane talks to opencode.ai directly over TLS.
pub(crate) fn uses_stealth(cfg: &LaneCfg) -> bool {
    !plain_http() && cfg.url.starts_with("https://") && !cfg.relay
}

/// Go `opencodeStealthHeaders`.
pub(crate) fn stealth_headers(
    cfg: &LaneCfg,
    api_key: &str,
    stream: bool,
) -> HashMap<String, String> {
    let mut headers = HashMap::new();
    if cfg.auth_header.is_some() {
        headers.insert("Authorization".into(), format!("Bearer {api_key}"));
    }
    headers.extend(
        cfg.headers
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    headers.insert(
        "Accept".into(),
        if stream { "text/event-stream" } else { "*/*" }.into(),
    );
    headers
}

/// Go `generateOpenCodeTraceHeaders`: the `(traceparent, b3)` the stealth lane adds to a request
/// that carries none, shaped like the official CLI's.
pub(crate) fn stealth_trace_headers() -> (String, String) {
    use rand::Rng as _;
    let mut rng = rand::rng();
    let trace: [u8; 16] = rng.random();
    let span: [u8; 8] = rng.random();
    let (trace, span) = (hex::encode(trace), hex::encode(span));
    (format!("00-{trace}-{span}-01"), format!("{trace}-{span}-1"))
}

/// Go `opencodeStealthGzipForURL`: the CLI's fetch layer gzips bodies to opencode.ai hosts only.
fn stealth_gzip_for_url(url: &str) -> bool {
    url::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| host == "opencode.ai" || host.ends_with(".opencode.ai"))
}

/// Which stack carries a request: Go's `proxy.ForwardOpenAI` or the OpenCode stealth lane.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Via {
    Plain,
    OpenCode,
}

fn gzip(body: &[u8]) -> std::io::Result<Vec<u8>> {
    use std::io::Write as _;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(body)?;
    encoder.finish()
}

/// One POST to a lane. `direct` leaves over a direct egress, bypassing the assigned proxy (the
/// replay the gate's refusal needs); the response is returned whatever its status.
pub(crate) async fn post(
    egress: &Egress,
    cfg: &LaneCfg,
    api_key: &str,
    body: &[u8],
    stream: bool,
    via: Via,
    direct: bool,
) -> Result<LaneResponse, LaneError> {
    let stealth = via == Via::OpenCode && uses_stealth(cfg);
    let headers = if stealth {
        stealth_headers(cfg, api_key, stream)
    } else {
        openai_headers(cfg, api_key, stream)
    };
    let mut wire = reqwest::header::HeaderMap::new();
    for (name, value) in &headers {
        let name = http::header::HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
            Error::bad_request(format!("invalid upstream header name: {error}"))
        })?;
        let value = http::header::HeaderValue::from_str(value).map_err(|error| {
            Error::bad_request(format!("invalid upstream header value: {error}"))
        })?;
        wire.insert(name, value);
    }
    let payload = if stealth
        && !body.is_empty()
        && stealth_gzip_for_url(&cfg.url)
        && !wire.contains_key(http::header::CONTENT_ENCODING)
    {
        wire.insert(
            http::header::CONTENT_ENCODING,
            http::header::HeaderValue::from_static("gzip"),
        );
        Bytes::from(
            gzip(body).map_err(|error| Error::Transport(format!("gzip opencode body: {error}")))?,
        )
    } else {
        Bytes::copy_from_slice(body)
    };
    if !wire.contains_key(http::header::CONTENT_TYPE) {
        wire.insert(
            http::header::CONTENT_TYPE,
            http::header::HeaderValue::from_static("application/json"),
        );
    }
    if stealth && !wire.contains_key("traceparent") {
        let (traceparent, b3) = stealth_trace_headers();
        for (name, value) in [("traceparent", traceparent), ("b3", b3)] {
            let value = http::header::HeaderValue::from_str(&value).expect("hex digits are a valid header value");
            wire.insert(http::header::HeaderName::from_static(name), value);
        }
    }
    let proxy = if direct {
        None
    } else {
        egress.proxy_url.as_deref()
    };
    let pool = shared_http_pool();
    let dialled = egress.relay.as_deref().unwrap_or(&cfg.url);
    // The gate accounts free quota per egress IP and the CLI's fetch layer leaves over IPv4, so
    // the stealth lane must too (Go `opencodeStealthDialer`).
    let profile = if stealth { crate::pool::IPV4_ONLY_PROFILE } else { "rustls" };
    let client = pool
        .client(proxy, profile, dialled, egress.allow_private)
        .await?;
    let client = crate::relay::EgressClient::new((*client).clone(), egress.relay.clone());
    let request = client
        .post(&cfg.url)
        .headers(wire)
        .body(payload)
        .build()
        .map_err(|error| Error::bad_request(format!("invalid upstream request: {error}")))?;
    let response = crate::proxy::Egress::new(&pool, proxy, profile, dialled, egress.allow_private)
        .do_request(request)
        .await?;
    Ok(LaneResponse::from_reqwest(response))
}

/// The lane configuration a rotation hook rewrites between attempts.
pub(crate) struct SharedCfg(pub Mutex<LaneCfg>);

impl SharedCfg {
    pub(crate) fn new(cfg: LaneCfg) -> Self {
        Self(Mutex::new(cfg))
    }

    pub(crate) fn get(&self) -> LaneCfg {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_headers(&self, headers: HashMap<String, String>) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .headers = headers;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // go: internal/proxy/executor/opencode_stealth_test.go::TestOpencodePlainHTTP_EnvOverride
    #[test]
    fn plain_http_env_override_is_exactly_one() {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _lock = ENV_LOCK.lock().unwrap();
        let previous = std::env::var_os("OPENCODE_PLAIN_HTTP");
        for value in ["", "true", "yes", "0", "on"] {
            unsafe { std::env::set_var("OPENCODE_PLAIN_HTTP", value) };
            assert!(!plain_http(), "{value:?} must not enable plain HTTP");
        }
        unsafe { std::env::set_var("OPENCODE_PLAIN_HTTP", "1") };
        assert!(plain_http());
        match previous {
            Some(value) => unsafe { std::env::set_var("OPENCODE_PLAIN_HTTP", value) },
            None => unsafe { std::env::remove_var("OPENCODE_PLAIN_HTTP") },
        }
    }

    // go: internal/proxy/executor/opencode_stealth_test.go::TestOpencodeStealthClient_TraceHeaders
    #[test]
    fn stealth_trace_headers_match_cli_format() {
        let is_hex = |text: &str, len: usize| text.len() == len && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        for _ in 0..20 {
            let (traceparent, b3) = stealth_trace_headers();
            // W3C traceparent: 00-{32 hex}-{16 hex}-01
            let parts: Vec<&str> = traceparent.split('-').collect();
            assert!(matches!(parts.as_slice(), ["00", trace, span, "01"] if is_hex(trace, 32) && is_hex(span, 16)), "traceparent {traceparent:?} does not match the W3C format");
            // b3: {32 hex}-{16 hex}-1, the same ids
            let parts: Vec<&str> = b3.split('-').collect();
            assert!(matches!(parts.as_slice(), [trace, span, "1"] if is_hex(trace, 32) && is_hex(span, 16)), "b3 {b3:?} does not match the b3 format");
            assert_eq!(traceparent[3..traceparent.len() - 3], b3[..b3.len() - 2], "b3 and traceparent carry different ids");
        }
    }

    // go: internal/proxy/executor/opencode_stealth_test.go::TestOpencodeStealthGzipForURL
    #[test]
    fn gzip_is_limited_to_opencode_hostnames() {
        for (url, expected) in [
            ("https://opencode.ai/inference/openai/v1/responses", true),
            ("https://api.opencode.ai/zen/v1/chat/completions", true),
            ("https://example.com/v1/chat/completions", false),
            ("https://notopencode.ai/v1", false),
            ("http://127.0.0.1:43122/v1/chat/completions", false),
            ("://missing-scheme", false),
        ] {
            assert_eq!(stealth_gzip_for_url(url), expected, "{url}");
        }
    }
}
