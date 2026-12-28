//! Freebuff (codebuff.com free mode). Port of `freebuff.go`, `freebuff_session.go`,
//! `freebuff_request.go`, `freebuff_catalog.go` and `freebuff_identity.go`.

use std::collections::HashMap;
use std::io::IsTerminal;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, HeaderName, HeaderValue};
use busbar_core::{Error, Result, sse::SseParser};
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::lease::{LEASE_SCOPE_FREEBUFF_SESSION, LeaseStore, lease_store};
use crate::{ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor, shared_http_pool};

const SYSTEM_MARKER: &str = "You are Buffy, the strategic coding assistant. You are the AI agent behind the product, Freebuff, a tool where users can chat with you to code with AI for free.";
const DEFAULT_MODEL: &str = "deepseek/deepseek-v4-flash";
const ROOT_OPENINGS: [&str; 6] = [
    SYSTEM_MARKER,
    "You are Buffy, the coding agent behind Codebuff.",
    "You are Buffy, the Freebuff Cloud project planner.",
    "You are Buffy, the auto-run agent behind Freebuff Desktop.",
    "You are Buffy, the project-understanding agent behind Freebuff.",
    "You are Buffy, a strategic assistant that orchestrates complex coding tasks through specialized sub-agents.",
];

const RUN_PATH: &str = "/api/v1/agent-runs";
const SESSION_PATH: &str = "/api/v1/freebuff/session";
const ADMISSION_PATH: &str = "/api/v1/freebuff/session/admission";
const ATTEMPT_RELEASE_SUFFIX: &str = "/attempt";
const CATALOG_PATH: &str = "/api/v1/freebuff/models";
const SESSION_TTL: Duration = Duration::from_secs(60 * 60);
const LEASE_SKEW: Duration = Duration::from_secs(60);
const CATALOG_TTL: Duration = Duration::from_secs(60 * 60);
const CATALOG_TIMEOUT: Duration = Duration::from_secs(10);
const FINISH_TIMEOUT: Duration = Duration::from_secs(5);
const CLI_VERSION: &str = "0.2.38";
const CLI_USER_AGENT: &str = "Freebuff-CLI/0.2.38";
const CHAT_USER_AGENT: &str = "ai-sdk/openai-compatible/0.0.0-test/codebuff";
const INSTANCE_PREFIX: &str = "cli:";
const INSTANCE_HEADER: &str = "x-freebuff-instance-id";
const DESKTOP_ATTEMPT_HEADER: &str = "x-freebuff-desktop-attempt-id";
const CLIENT_VERSION_HEADER: &str = "x-freebuff-client-version";
const CLIENT_HEADER: &str = "x-freebuff-client";
const CLIENT_HEADER_VALUE: &str = "cli";
const ENV_HEADER: &str = "x-freebuff-env";
const TIMEZONE_HEADER: &str = "x-fb-timezone";
const CATALOG_PROTOCOL_HEADER: &str = "x-freebuff-catalog-protocol";
const MAX_BODY_BYTES: usize = 1024 * 1024;

const END_TURN_DESCRIPTION: &str = "Only use this tool to hand control back to the user.\n\n- When to use: after you have completed a meaningful chunk of work and you are either (a) fully done, or (b) explicitly waiting for the user's next message.\n- Do NOT use: as a stop token mid-work, to pause between tool calls, to wait for tool results, or to \"check in\" unnecessarily.\n- Before calling: finish all pending steps, resolve tool results, and include any outputs the user needs to review.\n- Effect: Signals the UI to wait for the user's reply; any pending tool results will be ignored.\n\n*INCORRECT USAGE*:\n<some_tool_that_produces_results_params_example> null </some_tool_that_produces_results_params_example>\n\n<end_turn_params_example> {} </end_turn_params_example>\n\n*CORRECT USAGE*:\nAll done! Would you like some more help with xyz?\n\n<end_turn_params_example> {} </end_turn_params_example>";

/// An admitted Freebuff seat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Session {
    pub instance_id: String,
    pub expires_at: SystemTime,
}

/// Failure of one control-plane call: an upstream status to relay, or a local failure.
#[derive(Debug)]
pub enum FbError {
    Upstream { status: u16, body: Bytes },
    Other(String),
}

impl std::fmt::Display for FbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FbError::Upstream { status, body } => {
                write!(f, "upstream {status}: {}", String::from_utf8_lossy(body))
            }
            FbError::Other(message) => f.write_str(message),
        }
    }
}

impl FbError {
    fn into_response(self) -> Result<ExecResponse> {
        match self {
            FbError::Upstream { status, body } => Ok(buffered(status, HeaderMap::new(), body)),
            FbError::Other(message) => Err(Error::Transport(message)),
        }
    }
}

type Headers = [(String, String)];

pub struct FreebuffExecutor {
    pub leases: Option<Arc<dyn LeaseStore>>,
}

impl Default for FreebuffExecutor {
    fn default() -> Self {
        Self {
            leases: lease_store(),
        }
    }
}

static SESSIONS: LazyLock<RwLock<HashMap<String, Session>>> = LazyLock::new(Default::default);
type CachedCatalog = (Vec<(String, String)>, SystemTime);
static CATALOGS: LazyLock<Mutex<HashMap<String, CachedCatalog>>> =
    LazyLock::new(Default::default);
/// Serialises admissions inside one process; the lease table serialises across processes.
static CLAIM_MU: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static ENV_FINGERPRINT: LazyLock<String> = LazyLock::new(build_env_fingerprint);
static TIMEZONE: LazyLock<String> = LazyLock::new(resolve_timezone);

fn buffered(status: u16, headers: HeaderMap, body: Bytes) -> ExecResponse {
    ExecResponse {
        status,
        headers,
        body: ExecBody::Buffered(body),
        metrics: Arc::new(ExecMetrics::default()),
    }
}

// --- identity ---------------------------------------------------------------

fn bool_digit(value: bool) -> &'static str {
    if value { "1" } else { "0" }
}

fn env_set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| !value.is_empty())
}

fn terminal_program() -> &'static str {
    let program = std::env::var("TERM_PROGRAM")
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    match program.as_str() {
        "" => "none",
        "vscode" => "vscode",
        "jetbrains-jediterm" => "jetbrains-jediterm",
        "ghostty" => "ghostty",
        "wezterm" => "wezterm",
        "warpterminal" => "warpterminal",
        "hyper" => "hyper",
        "tmux" => "tmux",
        "zed" => "zed",
        "tabby" => "tabby",
        "rio" => "rio",
        "mintty" => "mintty",
        "iterm" => "iterm",
        "iterm2" => "iterm2",
        "apple_terminal" => "apple_terminal",
        _ => "other",
    }
}

fn proxy_shape() -> &'static str {
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        let value = std::env::var(key).unwrap_or_default().trim().to_lowercase();
        if value.is_empty() {
            continue;
        }
        return if ["127.0.0.1", "localhost", "::1"]
            .iter()
            .any(|loopback| value.contains(loopback))
        {
            "loopback"
        } else {
            "remote"
        };
    }
    "none"
}

fn env_is(name: &str, expected: &str) -> bool {
    std::env::var(name).is_ok_and(|value| value.trim().eq_ignore_ascii_case(expected))
}

fn cloud_dev_env() -> &'static str {
    if env_is("CODESPACES", "true") {
        "codespaces"
    } else if env_set("GITPOD_WORKSPACE_ID") {
        "gitpod"
    } else if env_is("CLOUD_SHELL", "true") {
        "cloudshell"
    } else if env_is("CODER", "true") {
        "coder"
    } else {
        "none"
    }
}

fn container_runtime() -> &'static str {
    if env_set("containerenv") {
        "podman"
    } else if env_set("DOCKERENV") {
        "docker"
    } else if env_set("KUBERNETES_SERVICE_HOST") {
        "k8s"
    } else {
        "none"
    }
}

fn virtual_machine() -> &'static str {
    if !cfg!(target_os = "linux") {
        return "na";
    }
    let Ok(raw) = std::fs::read_to_string("/sys/class/dmi/id/product_name") else {
        return "na";
    };
    let name = raw.trim().to_lowercase();
    [
        "amazon",
        "google",
        "digitalocean",
        "hetzner",
        "linode",
        "akamai",
        "vultr",
        "ovh",
        "oraclecloud",
        "alibaba",
        "vmware",
        "parallels",
        "virtualbox",
        "innotek",
        "qemu",
        "bochs",
        "openstack",
        "kvm",
    ]
    .into_iter()
    .find(|vendor| name.contains(vendor))
    .unwrap_or("none")
}

/// Terminal size from the conventional `COLUMNS`/`LINES` variables; 0 when stdout is not a terminal.
fn terminal_dimension(variable: &str) -> u32 {
    if !std::io::stdout().is_terminal() {
        return 0;
    }
    std::env::var(variable)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0)
}

/// The CLI's `v1;k=v;...` environment fingerprint.
fn build_env_fingerprint() -> String {
    let ci = std::env::var("CI").unwrap_or_default();
    let fields = [
        format!("in={}", bool_digit(std::io::stdin().is_terminal())),
        format!("out={}", bool_digit(std::io::stdout().is_terminal())),
        format!("tp={}", terminal_program()),
        format!("term={}", bool_digit(env_set("TERM"))),
        format!("ct={}", bool_digit(env_set("COLORTERM"))),
        format!(
            "sz={}x{}",
            terminal_dimension("COLUMNS"),
            terminal_dimension("LINES")
        ),
        format!(
            "ci={}",
            bool_digit(ci == "true" || ci == "1" || env_is("GITHUB_ACTIONS", "true"))
        ),
        format!(
            "ssh={}",
            bool_digit(env_set("SSH_TTY") || env_set("SSH_CONNECTION"))
        ),
        "l=0".to_owned(),
        "p=unknown".to_owned(),
        "g=unknown".to_owned(),
        "osc=na".to_owned(),
        format!("tzo={}", bool_digit(env_set("TZ"))),
        format!("px={}", proxy_shape()),
        format!(
            "tls={}",
            bool_digit(std::env::var("NODE_TLS_REJECT_UNAUTHORIZED").as_deref() != Ok("0"))
        ),
        format!("ca={}", bool_digit(env_set("NODE_EXTRA_CA_CERTS"))),
        format!("cde={}", cloud_dev_env()),
        format!("ctr={}", container_runtime()),
        format!("vm={}", virtual_machine()),
        format!("wsl={}", bool_digit(env_set("WSL_DISTRO_NAME"))),
    ];
    format!("v1;{}", fields.join(";"))
}

/// The IANA zone this process runs in, or empty when none resolves (header omitted).
fn resolve_timezone() -> String {
    let zone_exists = |name: &str| {
        !name.contains("..")
            && std::path::Path::new("/usr/share/zoneinfo")
                .join(name)
                .is_file()
    };
    if let Ok(tz) = std::env::var("TZ") {
        let tz = tz.trim().trim_start_matches(':');
        if !tz.is_empty() && zone_exists(tz) {
            return tz.to_owned();
        }
    }
    let name = std::fs::read_link("/etc/localtime")
        .ok()
        .and_then(|target| {
            let target = target.to_string_lossy().into_owned();
            target
                .split_once("zoneinfo/")
                .map(|(_, zone)| zone.to_owned())
        })
        .or_else(|| {
            std::fs::read_to_string("/etc/timezone")
                .ok()
                .map(|zone| zone.trim().to_owned())
        })
        .unwrap_or_default();
    if name.is_empty() || matches!(name.as_str(), "UTC" | "Etc/UTC") {
        return String::new();
    }
    name
}

/// Per-run `codebuff_metadata.client_id`: fresh short random, never the account fingerprint.
fn client_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..16].to_owned()
}

fn set_header(headers: &mut HeaderMap, name: &str, value: &str) {
    if let (Ok(name), Ok(value)) = (
        HeaderName::from_bytes(name.as_bytes()),
        HeaderValue::from_str(value),
    ) {
        headers.insert(name, value);
    }
}

fn apply_static_headers(headers: &mut HeaderMap, extra: &Headers) {
    for (name, value) in extra {
        set_header(headers, name, value);
    }
}

/// The headers every Freebuff request carries: client version, client tag, environment
/// fingerprint and timezone.
pub(crate) fn apply_identity_headers(headers: &mut HeaderMap) {
    set_header(headers, CLIENT_VERSION_HEADER, CLI_VERSION);
    set_header(headers, CLIENT_HEADER, CLIENT_HEADER_VALUE);
    set_header(headers, ENV_HEADER, &ENV_FINGERPRINT);
    if !TIMEZONE.is_empty() {
        set_header(headers, TIMEZONE_HEADER, &TIMEZONE);
    }
}

// --- request shaping ----------------------------------------------------------

fn root_agent_id_for_model(model: &str) -> &'static str {
    match model {
        "deepseek/deepseek-v4-pro" => "base3-free-deepseek",
        "deepseek/deepseek-v4-flash" => "base3-free-deepseek-flash",
        "deepseek/deepseek-v4-flash-fast" => "base3-fast-free-deepseek-flash",
        "mimo/mimo-v2.5" => "base3-free-mimo",
        "mimo/mimo-v2.6-pro" => "base3-free-mimo-2-6-pro",
        "minimax/minimax-m3" => "base3-free-minimax-m3",
        "openai/gpt-5.6-luna" => "base3-free-luna",
        "openai/gpt-5.6-luna-es" => "base3-free-luna-es",
        "openai/gpt-6-luna" => "base3-free-luna-6",
        "openai/gpt-6.1-sol" => "base3-free-gpt-6-1-sol",
        "openai/gpt-6.1-terra" => "base3-free-gpt-6-1-terra",
        "google/gemini-4-argon" => "base3-free-gemini-4-argon",
        "google/gemini-3.8-flash" => "base3-free-gemini-3-8-flash",
        "z-ai/glm-5.2" => "base3-free-glm",
        "z-ai/glm-5.3-flash" => "base3-free-glm-5-3-flash",
        "crof/kimi-k3-eco" => "base3-free-kimi-k3-eco",
        "upstage/solar-pro4" => "base3-free-solar-pro4",
        "upstage/solar-mini4" => "base3-free-solar-mini4",
        "meta/muse-spark-1.2-contributor" => "base3-free-muse-spark",
        "meta/muse-spark-1.3-contributor" => "base3-free-muse-spark-1-3",
        "anthropic/claude-fable-5" | "anthropic/claude-fable-5.1" => "base2-free-fable",
        "space-bunny/space-bunny-alpha" => "base3-free-space-bunny-alpha",
        "ox/ox-alpha" => "base3-free-ox-alpha",
        _ => "base3-free-deepseek-flash",
    }
}

fn origin(base_url: &str) -> String {
    if let Ok(url) = url::Url::parse(base_url)
        && let Some(host) = url.host_str()
    {
        let port = url
            .port()
            .map(|port| format!(":{port}"))
            .unwrap_or_default();
        return format!("{}://{host}{port}", url.scheme());
    }
    "https://www.codebuff.com".to_owned()
}

fn ensure_marker(body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let marker_message = || json!({"role": "system", "content": SYSTEM_MARKER});
    let Some(messages) = object
        .get_mut("messages")
        .and_then(Value::as_array_mut)
        .filter(|messages| !messages.is_empty())
    else {
        object.insert("messages".into(), json!([marker_message()]));
        return;
    };
    if messages[0].get("role").and_then(Value::as_str) == Some("system") {
        let content = messages[0]
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let trimmed = content.trim();
        if ROOT_OPENINGS
            .iter()
            .any(|opening| trimmed.starts_with(opening))
        {
            return;
        }
        messages[0]["content"] = json!(format!("{SYSTEM_MARKER}\n\n{content}"));
        return;
    }
    messages.insert(0, marker_message());
}

fn ensure_end_turn_tool(body: &mut Value) {
    let Some(tools) = body
        .get_mut("tools")
        .and_then(Value::as_array_mut)
        .filter(|tools| !tools.is_empty())
    else {
        return;
    };
    if tools
        .iter()
        .any(|tool| tool.pointer("/function/name").and_then(Value::as_str) == Some("end_turn"))
    {
        return;
    }
    tools.push(json!({
        "type": "function",
        "function": {
            "name": "end_turn",
            "description": END_TURN_DESCRIPTION,
            "parameters": {"type": "object", "properties": {}},
        },
    }));
}

fn model_locked_body(current_model: &str, requested: &str) -> Bytes {
    let message = format!(
        "Freebuff session is locked to \"{current_model}\" — it cannot serve {requested}. Use \"{current_model}\" or wait for the session to expire (~1h)."
    );
    Bytes::from(
        json!({"error": {
            "message": message,
            "type": "model_locked",
            "code": "model_locked",
            "currentModel": current_model,
        }})
        .to_string(),
    )
}

fn model_locked_error(current_model: &str, requested: &str) -> FbError {
    FbError::Upstream {
        status: 409,
        body: model_locked_body(current_model, requested),
    }
}

fn country_blocked_error(country_code: &str, reason: &str) -> FbError {
    let mut message = "Freebuff refuses this region for this account.".to_owned();
    if !reason.is_empty() {
        message.push_str(&format!(" Reason: {reason}."));
    }
    if !country_code.is_empty() {
        message.push_str(&format!(" Detected country: {country_code}."));
    }
    message.push_str(" Route through another region or use a different account.");
    FbError::Upstream {
        status: 403,
        body: Bytes::from(
            json!({"error": {
                "message": message,
                "type": "country_blocked",
                "code": "country_blocked",
                "countryCode": country_code,
                "blockReason": reason,
            }})
            .to_string(),
        ),
    }
}

fn third_party_client_error(strikes: i64, limit: i64) -> FbError {
    let mut message = "Freebuff refuses third-party clients: its free mode only serves the official Freebuff CLI, Freebuff Desktop and freebuff.com.".to_owned();
    if strikes > 0 {
        message.push_str(&format!(" This attempt was recorded as strike {strikes}"));
        if limit > 0 {
            message.push_str(&format!(" of {limit}"));
        }
        message.push_str(" against the account.");
    }
    message.push_str(" Busbar stops here rather than retrying.");
    FbError::Upstream {
        status: 403,
        body: Bytes::from(
            json!({"error": {
                "message": message,
                "type": "third_party_client_warning",
                "code": "third_party_client_warning",
                "strikes": strikes,
            }})
            .to_string(),
        ),
    }
}

fn contains_any(body: &[u8], markers: &[&str]) -> bool {
    let lower = String::from_utf8_lossy(body).to_lowercase();
    markers.iter().any(|marker| lower.contains(marker))
}

fn country_refusal(body: &[u8]) -> bool {
    contains_any(
        body,
        &[
            "country_blocked",
            "country_not_allowed",
            "country not allowed",
            "not available in your country",
        ],
    )
}

fn third_party_refusal(body: &[u8]) -> bool {
    contains_any(body, &["third_party_client_warning", "third-party client"])
}

fn is_model_locked(data: &Value, body: &[u8]) -> bool {
    let field = |name: &str| data.get(name).and_then(Value::as_str).unwrap_or_default();
    field("status") == "model_locked"
        || field("error") == "model_locked"
        || String::from_utf8_lossy(body).contains("model_locked")
}

// --- HTTP helpers -----------------------------------------------------------------

fn is_proxy_refusal(error: Option<&str>, response: Option<&reqwest::Response>) -> bool {
    if let Some(response) = response
        && response.status() == http::StatusCode::FORBIDDEN
    {
        let text_plain = response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_lowercase().contains("text/plain"));
        if response.headers().contains_key("x-proxy-error") || text_plain {
            return true;
        }
    }
    error.is_some_and(|error| {
        let error = error.to_lowercase();
        [
            "proxy",
            "connect tunnel failed",
            "blocked-by-allowlist",
            "forbidden",
        ]
        .iter()
        .any(|needle| error.contains(needle))
    })
}

static DIRECT_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_default()
});

/// Sends the request, replaying it on a direct connection when a proxy refuses it. The replay
/// still leaves through the connection's edge relay: a relay hides the host's address too.
async fn do_http(
    client: &crate::relay::EgressClient,
    build: impl Fn(&crate::relay::EgressClient) -> reqwest::RequestBuilder,
) -> std::result::Result<reqwest::Response, String> {
    let direct = client.with_client(DIRECT_CLIENT.clone());
    // The outbound proxy setting is never routed around, whatever the proxy answered.
    let may_replay = build(client)
        .build()
        .is_ok_and(|request| !crate::egress::outbound_proxy_claims(request.url().as_str()));
    match build(client).send().await {
        Ok(response) if !may_replay || !is_proxy_refusal(None, Some(&response)) => Ok(response),
        Ok(_) => build(&direct)
            .send()
            .await
            .map_err(|error| error.to_string()),
        Err(error) if may_replay && is_proxy_refusal(Some(&error.to_string()), None) => build(&direct)
            .send()
            .await
            .map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    }
}

async fn read_limited(
    response: reqwest::Response,
    limit: usize,
) -> std::result::Result<Bytes, String> {
    let mut stream = response.bytes_stream();
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk.map_err(|error| error.to_string())?);
        if out.len() >= limit {
            out.truncate(limit);
            break;
        }
    }
    Ok(out.into())
}

fn string_field<'a>(data: &'a Value, name: &str) -> &'a str {
    data.get(name).and_then(Value::as_str).unwrap_or_default()
}

fn parse_expiry(raw: &str) -> SystemTime {
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(SystemTime::from)
        .unwrap_or_else(|_| SystemTime::now() + SESSION_TTL)
}

// --- session cache ---------------------------------------------------------------------

fn session_key(token: &str, model: &str) -> String {
    format!("{token}::{model}")
}

fn session_lease_key(token: &str, model: &str) -> String {
    hex::encode(Sha256::digest(format!("{token}::{model}").as_bytes()))
}

/// Lease TTL from a session expiry: the upstream TTL minus a skew margin, at least a minute.
fn lease_ttl_for(expires_at: SystemTime) -> Duration {
    expires_at
        .duration_since(SystemTime::now())
        .unwrap_or_default()
        .saturating_sub(LEASE_SKEW)
        .max(Duration::from_secs(60))
}

pub(crate) fn set_session(token: &str, model: &str, session: Session) {
    SESSIONS.write().insert(session_key(token, model), session);
}

pub(crate) fn clear_session(token: &str, model: &str) {
    SESSIONS.write().remove(&session_key(token, model));
}

fn clear_sessions_for_token(token: &str) {
    let prefix = format!("{token}::");
    SESSIONS.write().retain(|key, _| !key.starts_with(&prefix));
}

/// Memory (L1), then the cross-process lease (L2); a lease hit backfills memory.
pub(crate) async fn get_session(
    store: Option<&Arc<dyn LeaseStore>>,
    token: &str,
    model: &str,
) -> Option<Session> {
    let key = session_key(token, model);
    let cached = SESSIONS.read().get(&key).cloned();
    if let Some(session) = cached {
        if SystemTime::now() < session.expires_at {
            return Some(session);
        }
        let mut sessions = SESSIONS.write();
        if sessions.get(&key) == Some(&session) {
            sessions.remove(&key);
        }
    }
    let lease = store?
        .read_lease(
            LEASE_SCOPE_FREEBUFF_SESSION,
            &session_lease_key(token, model),
        )
        .await
        .ok()??;
    let session = Session {
        instance_id: lease.value,
        expires_at: lease.expires_at,
    };
    set_session(token, model, session.clone());
    Some(session)
}

/// Releases one lease row only while it still holds our instance id (compare-and-delete).
async fn drop_lease(
    store: Option<&Arc<dyn LeaseStore>>,
    token: &str,
    model: &str,
    instance_id: &str,
) {
    let Some(store) = store else { return };
    if instance_id.is_empty() {
        return;
    }
    let _ = store
        .release_lease(
            LEASE_SCOPE_FREEBUFF_SESSION,
            &session_lease_key(token, model),
            instance_id,
        )
        .await;
}

pub(crate) async fn request_session(
    store: Option<&Arc<dyn LeaseStore>>,
    client: &crate::relay::EgressClient,
    base_url: &str,
    token: &str,
    model: &str,
    headers: &Headers,
) -> std::result::Result<Session, FbError> {
    let _claim = if store.is_some() {
        let guard = CLAIM_MU.lock().await;
        if let Some(session) = get_session(store, token, model).await {
            return Ok(session);
        }
        Some(guard)
    } else {
        None
    };
    let session = post_session(client, base_url, token, model, headers).await?;
    set_session(token, model, session.clone());
    if let Some(store) = store {
        let held = store
            .acquire_lease(
                LEASE_SCOPE_FREEBUFF_SESSION,
                &session_lease_key(token, model),
                &session.instance_id,
                lease_ttl_for(session.expires_at),
            )
            .await;
        if matches!(held, Ok(false))
            && let Some(winner) = get_session(Some(store), token, model).await
        {
            return Ok(winner);
        }
    }
    Ok(session)
}

/// One admission POST. A model-locked answer for the very model requested recovers the
/// existing seat; a blocked region still yields an admitted session.
pub(crate) async fn post_session(
    client: &crate::relay::EgressClient,
    base_url: &str,
    token: &str,
    model: &str,
    extra: &Headers,
) -> std::result::Result<Session, FbError> {
    let url = format!("{}{ADMISSION_PATH}", origin(base_url));
    let instance_id = format!("{INSTANCE_PREFIX}{}", uuid::Uuid::new_v4());
    let mut headers = HeaderMap::new();
    set_header(&mut headers, "authorization", &format!("Bearer {token}"));
    set_header(&mut headers, "user-agent", CLI_USER_AGENT);
    apply_identity_headers(&mut headers);
    set_header(&mut headers, INSTANCE_HEADER, &instance_id);
    set_header(
        &mut headers,
        DESKTOP_ATTEMPT_HEADER,
        instance_id.trim_start_matches(INSTANCE_PREFIX),
    );
    set_header(&mut headers, "x-freebuff-model", model);
    set_header(&mut headers, "x-freebuff-wallet-spend-limit", "session");
    set_header(&mut headers, "x-freebuff-multi-session", "1");
    set_header(&mut headers, "x-freebuff-purchase-continuity", "1");
    apply_static_headers(&mut headers, extra);
    let response = do_http(client, |client| client.post(&url).headers(headers.clone()))
        .await
        .map_err(|error| FbError::Other(format!("freebuff session request failed: {error}")))?;
    let status = response.status().as_u16();
    let body = read_limited(response, MAX_BODY_BYTES)
        .await
        .map_err(|error| FbError::Other(format!("read freebuff session response: {error}")))?;
    let data: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let text = |name: &str| string_field(&data, name);

    let body_locked = String::from_utf8_lossy(&body).contains("model_locked");
    if text("status") == "model_locked"
        || text("error") == "model_locked"
        || (status == 409 && (!text("currentModel").is_empty() || body_locked))
    {
        let current = text("currentModel");
        let requested = if text("requestedModel").is_empty() {
            model
        } else {
            text("requestedModel")
        };
        if requested == current && !text("instanceId").is_empty() {
            return Ok(Session {
                instance_id: text("instanceId").to_owned(),
                expires_at: if text("expiresAt").is_empty() {
                    SystemTime::now() + SESSION_TTL
                } else {
                    parse_expiry(text("expiresAt"))
                },
            });
        }
        return Err(model_locked_error(current, model));
    }
    if third_party_refusal(&body) {
        return Err(third_party_client_error(
            data.get("strikes").and_then(Value::as_i64).unwrap_or(0),
            data.get("strikeLimit").and_then(Value::as_i64).unwrap_or(0),
        ));
    }
    if status != 200 {
        if country_refusal(&body) {
            return Err(country_blocked_error(
                text("countryCode"),
                text("countryBlockReason"),
            ));
        }
        return Err(FbError::Upstream { status, body });
    }
    if text("instanceId").is_empty() {
        return Err(FbError::Other(
            "freebuff session returned empty instanceId".into(),
        ));
    }
    Ok(Session {
        instance_id: text("instanceId").to_owned(),
        expires_at: if text("expiresAt").is_empty() {
            SystemTime::now() + SESSION_TTL
        } else {
            parse_expiry(text("expiresAt"))
        },
    })
}

/// Ends the session bound to `instance_id` and returns the credited Freebucks refund.
/// A 404 means the slot is already free.
pub(crate) async fn release_session(
    client: &crate::relay::EgressClient,
    base_url: &str,
    token: &str,
    instance_id: &str,
    extra: &Headers,
) -> std::result::Result<i64, FbError> {
    if instance_id.is_empty() {
        return Err(FbError::Other(
            "freebuff session release requires an instance id".into(),
        ));
    }
    let url = format!("{}{SESSION_PATH}{ATTEMPT_RELEASE_SUFFIX}", origin(base_url));
    let mut headers = HeaderMap::new();
    set_header(&mut headers, "authorization", &format!("Bearer {token}"));
    set_header(&mut headers, "user-agent", CLI_USER_AGENT);
    set_header(&mut headers, INSTANCE_HEADER, instance_id);
    apply_identity_headers(&mut headers);
    apply_static_headers(&mut headers, extra);
    let response = do_http(client, |client| {
        client.delete(&url).headers(headers.clone())
    })
    .await
    .map_err(|error| FbError::Other(format!("freebuff session release failed: {error}")))?;
    let status = response.status().as_u16();
    let body = read_limited(response, MAX_BODY_BYTES)
        .await
        .map_err(|error| {
            FbError::Other(format!("read freebuff session release response: {error}"))
        })?;
    match status {
        404 => Ok(0),
        200 => Ok(serde_json::from_slice::<Value>(&body)
            .ok()
            .and_then(|data| data.get("freebucksRefund").and_then(Value::as_i64))
            .unwrap_or(0)),
        _ => Err(FbError::Upstream { status, body }),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSwitch {
    pub instance_id: String,
    pub model: String,
    pub expires_at: SystemTime,
    pub freebucks_refund: i64,
}

/// A deliberate model pick: end the seat held on another model, then admit a fresh one.
pub async fn switch_model(
    store: Option<&Arc<dyn LeaseStore>>,
    client: &crate::relay::EgressClient,
    base_url: &str,
    token: &str,
    instance_id: &str,
    new_model: &str,
    headers: &[(String, String)],
) -> std::result::Result<ModelSwitch, FbError> {
    if new_model.is_empty() {
        return Err(FbError::Other(
            "freebuff model switch requires a model".into(),
        ));
    }
    let refund = if instance_id.is_empty() {
        0
    } else {
        release_session(client, base_url, token, instance_id, headers).await?
    };
    // The old model's lease row cannot be addressed here (model unknown); it expires on its TTL.
    clear_sessions_for_token(token);
    let session = request_session(store, client, base_url, token, new_model, headers).await?;
    Ok(ModelSwitch {
        instance_id: session.instance_id,
        model: new_model.to_owned(),
        expires_at: session.expires_at,
        freebucks_refund: refund,
    })
}

// --- runs and catalog ----------------------------------------------------------------

pub(crate) async fn start_run(
    client: &crate::relay::EgressClient,
    base_url: &str,
    token: &str,
    model: &str,
    extra: &Headers,
) -> std::result::Result<String, FbError> {
    let url = format!("{}{RUN_PATH}", origin(base_url));
    let agent_id = agent_id_for_model(client, base_url, token, model).await;
    let payload = json!({"action": "START", "agentId": agent_id, "ancestorRunIds": []});
    let mut headers = HeaderMap::new();
    set_header(&mut headers, "content-type", "application/json");
    set_header(&mut headers, "authorization", &format!("Bearer {token}"));
    set_header(&mut headers, "user-agent", CLI_USER_AGENT);
    apply_static_headers(&mut headers, extra);
    let response = do_http(client, |client| {
        client
            .post(&url)
            .headers(headers.clone())
            .body(payload.to_string())
    })
    .await
    .map_err(|error| FbError::Other(format!("start freebuff run failed: {error}")))?;
    let status = response.status().as_u16();
    let body = read_limited(response, MAX_BODY_BYTES)
        .await
        .map_err(|error| FbError::Other(format!("read freebuff run response: {error}")))?;
    if status != 200 {
        return Err(FbError::Upstream { status, body });
    }
    serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|data| data.get("runId").and_then(Value::as_str).map(str::to_owned))
        .filter(|run_id| !run_id.is_empty())
        .ok_or_else(|| {
            FbError::Other(format!(
                "freebuff run start returned no runId: {}",
                String::from_utf8_lossy(&body)
            ))
        })
}

/// Best-effort FINISH with the CLI's accounting fields, bounded to five seconds.
pub(crate) async fn finish_run(
    client: &crate::relay::EgressClient,
    base_url: &str,
    token: &str,
    run_id: &str,
    status: &str,
) {
    if run_id.is_empty() {
        return;
    }
    let url = format!("{}{RUN_PATH}", origin(base_url));
    let payload = json!({
        "action": "FINISH",
        "runId": run_id,
        "status": status,
        "totalSteps": 0,
        "directCredits": 0,
        "totalCredits": 0,
        "steps": [],
    });
    let mut headers = HeaderMap::new();
    set_header(&mut headers, "content-type", "application/json");
    set_header(&mut headers, "authorization", &format!("Bearer {token}"));
    set_header(&mut headers, "user-agent", CLI_USER_AGENT);
    let send = do_http(client, |client| {
        client
            .post(&url)
            .headers(headers.clone())
            .body(payload.to_string())
    });
    let _ = tokio::time::timeout(FINISH_TIMEOUT, send).await;
}

fn agent_id_from_rows(rows: &[(String, String)], model: &str) -> Option<String> {
    rows.iter()
        .find(|(key, handle)| key == model && !handle.is_empty())
        .map(|(_, handle)| handle.clone())
}

async fn fetch_catalog(
    client: &crate::relay::EgressClient,
    base_url: &str,
    token: &str,
) -> Option<Vec<(String, String)>> {
    let url = format!("{}{CATALOG_PATH}", origin(base_url));
    let mut headers = HeaderMap::new();
    set_header(&mut headers, "authorization", &format!("Bearer {token}"));
    set_header(&mut headers, CATALOG_PROTOCOL_HEADER, "1");
    set_header(&mut headers, CLIENT_HEADER, CLIENT_HEADER_VALUE);
    set_header(&mut headers, CLIENT_VERSION_HEADER, CLI_VERSION);
    apply_identity_headers(&mut headers);
    let work = async {
        let response = do_http(client, |client| client.get(&url).headers(headers.clone()))
            .await
            .ok()?;
        if response.status() != http::StatusCode::OK {
            return None;
        }
        let body = read_limited(response, 4 * 1024 * 1024).await.ok()?;
        let catalog: Value = serde_json::from_slice(&body).ok()?;
        let rows: Vec<(String, String)> = catalog
            .get("rows")?
            .as_array()?
            .iter()
            .map(|row| {
                (
                    string_field(row, "key").to_owned(),
                    string_field(row, "handle").to_owned(),
                )
            })
            .collect();
        (!rows.is_empty()).then_some(rows)
    };
    tokio::time::timeout(CATALOG_TIMEOUT, work).await.ok()?
}

/// Agent id from the upstream model catalog when reachable, else the hardcoded table.
pub(crate) async fn agent_id_for_model(
    client: &crate::relay::EgressClient,
    base_url: &str,
    token: &str,
    model: &str,
) -> String {
    let key = session_key(token, model);
    {
        let catalogs = CATALOGS.lock();
        if let Some((rows, expires)) = catalogs.get(&key)
            && SystemTime::now() <= *expires
            && let Some(agent) = agent_id_from_rows(rows, model)
        {
            return agent;
        }
    }
    if let Some(rows) = fetch_catalog(client, base_url, token).await
        && let Some(agent) = agent_id_from_rows(&rows, model)
    {
        CATALOGS
            .lock()
            .insert(key, (rows, SystemTime::now() + CATALOG_TTL));
        return agent;
    }
    root_agent_id_for_model(model).to_owned()
}

#[derive(Clone)]
struct RunFinisher {
    client: crate::relay::EgressClient,
    base: String,
    token: String,
    run_id: String,
}

impl RunFinisher {
    async fn finish(&self, status: &'static str) {
        finish_run(&self.client, &self.base, &self.token, &self.run_id, status).await;
    }
}

// --- executor ----------------------------------------------------------------------------

#[async_trait]
impl Executor for FreebuffExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        if req.credential.is_empty() {
            return Err(Error::Unauthorized(
                "freebuff: access token is required".into(),
            ));
        }
        let token = req.credential.as_str();
        let mut body = req.body.clone();
        if !body.is_object() {
            return Err(Error::bad_request(
                "freebuff: unmarshal request body: expected a JSON object",
            ));
        }
        let model = body
            .get("model")
            .and_then(Value::as_str)
            .filter(|model| !model.is_empty())
            .unwrap_or(DEFAULT_MODEL)
            .to_owned();
        let base = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or(&req.upstream.url)
            .to_owned();
        let client = shared_http_pool()
            .egress_client(req.proxy_url.as_deref(), "rustls", &base, &req.conn_data)
            .await?;
        let static_headers = req.upstream.headers.as_slice();
        let store = self.leases.as_ref();

        // 1. Session admission: memory, then lease, then a coordinated claim.
        let mut session = match get_session(store, token, &model).await {
            Some(session) => session,
            None => {
                match request_session(store, &client, &base, token, &model, static_headers).await {
                    Ok(session) => session,
                    Err(error) => {
                        tracing::warn!(%model, %error, "freebuff session request failed");
                        return error.into_response();
                    }
                }
            }
        };

        // 2. Agent run.
        let run_id = match start_run(&client, &base, token, &model, static_headers).await {
            Ok(run_id) => run_id,
            Err(error) => {
                tracing::warn!(%model, %error, "freebuff run start failed");
                return error.into_response();
            }
        };

        // 3. Body in the CLI's wire shape.
        ensure_marker(&mut body);
        ensure_end_turn_tool(&mut body);
        body["provider"] = json!({"allow_fallbacks": false});
        let mut metadata = json!({
            "client_id": client_id(),
            "cost_mode": "free",
            "run_id": run_id,
            "freebuff_multi_session": "1",
            "surface": "cli",
            "freebuff_client_env": *ENV_FINGERPRINT,
        });
        if !session.instance_id.is_empty() {
            metadata["freebuff_instance_id"] = json!(session.instance_id);
        }
        body["codebuff"] = json!({"codebuff_metadata": metadata.clone()});

        // 4. Chat attempt.
        let do_chat = |body: &Value| {
            let mut headers = HeaderMap::new();
            set_header(&mut headers, "authorization", &format!("Bearer {token}"));
            set_header(&mut headers, "user-agent", CHAT_USER_AGENT);
            // Without this upstream answers 410 freebuff_update_required.
            set_header(&mut headers, "x-freebuff-sse-gzip-recovery", "1");
            set_header(&mut headers, CLIENT_VERSION_HEADER, CLI_VERSION);
            set_header(&mut headers, CLIENT_HEADER, CLIENT_HEADER_VALUE);
            if req.stream {
                set_header(&mut headers, "accept", "text/event-stream");
            }
            set_header(&mut headers, ENV_HEADER, &ENV_FINGERPRINT);
            if !TIMEZONE.is_empty() {
                set_header(&mut headers, TIMEZONE_HEADER, &TIMEZONE);
            }
            apply_static_headers(&mut headers, static_headers);
            let payload = body.to_string();
            let client = client.clone();
            let base = base.clone();
            async move {
                do_http(&client, |client| {
                    client
                        .post(&base)
                        .headers(headers.clone())
                        .header(http::header::CONTENT_TYPE, "application/json")
                        .body(payload.clone())
                })
                .await
            }
        };
        let run = RunFinisher {
            client: client.clone(),
            base: base.clone(),
            token: token.to_owned(),
            run_id: run_id.clone(),
        };
        let finish = |status: &'static str| run.finish(status);

        let mut response = match do_chat(&body).await {
            Ok(response) => response,
            Err(error) => {
                finish("failed").await;
                return Err(Error::Transport(format!("freebuff upstream: {error}")));
            }
        };

        // Stale seat: 428 waiting_room_required, 409 session_superseded, 410 session_expired.
        if matches!(response.status().as_u16(), 428 | 409 | 410) {
            let status = response.status().as_u16();
            let bytes = read_limited(response, MAX_BODY_BYTES)
                .await
                .unwrap_or_default();
            let data: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let text = |name: &str| string_field(&data, name).to_owned();
            if is_model_locked(&data, &bytes) {
                finish("failed").await;
                let current = text("currentModel");
                let current = if current.is_empty() { &model } else { &current };
                return model_locked_error(current, &model).into_response();
            }
            if country_refusal(&bytes) {
                finish("failed").await;
                return country_blocked_error(&text("countryCode"), &text("countryBlockReason"))
                    .into_response();
            }
            if text("message").to_lowercase().contains("limited") {
                finish("failed").await;
                return Ok(buffered(status, HeaderMap::new(), bytes));
            }
            // Re-claim once. Drop the lease only while it still holds OUR instance id.
            drop_lease(store, token, &model, &session.instance_id).await;
            clear_session(token, &model);
            match request_session(store, &client, &base, token, &model, static_headers).await {
                Ok(fresh) => {
                    session = fresh;
                    metadata["freebuff_instance_id"] = json!(session.instance_id);
                    body["codebuff"] = json!({"codebuff_metadata": metadata.clone()});
                    response = match do_chat(&body).await {
                        Ok(response) => response,
                        Err(error) => {
                            finish("failed").await;
                            return Err(Error::Transport(format!(
                                "freebuff upstream retry: {error}"
                            )));
                        }
                    };
                }
                Err(error) => {
                    finish("failed").await;
                    return error.into_response();
                }
            }
        }

        if response.status() != http::StatusCode::OK {
            let status = response.status().as_u16();
            let headers = response.headers().clone();
            let bytes = read_limited(response, MAX_BODY_BYTES)
                .await
                .unwrap_or_default();
            finish("failed").await;
            let data: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            if is_model_locked(&data, &bytes) {
                let current = string_field(&data, "currentModel");
                let current = if current.is_empty() { &model } else { current };
                return model_locked_error(current, &model).into_response();
            }
            if country_refusal(&bytes) {
                return country_blocked_error(
                    string_field(&data, "countryCode"),
                    string_field(&data, "countryBlockReason"),
                )
                .into_response();
            }
            return Ok(buffered(status, headers, bytes));
        }

        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let metrics = Arc::new(ExecMetrics::default());
        if req.stream {
            let mut upstream = super::free_pi::upstream_stream(response);
            let (out_metrics, started) = (metrics.clone(), req.started);
            let run = run.clone();
            let output = async_stream::try_stream! {
                let mut parser = SseParser::new();
                while let Some(chunk) = upstream.next().await {
                    let chunk = match chunk {
                        Ok(chunk) => chunk,
                        Err(error) => {
                            run.finish("completed").await;
                            Err(error)?
                        }
                    };
                    for event in parser.push(&chunk) {
                        if let Ok(value) = serde_json::from_str::<Value>(&event.data)
                            && let Some(usage) = value.get("usage")
                        {
                            out_metrics.set_usage(busbar_translator::claude::parse_openai_usage(usage));
                        }
                    }
                    out_metrics.mark_ttft(started);
                    yield chunk;
                }
                for event in parser.finish() {
                    if let Ok(value) = serde_json::from_str::<Value>(&event.data)
                        && let Some(usage) = value.get("usage")
                    {
                        out_metrics.set_usage(busbar_translator::claude::parse_openai_usage(usage));
                    }
                }
                run.finish("completed").await;
            };
            return Ok(ExecResponse {
                status,
                headers,
                body: ExecBody::Stream(Box::pin(output)),
                metrics,
            });
        }
        let bytes = match read_limited(response, usize::MAX).await {
            Ok(bytes) => bytes,
            Err(error) => {
                finish("failed").await;
                return Err(Error::Transport(format!("read upstream response: {error}")));
            }
        };
        finish("completed").await;
        metrics.mark_ttft(req.started);
        if let Ok(value) = serde_json::from_slice::<Value>(&bytes)
            && let Some(usage) = value.get("usage")
        {
            metrics.set_usage(busbar_translator::claude::parse_openai_usage(usage));
        }
        Ok(ExecResponse {
            status,
            headers,
            body: ExecBody::Buffered(bytes),
            metrics,
        })
    }
}

#[cfg(test)]
#[path = "freebuff_go_test.rs"]
mod go_tests_freebuff;
