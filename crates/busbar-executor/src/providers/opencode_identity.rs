//! The identity the OpenCode free tier recognises: session and request ids in the CLI's layout,
//! the fingerprint headers, and the per-installation project id.
//!
//! The gate decodes the 12 hex digits of a `ses_` id and only admits the descending layout the
//! official CLI mints (`~(ts_ms<<12|counter)`, counter 1-63), so an id in any other encoding is
//! re-encoded rather than forwarded, and one downstream conversation keeps mapping to one stable
//! upstream session (the free tier accounts its quota per session).

use parking_lot::{Mutex, MutexGuard};
use rand::Rng;
use regex::Regex;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The official OpenCode v2 fingerprint the free-tier `/inference/openai/v1` API requires.
pub const DEFAULT_UA: &str = "opencode/latest/2.6.4/cli";
/// The pre-v2 identity the keyed lanes (opencode-zen, opencode-go) keep.
pub const DEFAULT_V1_UA: &str = "opencode/1.19.4";

const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

static SESSION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^ses_[0-9a-f]{12}[0-9A-Za-z]{14}$").expect("static pattern"));
static SESSION_DESCENDING_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9a-f]{9}f[c-f][0-9a-f]$").expect("static pattern"));
#[cfg(test)]
static REQUEST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^msg_[0-9a-f]{12}[0-9A-Za-z]{14}$").expect("static pattern"));
static UA_V2_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^opencode/([a-z0-9-]+)/(\d+)\.(\d+)\.(\d+)/([a-z0-9-]+)$")
        .expect("static pattern")
});
static UA_V1_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)opencode/(\d+)\.(\d+)(?:\.(\d+))?").expect("static pattern"));

#[cfg(test)]
pub fn is_session_shape(id: &str) -> bool {
    SESSION_RE.is_match(id)
}

#[cfg(test)]
pub fn is_request_shape(id: &str) -> bool {
    REQUEST_RE.is_match(id)
}

fn random_base62(n: usize) -> String {
    let mut rng = rand::rng();
    (0..n)
        .map(|_| BASE62[rng.random_range(0..BASE62.len())] as char)
        .collect()
}

/// The 12-hex prefix: the low 48 bits of `~(time_ms * 0x1000 + counter)`, as the upstream CLI.
fn descending_time_hex(time_ms: u64, counter: u64) -> String {
    let current = time_ms.wrapping_mul(0x1000).wrapping_add(counter);
    let value = !current & ((1u64 << 48) - 1);
    let bytes: Vec<u8> = (0..6)
        .map(|i| ((value >> (40 - 8 * i)) & 0xff) as u8)
        .collect();
    hex::encode(bytes)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// A descending canonical session id (30 chars). The counter is pinned to 1 like the upstream
/// CLI: the gate rejects a non-small counter with 403 FreeTierError.
pub fn generate_session_id() -> String {
    format!(
        "ses_{}{}",
        descending_time_hex(now_ms(), 1),
        random_base62(14)
    )
}

pub fn generate_request_id() -> String {
    let current = now_ms().wrapping_mul(0x1000).wrapping_add(1);
    let bytes: Vec<u8> = (0..6)
        .map(|i| ((current >> (40 - 8 * i)) & 0xff) as u8)
        .collect();
    format!("msg_{}{}", hex::encode(bytes), random_base62(14))
}

/// Whether `id` is a session the free tier accepts verbatim: the canonical `ses_` shape and the
/// descending time encoding.
pub fn is_canonical_session(id: &str) -> bool {
    let trimmed = id.trim();
    SESSION_RE.is_match(trimmed) && SESSION_DESCENDING_RE.is_match(&trimmed[4..16])
}

/// Salts every derived session with a per-process random value, so a gateway restart mints fresh
/// upstream sessions instead of resuming the risk buckets a previous process burned.
static BOOT_NONCE: LazyLock<[u8; 16]> = LazyLock::new(rand::random);

/// Deterministically maps a downstream session id onto one the upstream accepts. A canonical id
/// is forwarded verbatim; anything else is re-encoded into the descending layout with counter 1.
pub fn translate_session_id(session_id: &str, client_tool: &str) -> String {
    let trimmed = session_id.trim();
    if is_canonical_session(trimmed) {
        return trimmed.to_owned();
    }
    let tool = if client_tool.is_empty() {
        "generic"
    } else {
        client_tool
    };
    let mut hasher = Sha256::new();
    hasher.update(format!("opencode\0{tool}\0{trimmed}").as_bytes());
    hasher.update(*BOOT_NONCE);
    let digest = hasher.finalize();
    let time_value = digest[..5]
        .iter()
        .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte))
        & ((1u64 << 36) - 1);
    let current = time_value * 0x1000 + 1;
    let prefix: Vec<u8> = (0..6)
        .map(|i| ((!current >> (40 - 8 * i)) & 0xff) as u8)
        .collect();
    let tail: String = digest[6..20]
        .iter()
        .map(|byte| BASE62[usize::from(*byte) % 62] as char)
        .collect();
    format!("ses_{}{}", hex::encode(prefix), tail)
}

/// Whether a User-Agent uses the OpenCode v2 shape (`opencode/<channel>/<major>.<minor>.<patch>/<client>`).
pub fn has_valid_version(ua: &str) -> bool {
    UA_V2_RE
        .captures(ua)
        .and_then(|caps| caps[2].parse::<u64>().ok())
        .is_some_and(|major| major >= 2)
}

/// The pre-v2 shape the keyed lanes still speak: `opencode/<major>.<minor>[.patch]`, 1.17 or later.
pub fn has_valid_v1_version(ua: &str) -> bool {
    let Some(caps) = UA_V1_RE.captures(ua) else {
        return false;
    };
    let (Ok(major), Ok(minor)) = (caps[1].parse::<u64>(), caps[2].parse::<u64>()) else {
        return false;
    };
    major > 1 || (major == 1 && minor >= 17)
}

// ---- stable per-key sessions -------------------------------------------------------------

/// Bounds the stable-session map: at the limit the oldest key is evicted. Eviction and expiry are
/// lazy (checked on read), so no background task runs for this cache.
pub const STABLE_SESSION_LIMIT: usize = 1024;
pub const STABLE_SESSION_TTL: Duration = Duration::from_secs(30 * 60);

struct StableEntry {
    id: String,
    last_used: Instant,
    uses: u32,
}

#[derive(Default)]
struct StableState {
    sessions: HashMap<String, StableEntry>,
    order: VecDeque<String>,
}

/// One long-lived canonical session per key, minted on first use and reused until it goes stale.
///
/// The free tier accounts its quota per upstream session: minting a fresh `x-opencode-session` on
/// every request burns that budget and surfaces as 429 FreeUsageLimitError with a growing
/// retry-after, while the official CLI reuses one session per conversation. An entry older than
/// the TTL is recycled, so a connection that idles out starts a fresh budget.
pub struct StableSessions {
    ttl: Duration,
    state: Mutex<StableState>,
}

impl StableSessions {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            state: Mutex::default(),
        }
    }

    pub fn session_id(&self, key: &str) -> String {
        let key = if key.is_empty() { "default" } else { key };
        let now = Instant::now();
        let mut state = self.state.lock();
        if let Some(entry) = state.sessions.get_mut(key)
            && now.duration_since(entry.last_used) < self.ttl
        {
            entry.last_used = now;
            entry.uses += 1;
            return entry.id.clone();
        }
        let id = generate_session_id();
        let replaced = state
            .sessions
            .insert(
                key.to_owned(),
                StableEntry {
                    id: id.clone(),
                    last_used: now,
                    uses: 1,
                },
            )
            .is_some();
        if !replaced {
            state.order.push_back(key.to_owned());
        }
        while state.order.len() > STABLE_SESSION_LIMIT {
            if let Some(oldest) = state.order.pop_front() {
                state.sessions.remove(&oldest);
            }
        }
        id
    }

    /// Retires the stable session minted for `key`, but only while it still holds `id`: a rotation
    /// that loses a race against an already-rotated session must not discard the fresh budget that
    /// rotation minted.
    pub fn expire(&self, key: &str, id: &str) -> bool {
        let mut state = self.state.lock();
        if state.sessions.get(key).is_none_or(|entry| entry.id != id) {
            return false;
        }
        state.sessions.remove(key);
        state.order.retain(|candidate| candidate != key);
        true
    }

    /// Whether `key` currently holds `id` and has been reused across more than one request.
    #[cfg(test)]
    pub fn established(&self, key: &str, id: &str) -> bool {
        if key.is_empty() || id.is_empty() {
            return false;
        }
        self.state
            .lock()
            .sessions
            .get(key)
            .is_some_and(|entry| entry.id == id && entry.uses > 1)
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.state.lock().sessions.len()
    }
}

pub static STABLE: LazyLock<StableSessions> =
    LazyLock::new(|| StableSessions::new(STABLE_SESSION_TTL));

pub fn stable_session_id(key: &str) -> String {
    STABLE.session_id(key)
}

pub fn expire_stable_session(key: &str, id: &str) -> bool {
    STABLE.expire(key, id)
}

// ---- headers -------------------------------------------------------------------------------

/// `(b3, traceparent)` for one request.
fn trace_headers() -> (String, String) {
    let mut rng = rand::rng();
    let mut hex_of = |len: usize| -> String {
        let mut bytes = vec![0u8; len];
        rng.fill(bytes.as_mut_slice());
        hex::encode(bytes)
    };
    let (trace, span, parent) = (hex_of(16), hex_of(8), hex_of(8));
    (
        format!("{trace}-{span}-1-{parent}"),
        format!("00-{trace}-{span}-01"),
    )
}

/// The official OpenCode fingerprint headers, to prevent 403 FreeTierError. `raw` carries the
/// downstream headers whose values may override the defaults.
pub fn build_headers(
    raw: &HashMap<String, String>,
    session_id: &str,
    is_stream: bool,
) -> HashMap<String, String> {
    let session = if session_id.is_empty() {
        generate_session_id()
    } else {
        translate_session_id(session_id, "")
    };
    let (b3, traceparent) = trace_headers();
    let mut res: HashMap<String, String> = [
        ("Content-Type", "application/json".to_owned()),
        ("Authorization", "Bearer public".to_owned()),
        ("User-Agent", DEFAULT_UA.to_owned()),
        ("x-opencode-client", "cli".to_owned()),
        ("x-opencode-session", session.clone()),
        ("x-opencode-session-id", session.clone()),
        ("x-session-affinity", session.clone()),
        ("x-session-id", session),
        ("b3", b3),
        ("traceparent", traceparent),
        // The gate accounts free quota per project: the literal "global" a real CLI session
        // never sends is the shared, exhausted bucket.
        ("x-opencode-project", project_id().to_owned()),
        (
            "Accept",
            if is_stream {
                "text/event-stream"
            } else {
                "*/*"
            }
            .to_owned(),
        ),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect();
    for name in ["x-relay-target", "x-relay-path"] {
        if let Some(value) = raw.get(name) {
            res.insert(name.to_owned(), value.clone());
        }
    }
    let mut overrides: Vec<(&String, &String)> = raw.iter().collect();
    overrides.sort();
    for (name, value) in overrides {
        match name.to_ascii_lowercase().as_str() {
            "user-agent" if has_valid_version(value) => {
                res.insert("User-Agent".into(), value.clone());
            }
            "x-opencode-session" => {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let hint = if is_canonical_session(trimmed) {
                    trimmed.to_owned()
                } else {
                    translate_session_id(trimmed, "")
                };
                // Upstream derives one session and mirrors it on all four headers; a downstream
                // hint must move every mirror together.
                for mirror in [
                    "x-opencode-session",
                    "x-opencode-session-id",
                    "x-session-affinity",
                    "x-session-id",
                ] {
                    res.insert(mirror.to_owned(), hint.clone());
                }
            }
            "x-opencode-client" => {
                res.insert(name.clone(), value.clone());
            }
            lower @ ("x-opencode-project" | "b3" | "traceparent") => {
                let trimmed = value.trim();
                // A rebuild feeds the previous headers back: our own project is not a pin.
                if !(trimmed.is_empty()
                    || lower == "x-opencode-project" && is_own_project(trimmed))
                {
                    res.insert(lower.to_owned(), trimmed.to_owned());
                }
            }
            _ => {}
        }
    }
    // A caller's pinned project wins; otherwise a rotated session keeps its fresh one.
    if res
        .get("x-opencode-project")
        .is_some_and(|project| project == project_id())
        && let Some(project) = res
            .get("x-opencode-session")
            .and_then(|session| rotated().get(session).cloned())
    {
        res.insert("x-opencode-project".to_owned(), project);
    }
    res
}

// ---- rotated projects ----------------------------------------------------------------------

/// Oldest entries go past this; a session that rotated that long ago has expired.
const ROTATED_PROJECT_LIMIT: usize = 1024;

/// Session id on the wire to the project minted for it after a spent bucket, oldest first.
#[derive(Default)]
struct Rotated {
    projects: HashMap<String, String>,
    order: VecDeque<String>,
}

impl Rotated {
    fn get(&self, session: &str) -> Option<&String> {
        self.projects.get(session)
    }
}

static ROTATED: LazyLock<Mutex<Rotated>> = LazyLock::new(Mutex::default);

fn rotated() -> MutexGuard<'static, Rotated> {
    ROTATED.lock()
}

fn is_own_project(project: &str) -> bool {
    project == project_id() || rotated().projects.values().any(|own| own == project)
}

/// Registers a fresh project for `fresh` and drops the one of the `failed` session. A lost
/// rotation race keeps the project already registered rather than burning a second one.
pub(crate) fn rotate_project(failed: &str, fresh: &str) {
    let mut rotated = rotated();
    rotated.projects.remove(failed);
    rotated.order.retain(|session| session != failed);
    if rotated.projects.contains_key(fresh) {
        return;
    }
    let project = sha1_hex(&format!("rotated:{}", uuid::Uuid::new_v4()));
    rotated.projects.insert(fresh.to_owned(), project);
    rotated.order.push_back(fresh.to_owned());
    while rotated.order.len() > ROTATED_PROJECT_LIMIT {
        if let Some(oldest) = rotated.order.pop_front() {
            rotated.projects.remove(&oldest);
        }
    }
}

// ---- project id ----------------------------------------------------------------------------

static PROJECT_ID: LazyLock<String> =
    LazyLock::new(|| project_id_for_dir(&busbar_core::config::resolve_data_dir()));

/// The `x-opencode-project` value free-lane requests carry, derived once per process the way the
/// CLI's `Project.resolve` derives a session's: a git remote names the project by
/// `sha1("git-remote:<host>/<path>")`, otherwise `sha1("directory:<abs path>")`.
pub fn project_id() -> &'static str {
    &PROJECT_ID
}

fn sha1_hex(text: &str) -> String {
    use sha1::Digest as _;
    hex::encode(Sha1::digest(text.as_bytes()))
}

pub fn project_id_for_dir(dir: &Path) -> String {
    let mut dir: PathBuf = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    if let Ok(resolved) = busbar_core::platform::canonicalize(&dir) {
        dir = resolved;
    }
    git_project_id(&dir).unwrap_or_else(|| directory_project_id(&dir))
}

fn directory_project_id(dir: &Path) -> String {
    sha1_hex(&format!("directory:{}", dir.display()))
}

/// The git branch of `Project.resolve`: walk up to the first `.git` marker, then prefer the cached
/// `opencode` id file in the git common directory, then the origin remote, then the directory hash
/// of the repository root. `None` when no `.git` marker exists at or above `dir`.
fn git_project_id(start: &Path) -> Option<String> {
    let mut dir = start.to_path_buf();
    loop {
        let marker = dir.join(".git");
        if let Ok(info) = std::fs::metadata(&marker) {
            let common = if info.is_dir() {
                marker.clone()
            } else {
                git_common_dir(&marker)
            };
            if let Some(cached) = cached_git_project_id(&common) {
                return Some(cached);
            }
            if let Ok(raw) = std::fs::read_to_string(common.join("config"))
                && let Some(normalized) = normalize_git_remote_url(&remote_origin_url(&raw))
            {
                return Some(sha1_hex(&format!("git-remote:{normalized}")));
            }
            return Some(directory_project_id(&dir));
        }
        if !dir.pop() {
            return None;
        }
    }
}

fn cached_git_project_id(common_dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(common_dir.join("opencode")).ok()?;
    let value = raw.trim();
    (!value.is_empty() && !value.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f))
        .then(|| value.to_owned())
}

/// Resolves a `.git` file (linked worktree) to the git common directory holding `config`.
fn git_common_dir(marker: &Path) -> PathBuf {
    let parent = marker.parent().map(Path::to_path_buf).unwrap_or_default();
    let Ok(raw) = std::fs::read_to_string(marker) else {
        return parent;
    };
    let line = raw.trim();
    let gitdir = line.strip_prefix("gitdir:").unwrap_or(line).trim();
    if gitdir.is_empty() || gitdir == line {
        return parent;
    }
    let mut gitdir = PathBuf::from(gitdir);
    if gitdir.is_relative() {
        gitdir = parent.join(gitdir);
    }
    if let Ok(common) = std::fs::read_to_string(gitdir.join("commondir")) {
        let rel = common.trim();
        if !rel.is_empty() {
            let rel = PathBuf::from(rel);
            return if rel.is_absolute() {
                rel
            } else {
                gitdir.join(rel)
            };
        }
    }
    gitdir
}

static REMOTE_ORIGIN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^\[remote "origin"\][^\[]*?^\s*url\s*=\s*(.+)$"#).expect("static pattern")
});
static SCP_LIKE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([^@/:]+@)?([^/:]+):(.+)$").expect("static pattern"));

fn remote_origin_url(config_text: &str) -> String {
    REMOTE_ORIGIN_RE
        .captures(config_text)
        .map(|caps| caps[1].trim().to_owned())
        .unwrap_or_default()
}

/// `Project.resolve`'s url()/parts(): a URL yields its hostname and path (file: URLs yield
/// nothing), an scp-like ssh remote yields host and path; the pair is joined with the host
/// lower-cased and the `.git` suffix and trailing slashes stripped.
#[allow(clippy::question_mark)]
pub fn normalize_git_remote_url(raw: &str) -> Option<String> {
    let input = raw.trim();
    if input.is_empty() {
        return None;
    }
    let (host, path) = if let Ok(parsed) = url::Url::parse(input) {
        if parsed.scheme() == "file" {
            return None;
        }
        let path = urlencoding::decode(parsed.path())
            .map(|decoded| decoded.into_owned())
            .unwrap_or_else(|_| parsed.path().to_owned());
        (parsed.host_str().unwrap_or_default().to_owned(), path)
    } else if let Some(caps) = SCP_LIKE_RE.captures(input) {
        (caps[2].to_owned(), caps[3].to_owned())
    } else {
        return None;
    };
    let path = path.trim_start_matches('/');
    let path = path.strip_suffix('/').unwrap_or(path);
    let path = path.strip_suffix(".git").unwrap_or(path);
    let path = path.strip_suffix('/').unwrap_or(path);
    (!host.is_empty() && !path.is_empty()).then(|| format!("{}/{path}", host.to_lowercase()))
}
