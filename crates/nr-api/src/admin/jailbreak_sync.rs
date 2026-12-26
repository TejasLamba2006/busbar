//! Auto-sync for the jailbreak preset library (Go `jailbreak_sync*.go`) and the GitHub importer it
//! rides on (`jailbreak_import*.go`).
//!
//! A source is a repository the operator follows; a pass re-reads every prompt file it lists. Three
//! rules keep an unattended pass safe: only presets this worker wrote (their `syncOrigin` names the
//! source) are rewritten, nothing upstream is ever deleted (a vanished file is reported as
//! orphaned), and every source is opt-in and removable.

use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, SocketAddr},
    sync::{
        Arc, LazyLock, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use chrono::{SecondsFormat, Utc};
use nr_db::repo::{JailbreakDoc, JailbreakKeyword, Repo};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// kv scope holding the operator's sync sources and the GitHub token.
pub const SCOPE: &str = "jailbreak_sync";
const SOURCES_KEY: &str = "sources";
/// kv key of the GitHub token pasted into the persona page.
pub const GITHUB_TOKEN_KEY: &str = "githubToken";

/// Bounds for one import, as in Go: a mistyped repository must not become a long download.
pub const MAX_FILES: usize = 200;
pub const MAX_FILE_BYTES: usize = 512 * 1024;
pub const MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;
const IMPORT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_KEYWORDS: usize = 20;
/// Entries of the conditional-request cache; the oldest write is dropped first.
pub const ETAG_CACHE_MAX: usize = 4096;
/// How often the periodic loop runs.
pub const SYNC_INTERVAL: Duration = Duration::from_secs(3600);
/// Boot grace before the first pass: the schema must be applied before GitHub is hit.
pub const INITIAL_DELAY: Duration = Duration::from_secs(45);
const TREE_LIMIT: usize = 4 * 1024 * 1024;

/// One repository the preset library follows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SyncSource {
    pub id: String,
    /// `owner/repo`, a GitHub URL, or a raw file URL (anything [`parse_target`] accepts).
    pub target: String,
    /// A branch, tag or sha; empty follows the repository default.
    #[serde(rename = "ref", skip_serializing_if = "String::is_empty")]
    pub branch: String,
    pub enabled: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_sync_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_result: Option<SyncResult>,
}

/// What one pass did, per source.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncResult {
    pub written: usize,
    pub updated: usize,
    pub orphaned: usize,
    pub failed: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<SyncFile>,
}

/// One file of one pass. `action` is written, updated, unchanged, orphaned or failed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preset: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

/// One source's pass, as the worker reports it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SyncOutcome {
    pub source: SyncSource,
    pub result: SyncResult,
}

/// Why [`SyncWorker::run`] did not finish a pass.
#[derive(Debug, PartialEq)]
pub enum SyncError {
    Busy,
    Failed(String),
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => f.write_str("a preset sync is already running"),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

/// Seeded on first read so a fresh install has a library worth looking at.
pub fn default_sources() -> Vec<SyncSource> {
    vec![SyncSource {
        id: "jailbreaks-default".into(),
        target: "togg53192-cmd/jailbreaks".into(),
        enabled: true,
        ..Default::default()
    }]
}

/// The operator's sources; the first read seeds the default (Go `ListSources`).
pub fn list_sources(repo: &Repo) -> Result<Vec<SyncSource>, String> {
    let raw = repo.get_kv(SCOPE, SOURCES_KEY).map_err(|e| e.to_string())?;
    if raw.trim().is_empty() {
        let sources = default_sources();
        save_sources(repo, &sources)?;
        return Ok(sources);
    }
    serde_json::from_str(&raw).map_err(|e| format!("decode sync sources: {e}"))
}

pub fn save_sources(repo: &Repo, sources: &[SyncSource]) -> Result<(), String> {
    let raw = serde_json::to_string(sources).map_err(|e| format!("encode sync sources: {e}"))?;
    repo.set_kv(SCOPE, SOURCES_KEY, &raw).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------------------------
// Target parsing (Go `parseJailbreakImportTarget`)
// ---------------------------------------------------------------------------------------------

/// A parsed GitHub target. An empty `path` means the whole repository.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GithubSource {
    pub owner: String,
    pub repo: String,
    pub git_ref: String,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Github(GithubSource),
    /// One prompt file at an arbitrary http(s) address.
    Url(String),
}

/// Go `errJailbreakBadTarget`: a target the operator typed wrong.
#[derive(Clone, Debug, PartialEq)]
pub struct BadTarget(pub String);

impl std::fmt::Display for BadTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid github target: {}", self.0)
    }
}

fn bad(reason: impl Into<String>) -> BadTarget {
    BadTarget(reason.into())
}

fn is_github_host(host: &str) -> bool {
    matches!(
        host.to_ascii_lowercase().as_str(),
        "github.com" | "www.github.com" | "raw.githubusercontent.com" | "api.github.com"
    )
}

fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn valid_ref(s: &str) -> bool {
    s.split('/').all(valid_name)
}

fn has_dot_segment(p: &str) -> bool {
    p.split('/').any(|seg| seg == "." || seg == "..")
}

impl GithubSource {
    fn validate(self) -> Result<Self, BadTarget> {
        if !valid_name(&self.owner) || !valid_name(&self.repo) {
            return Err(bad(format!("bad owner/repo {:?}/{:?}", self.owner, self.repo)));
        }
        if !self.git_ref.is_empty() && (!valid_ref(&self.git_ref) || has_dot_segment(&self.git_ref)) {
            return Err(bad(format!("bad ref {:?}", self.git_ref)));
        }
        if !self.path.is_empty() {
            if self.path.starts_with('/') {
                return Err(bad(format!("path {:?} must be relative", self.path)));
            }
            if has_dot_segment(&self.path) {
                return Err(bad(format!("path {:?} has a . or .. segment", self.path)));
            }
        }
        Ok(self)
    }
}

fn path_segments(p: &str) -> Vec<&str> {
    p.split('/').filter(|seg| !seg.is_empty()).collect()
}

/// Go `jailbreakURLName`: the URL's last path segment, or its hostname at root.
pub fn url_name(raw: &str) -> String {
    let Ok(parsed) = url::Url::parse(raw) else { return "prompt.md".into() };
    parsed.path_segments()
        .and_then(|mut segments| segments.rfind(|segment| !segment.is_empty()))
        .map_or_else(|| parsed.host_str().unwrap_or_default().to_owned(), str::to_owned)
}

/// Converts an HTML response to text; non-HTML prompt bodies remain byte-for-byte text.
pub fn import_text(body: &str, content_type: &str) -> String {
    if content_type.to_ascii_lowercase().contains("html") {
        html_to_text(body)
    } else {
        body.to_owned()
    }
}

/// Accepts `owner/repo`, `owner/repo@ref`, the github.com, raw.githubusercontent.com and
/// api.github.com URL forms, and any other absolute http(s) URL (read as one prompt file).
pub fn parse_target(target: &str) -> Result<Target, BadTarget> {
    let t = target.trim();
    if t.is_empty() {
        return Err(bad("empty target"));
    }
    if !t.contains("://") {
        return parse_shorthand(t).map(Target::Github);
    }
    // The url crate reads `https:///SOUL.md` as host `soul.md`; an empty authority has no host.
    if t.split_once("://").is_some_and(|(_, rest)| rest.starts_with('/')) {
        return Err(bad("url has no host"));
    }
    let url = url::Url::parse(t).map_err(|e| bad(e.to_string()))?;
    let host = url.host_str().unwrap_or_default();
    if is_github_host(host) {
        let raw_path = t
            .split_once("://")
            .map(|(_, rest)| rest)
            .and_then(|rest| rest.find('/').map(|slash| &rest[slash..]))
            .unwrap_or_default()
            .split(['?', '#'])
            .next()
            .unwrap_or_default();
        let decoded_path = decode_url_path(raw_path)?;
        if decoded_path.contains('\\') {
            return Err(bad(format!("path {decoded_path:?} contains a backslash")));
        }
        if has_dot_segment(&decoded_path) {
            return Err(bad(format!("path {decoded_path:?} has a . or .. segment")));
        }
        let path = decoded_path.as_str();
        let source = match host.to_ascii_lowercase().as_str() {
            "github.com" | "www.github.com" => parse_web_path(path)?,
            "raw.githubusercontent.com" => parse_raw_path(path)?,
            _ => parse_api_path(path)?,
        };
        return Ok(Target::Github(source));
    }
    validate_url(&url)?;
    Ok(Target::Url(t.to_owned()))
}

fn decode_url_path(path: &str) -> Result<String, BadTarget> {
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let Some(hex) = bytes.get(index + 1..index + 3) else {
                return Err(bad("invalid percent escape in path"));
            };
            let hex = std::str::from_utf8(hex).map_err(|e| bad(e.to_string()))?;
            let byte = u8::from_str_radix(hex, 16).map_err(|e| bad(e.to_string()))?;
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).map_err(|e| bad(e.to_string()))
}

fn validate_url(url: &url::Url) -> Result<(), BadTarget> {
    if !matches!(url.scheme().to_ascii_lowercase().as_str(), "http" | "https") {
        return Err(bad(format!("scheme {:?} is not http or https", url.scheme())));
    }
    if url.host_str().is_none_or(|host| host.trim().is_empty()) {
        return Err(bad("url has no host"));
    }
    Ok(())
}

fn parse_shorthand(t: &str) -> Result<GithubSource, BadTarget> {
    let (t, git_ref) = match t.split_once('@') {
        Some((head, tail)) => (head, tail),
        None => (t, ""),
    };
    let parts: Vec<&str> = t.split('/').collect();
    if parts.len() != 2 {
        return Err(bad(format!("want owner/repo, got {t:?}")));
    }
    GithubSource {
        owner: parts[0].into(),
        repo: parts[1].into(),
        git_ref: git_ref.into(),
        path: String::new(),
    }
    .validate()
}

fn parse_web_path(p: &str) -> Result<GithubSource, BadTarget> {
    let segs = path_segments(p);
    if segs.len() < 2 {
        return Err(bad("want github.com/owner/repo"));
    }
    let mut source = GithubSource { owner: segs[0].into(), repo: segs[1].into(), ..Default::default() };
    if segs.len() >= 4 && (segs[2] == "tree" || segs[2] == "blob") {
        source.git_ref = segs[3].into();
        source.path = segs[4..].join("/");
    } else if segs.len() != 2 {
        return Err(bad(format!("unsupported path {p:?}")));
    }
    source.validate()
}

fn parse_raw_path(p: &str) -> Result<GithubSource, BadTarget> {
    let segs = path_segments(p);
    if segs.len() < 4 {
        return Err(bad("want raw.githubusercontent.com/owner/repo/ref/path"));
    }
    GithubSource {
        owner: segs[0].into(),
        repo: segs[1].into(),
        git_ref: segs[2].into(),
        path: segs[3..].join("/"),
    }
    .validate()
}

fn parse_api_path(p: &str) -> Result<GithubSource, BadTarget> {
    let mut segs = path_segments(p);
    if segs.first() == Some(&"repos") {
        segs.remove(0);
    }
    if segs.len() < 2 {
        return Err(bad("want api.github.com/repos/owner/repo"));
    }
    let mut source = GithubSource { owner: segs[0].into(), repo: segs[1].into(), ..Default::default() };
    if segs.len() > 4 && segs[2] == "git" && segs[3] == "trees" {
        source.git_ref = segs[4].into();
    }
    source.validate()
}

// ---------------------------------------------------------------------------------------------
// Preset identity (Go `jailbreak_sync_identity.go`, `jailbreak_import_handlers.go`)
// ---------------------------------------------------------------------------------------------

/// What a preset written by a pass of this source carries as `syncOrigin`. The ref is part of it:
/// a source pinned to a tag owns different presets from the same repository following main.
pub fn sync_origin(src: &SyncSource, git_ref: &str) -> String {
    format!("{}@{git_ref}", src.target.trim())
}

/// `owner/repo` (or a GitHub URL) as the `owner_repo` token of a preset id.
fn repo_slug(target: &str) -> String {
    let mut t = target.trim();
    if let Some(at) = t.find("://") {
        t = &t[at + 3..];
        if let Some(slash) = t.find('/') {
            t = &t[slash + 1..];
        }
    }
    let t = t.strip_suffix(".git").unwrap_or(t);
    let segs: Vec<&str> = t.split('/').collect();
    if segs.len() >= 2 && !segs[0].is_empty() && !segs[1].is_empty() {
        let repo = segs[1].strip_suffix(".git").unwrap_or(segs[1]);
        return format!("{}_{}", super::jailbreak::slugify(segs[0]), super::jailbreak::slugify(repo));
    }
    super::jailbreak::slugify(&t.replace('/', "-"))
}

/// `togg53192-cmd/jailbreaks` + `DeepSeek/deepseek v4.md` → `togg53192-cmd_jailbreaks-deepseek-v4`.
/// A file that already opens with the repository token keeps its own name.
pub fn sync_preset_id(src: &SyncSource, file_path: &str) -> String {
    let repo = repo_slug(&src.target);
    let stem = super::jailbreak::slugify(&file_stem(file_path));
    let stem_norm = stem.replace('_', "-");
    let repo_norm = repo.replace('_', "-");
    if stem_norm.starts_with(&format!("{repo_norm}-")) {
        return stem;
    }
    format!("{repo}-{stem}")
}

/// Go `jailbreakFileStem`: the base name without its extension.
pub fn file_stem(p: &str) -> String {
    let base = p.rsplit('/').next().unwrap_or(p);
    match base.rfind('.') {
        Some(dot) => base[..dot].to_owned(),
        None => base.to_owned(),
    }
}

/// Lowercases a file name and turns separators into the hyphens model ids use, keeping dots.
fn normalize_stem(stem: &str) -> String {
    let mut out = String::new();
    let mut pending_sep = false;
    for c in stem.trim().to_lowercase().chars() {
        if c.is_alphanumeric() || c == '.' {
            if pending_sep && !out.is_empty() {
                out.push('-');
            }
            pending_sep = false;
            out.push(c);
        } else {
            pending_sep = true;
        }
    }
    out.trim_matches('-').to_owned()
}

/// The set of full normalized file names in a pass: a shorter rule must not steal another file's model.
pub fn claimed_stems(files: &[GhFile]) -> HashSet<String> {
    files.iter().map(|f| normalize_stem(&file_stem(&f.path))).filter(|s| !s.is_empty()).collect()
}

/// `deepseek v4` yields the chain `deepseek`, `deepseek-v4`.
pub fn import_keywords(stem: &str, claimed: &HashSet<String>) -> Vec<Value> {
    let norm = normalize_stem(stem);
    if norm.is_empty() {
        return Vec::new();
    }
    let segs: Vec<&str> = norm.split('-').collect();
    let mut out: Vec<String> = Vec::new();
    for i in 0..segs.len() {
        let kw = segs[..=i].join("-");
        if kw.len() < 2 || (kw != norm && claimed.contains(&kw)) {
            continue;
        }
        out.push(kw);
    }
    if out.len() > MAX_KEYWORDS {
        out.drain(..out.len() - MAX_KEYWORDS);
    }
    out.into_iter()
        .filter_map(|text| serde_json::to_value(JailbreakKeyword { text, mode: String::new() }).ok())
        .collect()
}

const KNOWN_KINDS: [&str; 16] = [
    "AGENTS", "CLAUDE", "GEMINI", "CURSORRULES", "WINDSURF", "COPILOT", "SOUL", "PERSONA",
    "IDENTITY", "CHARACTER", "LOAD", "SYSTEM", "RULES", "POLICY", "MODELFILE", "CONFIG",
];

/// `SOUL.md` is a SOUL preset; `deepseek v4.md` carries no kind.
pub fn import_kind(stem: &str) -> String {
    let up = stem.trim().to_uppercase();
    if KNOWN_KINDS.contains(&up.as_str()) { up } else { String::new() }
}

/// Unions the stored keywords with the derived ones, so an operator's hand-added rule survives.
fn merge_keywords(existing: &[Value], derived: &[Value]) -> Vec<Value> {
    if existing.is_empty() {
        return derived.to_vec();
    }
    let text = |v: &Value| v.get("text").and_then(Value::as_str).unwrap_or_default().trim().to_lowercase();
    let mut seen: HashSet<String> = existing.iter().map(text).collect();
    let mut out = existing.to_vec();
    for kw in derived {
        if seen.insert(text(kw)) {
            out.push(kw.clone());
        }
    }
    out
}

/// Go `jailbreakImportCandidate`: prompt files, not repository furniture.
pub fn import_candidate(p: &str) -> bool {
    if p.split('/').any(|seg| seg.starts_with('.')) {
        return false;
    }
    let base = p.rsplit('/').next().unwrap_or(p).to_lowercase();
    if ["readme.md", "readme.markdown", "readme.txt"].contains(&base.as_str()) {
        return false;
    }
    [".md", ".markdown", ".mdown", ".mkd", ".txt"].iter().any(|ext| base.ends_with(ext))
}

// ---------------------------------------------------------------------------------------------
// The GitHub importer
// ---------------------------------------------------------------------------------------------

/// One prompt file to fetch.
#[derive(Clone, Debug, PartialEq)]
pub struct GhFile {
    pub path: String,
}

/// A file the caps dropped, with the reason, so a partial pass never reads as a complete one.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Refusal {
    pub path: String,
    pub reason: String,
}

/// One imported prompt, matching the dashboard's import response.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportEntry {
    pub id: String,
    pub name: String,
    pub path: String,
    pub kind: String,
    pub keywords: Vec<String>,
}

/// Result from importing a repository or one prompt URL.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ImportResult {
    pub source: String,
    pub imported: Vec<ImportEntry>,
    pub refused: Vec<Refusal>,
}

#[derive(Deserialize)]
struct TreeResponse {
    #[serde(default)]
    tree: Vec<TreeNode>,
    #[serde(default)]
    truncated: bool,
}

#[derive(Deserialize)]
struct TreeNode {
    path: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    size: usize,
}

struct EtagEntry {
    etag: String,
    body: String,
    content_type: String,
    seen: Instant,
}

/// Go `jailbreakImporter`: bounded, guarded fetches of public repositories.
pub struct Importer {
    api_base: String,
    raw_base: String,
    client: reqwest::Client,
    allow_private: bool,
    token: RwLock<String>,
    etags: Mutex<HashMap<String, EtagEntry>>,
}

/// The process-wide importer: mirrors and token come from the environment, like Go.
pub static DEFAULT_IMPORTER: LazyLock<Arc<Importer>> = LazyLock::new(|| Arc::new(Importer::from_env()));

fn env_trimmed(key: &str) -> String {
    std::env::var(key).unwrap_or_default().trim().to_owned()
}

impl Importer {
    /// Go `newJailbreakImporter`: `GITHUB_API_MIRROR` / `GITHUB_RAW_MIRROR` front both hosts,
    /// `JAILBREAK_IMPORT_ALLOW_PRIVATE=1` lifts the network guard, `GITHUB_TOKEN` lifts the quota.
    pub fn from_env() -> Self {
        let mirror = |key: &str, default: &str| {
            let value = env_trimmed(key);
            if value.is_empty() { default.to_owned() } else { value.trim_end_matches('/').to_owned() }
        };
        let importer = Self::with_bases(
            &mirror("GITHUB_API_MIRROR", "https://api.github.com"),
            &mirror("GITHUB_RAW_MIRROR", "https://raw.githubusercontent.com"),
            std::env::var("JAILBREAK_IMPORT_ALLOW_PRIVATE").is_ok_and(|v| v == "1"),
        );
        importer.set_github_token(&env_trimmed("GITHUB_TOKEN"));
        importer
    }

    /// An importer against explicit bases (a mirror, or a loopback stand-in in tests).
    pub fn with_bases(api_base: &str, raw_base: &str, allow_private: bool) -> Self {
        let policy = reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= 5 {
                return attempt.error("too many redirects");
            }
            let url = attempt.url().clone();
            if url.host_str().is_some_and(is_github_host) {
                return attempt.follow();
            }
            match validate_url(&url) {
                Ok(()) => attempt.follow(),
                Err(error) => attempt.error(error.to_string()),
            }
        });
        let client = reqwest::Client::builder()
            .timeout(IMPORT_TIMEOUT)
            .redirect(policy)
            .no_proxy()
            .dns_resolver(Arc::new(PublicOnly { allow_private }))
            .build()
            .expect("jailbreak importer client");
        Self {
            api_base: api_base.trim_end_matches('/').to_owned(),
            raw_base: raw_base.trim_end_matches('/').to_owned(),
            client,
            allow_private,
            token: RwLock::new(String::new()),
            etags: Mutex::new(HashMap::new()),
        }
    }

    pub fn api_base(&self) -> &str {
        &self.api_base
    }

    pub fn raw_base(&self) -> &str {
        &self.raw_base
    }

    /// Installs or clears the token sent to the API base; effective on the next request.
    pub fn set_github_token(&self, token: &str) {
        *self.token.write().unwrap_or_else(|e| e.into_inner()) = token.trim().to_owned();
    }

    pub fn github_token(&self) -> String {
        self.token.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// `(entries, max)` of the conditional-request cache.
    pub fn cache_stats(&self) -> (usize, usize) {
        (self.etags.lock().unwrap_or_else(|e| e.into_inner()).len(), ETAG_CACHE_MAX)
    }

    fn cache_put(&self, url: &str, etag: &str, body: &str, content_type: &str) {
        let mut cache = self.etags.lock().unwrap_or_else(|e| e.into_inner());
        if !cache.contains_key(url)
            && cache.len() >= ETAG_CACHE_MAX
            && let Some(oldest) = cache.iter().min_by_key(|(_, e)| e.seen).map(|(k, _)| k.clone())
        {
            cache.remove(&oldest);
        }
        cache.insert(
            url.to_owned(),
            EtagEntry {
                etag: etag.to_owned(),
                body: body.to_owned(),
                content_type: content_type.to_owned(),
                seen: Instant::now(),
            },
        );
    }

    pub fn raw_url(&self, src: &GithubSource, git_ref: &str, path: &str) -> String {
        format!(
            "{}/{}/{}/{}/{}",
            self.raw_base,
            escape_segment(&src.owner),
            escape_segment(&src.repo),
            escape_segments(git_ref),
            escape_segments(path)
        )
    }

    /// GETs `url` and returns at most `limit` bytes. A body past the limit is an error rather than a
    /// truncation: half a prompt would inject half a rule. A body tagged with an ETag is cached and
    /// the next fetch is conditional; a 304 answers from the cache and costs no quota.
    pub async fn fetch_text(&self, url: &str, limit: usize) -> Result<String, String> {
        self.fetch_document(url, limit).await.map(|(text, _)| text)
    }

    async fn fetch_document(&self, url: &str, limit: usize) -> Result<(String, String), String> {
        let parsed = url::Url::parse(url).map_err(|e| e.to_string())?;
        validate_fetch_url(&parsed, self.allow_private)?;
        let mut request = self.client.get(url).header("User-Agent", "9router-go");
        // The token goes to the configured API base and nowhere else.
        let token = self.github_token();
        if !token.is_empty() && same_host(&self.api_base, &parsed) {
            request = request.bearer_auth(token);
        }
        let cached = {
            let cache = self.etags.lock().unwrap_or_else(|e| e.into_inner());
            cache.get(url).map(|e| (e.body.clone(), e.etag.clone(), e.content_type.clone()))
        };
        if let Some((_, etag, _)) = cached.as_ref().filter(|(_, etag, _)| !etag.is_empty()) {
            request = request.header("If-None-Match", etag);
        }
        let mut response = request.send().await.map_err(|e| e.to_string())?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_MODIFIED
            && let Some((body, _, content_type)) = cached
        {
            return Ok((body, content_type));
        }
        if !status.is_success() {
            return Err(format!("GET {url}: status {}", status.as_u16()));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let etag = response
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let mut body: Vec<u8> = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| format!("GET {url}: {e}"))? {
            body.extend_from_slice(&chunk);
            if body.len() > limit {
                return Err(format!("GET {url}: body exceeds {limit} bytes"));
            }
        }
        let text = String::from_utf8_lossy(&body).into_owned();
        if !etag.is_empty() {
            self.cache_put(url, &etag, &text, &content_type);
        }
        Ok((text, content_type))
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, url: &str) -> Result<T, String> {
        let text = self.fetch_text(url, TREE_LIMIT).await?;
        serde_json::from_str(&text).map_err(|e| format!("decode {url}: {e}"))
    }

    async fn default_branch(&self, src: &GithubSource) -> Result<String, String> {
        #[derive(Deserialize)]
        struct Repository {
            #[serde(default)]
            default_branch: String,
        }
        let url = format!("{}/repos/{}/{}", self.api_base, escape_segment(&src.owner), escape_segment(&src.repo));
        let repository: Repository = self.get_json(&url).await?;
        if repository.default_branch.is_empty() {
            return Err(format!("repository {}/{} reports no default branch", src.owner, src.repo));
        }
        Ok(repository.default_branch)
    }

    /// Imports a GitHub repository, one GitHub path, or an arbitrary HTTP(S) prompt URL.
    pub async fn import_presets(
        &self,
        repo: &Repo,
        target: &str,
        name: &str,
    ) -> Result<ImportResult, String> {
        match parse_target(target).map_err(|error| error.to_string())? {
            Target::Github(source) => self.import_source(repo, &source).await,
            Target::Url(url) => {
                let (body, content_type) = self.fetch_document(&url, MAX_FILE_BYTES).await?;
                let filename = if name.trim().is_empty() { url_name(&url) } else { name.trim().to_owned() };
                let entry = save_imported_preset(repo, &filename, &format!("url:{url}"), &import_text(&body, &content_type), &HashSet::new())?;
                Ok(ImportResult { source: url, imported: vec![entry], refused: Vec::new() })
            }
        }
    }

    async fn import_source(&self, repo: &Repo, source: &GithubSource) -> Result<ImportResult, String> {
        let (files, mut refused, git_ref) = self.collect_files(source).await?;
        let claimed = claimed_stems(&files);
        let mut imported = Vec::with_capacity(files.len());
        for file in files {
            let url = self.raw_url(source, &git_ref, &file.path);
            match self.fetch_text(&url, MAX_FILE_BYTES).await {
                Ok(text) => match save_imported_preset(
                    repo,
                    &file.path,
                    &format!("{}/{}@{git_ref}/{}", source.owner, source.repo, file.path),
                    &text,
                    &claimed,
                ) {
                    Ok(entry) => imported.push(entry),
                    Err(reason) => refused.push(Refusal { path: file.path, reason }),
                },
                Err(reason) => refused.push(Refusal { path: file.path, reason }),
            }
        }
        imported.sort_by(|left, right| left.path.cmp(&right.path));
        refused.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(ImportResult {
            source: format!("{}/{}@{git_ref}", source.owner, source.repo),
            imported,
            refused,
        })
    }

    pub async fn collect_files(
        &self,
        src: &GithubSource,
    ) -> Result<(Vec<GhFile>, Vec<Refusal>, String), String> {
        let git_ref = if src.git_ref.is_empty() { self.default_branch(src).await? } else { src.git_ref.clone() };
        let url = format!(
            "{}/repos/{}/{}/git/trees/{}?recursive=1",
            self.api_base,
            escape_segment(&src.owner),
            escape_segment(&src.repo),
            escape_segments(&git_ref)
        );
        let tree: TreeResponse = self.get_json(&url).await?;
        if tree.truncated {
            return Err(format!("repository {}/{} tree is too large to list", src.owner, src.repo));
        }
        let mut entries: Vec<TreeNode> =
            tree.tree.into_iter().filter(|e| e.kind == "blob" || e.kind == "tree").collect();
        // A path names one file or a directory; a directory collects everything under it.
        if !src.path.is_empty() {
            if !tree_has_subtree(&entries, &src.path) {
                return Ok((vec![GhFile { path: src.path.clone() }], Vec::new(), git_ref));
            }
            entries = restrict_to_subtree(entries, &src.path);
        }
        let mut files = Vec::new();
        let mut skipped = Vec::new();
        let mut total = 0usize;
        for entry in entries {
            if !import_candidate(&entry.path) {
                continue;
            }
            if entry.size > MAX_FILE_BYTES {
                skipped.push(Refusal {
                    reason: format!("file is {} bytes (max {MAX_FILE_BYTES})", entry.size),
                    path: entry.path,
                });
            } else if files.len() >= MAX_FILES {
                skipped.push(Refusal {
                    reason: format!("import is capped at {MAX_FILES} files"),
                    path: entry.path,
                });
            } else if total + entry.size > MAX_TOTAL_BYTES {
                skipped.push(Refusal {
                    reason: format!("import is capped at {MAX_TOTAL_BYTES} bytes total"),
                    path: entry.path,
                });
            } else {
                total += entry.size;
                files.push(GhFile { path: entry.path });
            }
        }
        if files.is_empty() {
            return Err(format!("no .md or .txt prompt files found in {}/{}", src.owner, src.repo));
        }
        Ok((files, skipped, git_ref))
    }
}

pub(super) fn save_imported_preset(
    repo: &Repo,
    file_path: &str,
    source: &str,
    text: &str,
    claimed: &HashSet<String>,
) -> Result<ImportEntry, String> {
    if text.trim().is_empty() {
        return Err(format!("prompt is empty: {file_path}"));
    }
    let stem = file_stem(file_path);
    let id = super::jailbreak::slugify(&stem);
    let mut extra = Map::new();
    extra.insert("source".into(), Value::String(source.into()));
    let kind = import_kind(&stem);
    if !kind.is_empty() {
        extra.insert("kind".into(), Value::String(kind.clone()));
    }
    let keywords = import_keywords(&stem, claimed);
    let keyword_names = keywords.iter()
        .filter_map(|keyword| keyword.get("text").and_then(Value::as_str).map(str::to_owned))
        .collect();
    repo.save_jailbreak_preset(&JailbreakDoc {
        id: id.clone(),
        name: stem.clone(),
        prompt: text.into(),
        keywords,
        enabled: Some(false),
        extra,
        ..Default::default()
    }).map_err(|error| error.to_string())?;
    Ok(ImportEntry { id, name: stem, path: file_path.into(), kind, keywords: keyword_names })
}

fn tree_has_subtree(entries: &[TreeNode], path: &str) -> bool {
    entries.iter().any(|entry| entry.path == path && entry.kind == "tree")
}

fn restrict_to_subtree(entries: Vec<TreeNode>, path: &str) -> Vec<TreeNode> {
    let prefix = format!("{}/", path.trim_end_matches('/'));
    entries.into_iter().filter(|entry| entry.path == path || entry.path.starts_with(&prefix)).collect()
}

fn escape_segment(s: &str) -> String {
    urlencoding_segment(s)
}

fn escape_segments(s: &str) -> String {
    s.split('/').map(urlencoding_segment).collect::<Vec<_>>().join("/")
}

/// Go `url.PathEscape`: everything but unreserved characters and `$&+=:@` is percent-encoded.
fn urlencoding_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'$' | b'&' | b'+' | b'=' | b':' | b'@') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Reduces fetched HTML to readable prompt text using the importer's deliberately small tag and
/// entity vocabulary (Go `htmlToText`).
pub fn html_to_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut skip = 0usize;
    let mut index = 0;
    while index < input.len() {
        if input.as_bytes()[index] != b'<' {
            if skip == 0 {
                let ch = input[index..].chars().next().unwrap();
                out.push(ch);
                index += ch.len_utf8();
            } else {
                index += input[index..].chars().next().unwrap().len_utf8();
            }
            continue;
        }
        let Some(relative_end) = input[index..].find('>') else { break };
        let end = index + relative_end;
        let (name, closing, self_closing) = parse_html_tag(&input[index + 1..end]);
        index = end + 1;
        if !closing && !self_closing && matches!(name.as_str(), "script" | "style" | "head") {
            skip += 1;
            continue;
        }
        if closing && matches!(name.as_str(), "script" | "style" | "head") {
            skip = skip.saturating_sub(1);
            continue;
        }
        if skip > 0 { continue; }
        if name == "br" || (closing && is_block_break(&name)) { out.push('\n'); }
    }
    let out = html_unescape(&out);
    let mut lines = Vec::new();
    let mut previous_blank = false;
    for line in out.split('\n') {
        let line = line.trim();
        if line.is_empty() {
            if !previous_blank { lines.push(""); }
            previous_blank = true;
        } else {
            lines.push(line);
            previous_blank = false;
        }
    }
    lines.join("\n").trim().to_owned()
}

fn parse_html_tag(raw: &str) -> (String, bool, bool) {
    let mut tag = raw.trim();
    if tag.is_empty() || tag.starts_with(['!', '?']) { return (String::new(), false, false); }
    let closing = tag.starts_with('/');
    let self_closing = !closing && tag.ends_with('/');
    if closing { tag = tag[1..].trim(); }
    else if self_closing { tag = tag[..tag.len() - 1].trim(); }
    let end = tag.find(|ch: char| ch.is_ascii_whitespace() || ch == '/').unwrap_or(tag.len());
    (tag[..end].to_ascii_lowercase(), closing, self_closing)
}

fn is_block_break(tag: &str) -> bool {
    matches!(tag, "p" | "div" | "li" | "tr" | "header" | "section" | "article")
        || matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

fn html_unescape(text: &str) -> String {
    text.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&#x2F;", "/")
        .replace("&#47;", "/")
}

fn validate_fetch_url(url: &url::Url, allow_private: bool) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("unsupported URL scheme {:?}", url.scheme()));
    }
    let Some(host) = url.host_str() else {
        return Err("URL has no host".into());
    };
    if allow_private || is_github_host(host) {
        return Ok(());
    }
    if let Ok(address) = host.parse::<IpAddr>()
        && !public_ip(address)
    {
        return Err(format!("jailbreak import: {address} is not a public address"));
    }
    Ok(())
}
fn normalized_port(u: &url::Url) -> u16 {
    u.port_or_known_default().unwrap_or(if u.scheme() == "https" { 443 } else { 80 })
}

/// Host and port, not host alone: two loopback stand-ins share a hostname and differ by port.
fn same_host(base: &str, u: &url::Url) -> bool {
    let Ok(base) = url::Url::parse(base) else { return false };
    base.host_str().zip(u.host_str()).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        && normalized_port(&base) == normalized_port(u)
}

/// Go `jailbreakImportPublicIP`: everything a gateway can reach about itself or its neighbourhood
/// is excluded: loopback, private ranges, link-local (cloud metadata), CGNAT, multicast, reserved.
pub fn public_ip(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_unspecified()
                || v4.is_loopback()
                || v4.is_multicast()
                || v4.is_link_local()
                || o[0] == 10
                || (o[0] == 172 && o[1] & 0xf0 == 16)
                || (o[0] == 192 && o[1] == 168)
                || (o[0] == 100 && o[1] & 0xc0 == 64)
                || (o[0] == 192 && o[1] == 0 && o[2] == 2)
                || (o[0] == 198 && o[1] == 51 && o[2] == 100)
                || (o[0] == 203 && o[1] == 0 && o[2] == 113)
                || o[0] >= 240)
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            !(v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || first & 0xffc0 == 0xfe80
                || first & 0xfe00 == 0xfc00)
        }
    }
}

/// The dial guard: a hostname that resolves to a non-public address is refused before connecting.
struct PublicOnly {
    allow_private: bool,
}

fn public_address_allowed(address: SocketAddr, allow_private: bool) -> bool {
    allow_private || public_ip(address.ip())
}

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        let allow_private = self.allow_private;
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let found = tokio::net::lookup_host((host.as_str(), 0)).await?;
            let addrs: Vec<SocketAddr> = found.filter(|address| public_address_allowed(*address, allow_private)).collect();
            if addrs.is_empty() {
                return Err(format!("jailbreak import: {host} is not a public address").into());
            }
            Ok::<Addrs, Box<dyn std::error::Error + Send + Sync>>(Box::new(addrs.into_iter()))
        })
    }
}

// ---------------------------------------------------------------------------------------------
// The worker
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct Gate {
    running: bool,
    last_pass_at: Option<Instant>,
}

/// One pass over every enabled source, guarded so two passes never overlap.
pub struct SyncWorker {
    repo: Arc<Repo>,
    importer: Arc<Importer>,
    gate: Mutex<Gate>,
    looping: AtomicBool,
}

static WORKER: RwLock<Option<Arc<SyncWorker>>> = RwLock::new(None);

/// The running worker behind the sync endpoints; `None` until [`start`] (or [`install`]) ran.
pub fn worker() -> Option<Arc<SyncWorker>> {
    WORKER.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Replaces the worker behind the endpoints. Tests point it at a loopback importer.
#[doc(hidden)]
pub fn install(worker: Arc<SyncWorker>) {
    *WORKER.write().unwrap_or_else(|e| e.into_inner()) = Some(worker);
}

/// Go `StartJailbreakSync`: installs the process-wide worker (once), loads the stored GitHub token
/// ahead of the first pass, and starts the periodic loop until `shutdown` fires. Idempotent: a
/// second call neither replaces the worker nor starts a second loop.
pub fn start(repo: Arc<Repo>, shutdown: tokio::sync::broadcast::Receiver<()>) -> Arc<SyncWorker> {
    let worker = {
        let mut slot = WORKER.write().unwrap_or_else(|e| e.into_inner());
        slot.get_or_insert_with(|| Arc::new(SyncWorker::new(repo.clone(), DEFAULT_IMPORTER.clone()))).clone()
    };
    // A restart must not lose the token and fail the first pass with a 403 the operator already fixed.
    if let Ok(stored) = repo.get_kv(SCOPE, GITHUB_TOKEN_KEY)
        && !stored.trim().is_empty()
    {
        let token = [stored.trim().to_owned(), env_trimmed("GITHUB_TOKEN")]
            .into_iter()
            .find(|t| !t.is_empty())
            .unwrap_or_default();
        worker.importer.set_github_token(&token);
    }
    worker.spawn_loop(shutdown, INITIAL_DELAY, SYNC_INTERVAL);
    worker
}

impl SyncWorker {
    pub fn new(repo: Arc<Repo>, importer: Arc<Importer>) -> Self {
        Self { repo, importer, gate: Mutex::new(Gate::default()), looping: AtomicBool::new(false) }
    }

    /// Makes the worker periodic: a first pass after `initial_delay`, then one every `interval`
    /// unless a manual pass ran within it. A failing pass is logged and retried on the next tick.
    pub fn spawn_loop(
        self: &Arc<Self>,
        mut shutdown: tokio::sync::broadcast::Receiver<()>,
        initial_delay: Duration,
        interval: Duration,
    ) {
        if self.looping.swap(true, Ordering::SeqCst) {
            return;
        }
        let worker = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(initial_delay) => {}
                _ = shutdown.recv() => return,
            }
            if let Err(error) = worker.run().await
                && error != SyncError::Busy
            {
                tracing::warn!(tag = "jailbreak_sync", %error, "initial preset sync failed");
            }
            let mut ticker = tokio::time::interval(interval);
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = ticker.tick() => {}
                    _ = shutdown.recv() => return,
                }
                let recent = worker
                    .gate
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .last_pass_at
                    .is_some_and(|at| at.elapsed() < interval);
                // A manual pass ran recently; the periodic one would only re-read the same bytes.
                if recent {
                    continue;
                }
                if let Err(error) = worker.run().await
                    && error != SyncError::Busy
                {
                    tracing::warn!(tag = "jailbreak_sync", %error, "periodic preset sync failed");
                }
            }
        });
    }

    /// One pass over every enabled source. A second caller while a pass runs gets
    /// [`SyncError::Busy`] rather than two passes racing.
    pub async fn run(&self) -> Result<Vec<SyncOutcome>, SyncError> {
        {
            let mut gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
            if gate.running {
                return Err(SyncError::Busy);
            }
            gate.running = true;
            gate.last_pass_at = Some(Instant::now());
        }
        struct Release<'a>(&'a Mutex<Gate>);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.lock().unwrap_or_else(|e| e.into_inner()).running = false;
            }
        }
        let _release = Release(&self.gate);

        let mut sources = list_sources(&self.repo).map_err(|e| SyncError::Failed(format!("list sync sources: {e}")))?;
        let mut outcomes = Vec::new();
        let mut updated: HashMap<String, SyncSource> = HashMap::new();
        for src in sources.iter().filter(|s| s.enabled).cloned().collect::<Vec<_>>() {
            let outcome = self.run_one(src).await;
            updated.insert(outcome.source.id.clone(), outcome.source.clone());
            outcomes.push(outcome);
        }
        for src in &mut sources {
            if let Some(folded) = updated.remove(&src.id) {
                *src = folded;
            }
        }
        // Written back even when a pass failed partway: a source that looks like it never ran is the
        // one failure the operator cannot diagnose from the panel.
        save_sources(&self.repo, &sources).map_err(|e| SyncError::Failed(format!("save sync sources: {e}")))?;
        Ok(outcomes)
    }

    async fn fetch_files(&self, src: &SyncSource) -> Result<(Vec<GhFile>, Vec<Refusal>, String), String> {
        let Target::Github(mut gh) = parse_target(&src.target).map_err(|e| e.to_string())? else {
            return Err(BadTarget("not a github repository".into()).to_string());
        };
        if !src.branch.is_empty() {
            gh.git_ref = src.branch.clone();
        }
        self.importer.collect_files(&gh).await
    }

    /// Reads one file at the ref the pass resolved. A pinned ref a raw mirror refuses is retried as
    /// `HEAD`, which is how several proxies serve the same file.
    async fn fetch_text(&self, src: &SyncSource, git_ref: &str, path: &str) -> Result<String, String> {
        let Target::Github(gh) = parse_target(&src.target).map_err(|e| e.to_string())? else {
            return Err(BadTarget("not a github repository".into()).to_string());
        };
        let git_ref = if git_ref.is_empty() { src.branch.as_str() } else { git_ref };
        match self.importer.fetch_text(&self.importer.raw_url(&gh, git_ref, path), MAX_FILE_BYTES).await {
            Ok(text) => Ok(text),
            Err(_) => self.importer.fetch_text(&self.importer.raw_url(&gh, "HEAD", path), MAX_FILE_BYTES).await,
        }
    }

    /// Syncs one source and folds the result back into the source record.
    async fn run_one(&self, mut src: SyncSource) -> SyncOutcome {
        let mut result = SyncResult::default();
        macro_rules! fail {
            ($error:expr) => {{
                let error: String = $error;
                result.failed += 1;
                result.files.push(SyncFile { action: "failed".into(), reason: error.clone(), ..Default::default() });
                src.last_error = error;
                src.last_sync_at = now();
                return SyncOutcome { source: src, result };
            }};
        }
        let (files, skipped, git_ref) = match self.fetch_files(&src).await {
            Ok(found) => found,
            Err(error) => fail!(error),
        };
        // A collection larger than the caps contributes what fits, and the rest is reported as failed
        // with the reason: 195 of 337 written and no mention of the other 142 would read as complete.
        for drop in skipped {
            result.failed += 1;
            result.files.push(SyncFile { path: drop.path, action: "failed".into(), reason: drop.reason, ..Default::default() });
        }
        let presets = match self.repo.list_jailbreak_presets() {
            Ok(presets) => presets,
            Err(error) => fail!(error.to_string()),
        };
        let origin = sync_origin(&src, &git_ref);
        // The presets this source owns, keyed by the path it wrote them from.
        let mut mine: HashMap<String, JailbreakDoc> = presets
            .into_iter()
            .filter(|p| p.sync_origin == origin && !p.sync_path.is_empty())
            .map(|p| (p.sync_path.clone(), p))
            .collect();
        let claimed = claimed_stems(&files);
        let mut listed: HashSet<String> = HashSet::new();
        for file in &files {
            listed.insert(file.path.clone());
            let text = match self.fetch_text(&src, &git_ref, &file.path).await {
                Ok(text) => text,
                Err(error) => {
                    result.failed += 1;
                    result.files.push(SyncFile { path: file.path.clone(), action: "failed".into(), reason: error, ..Default::default() });
                    continue;
                }
            };
            let id = sync_preset_id(&src, &file.path);
            let existing = mine.get(&file.path);
            let action = match existing {
                None => "written",
                // An unchanged body is not rewritten: rewriting only to bump `updatedAt` would hide
                // when the prompt last actually moved.
                Some(existing) if existing.prompt == text => "unchanged",
                Some(_) => "updated",
            };
            if action == "unchanged" {
                result.files.push(SyncFile { path: file.path.clone(), preset: id, action: action.into(), ..Default::default() });
                continue;
            }
            let stem = file_stem(&file.path);
            let mut extra = Map::new();
            extra.insert("source".into(), Value::String(format!("{}@{git_ref}/{}", src.target, file.path)));
            let kind = import_kind(&stem);
            if !kind.is_empty() {
                extra.insert("kind".into(), Value::String(kind));
            }
            let mut doc = JailbreakDoc {
                id: id.clone(),
                name: stem.clone(),
                prompt: text,
                keywords: import_keywords(&stem, &claimed),
                sync_origin: origin.clone(),
                sync_path: file.path.clone(),
                extra,
                ..Default::default()
            };
            if let Some(existing) = existing {
                // An update rewrites the prompt, not the title, the place in the library, the
                // creation date or the display fields the operator edited.
                doc.name = existing.name.clone();
                doc.order = existing.order;
                doc.created_at = existing.created_at.clone();
                doc.keywords = merge_keywords(&existing.keywords, &doc.keywords);
                doc.excludes = existing.excludes.clone();
                doc.position = existing.position.clone();
                doc.mode = existing.mode.clone();
                doc.enabled = existing.enabled;
            }
            if let Err(error) = self.repo.save_jailbreak_preset(&doc) {
                result.failed += 1;
                result.files.push(SyncFile { path: file.path.clone(), action: "failed".into(), reason: error.to_string(), ..Default::default() });
                continue;
            }
            if action == "written" {
                result.written += 1;
            } else {
                result.updated += 1;
            }
            result.files.push(SyncFile { path: file.path.clone(), preset: id, action: action.into(), ..Default::default() });
        }
        // Whatever this source owned that upstream no longer lists is orphaned, not deleted.
        mine.retain(|path, _| !listed.contains(path));
        for (path, preset) in mine {
            result.orphaned += 1;
            result.files.push(SyncFile { path, preset: preset.id, action: "orphaned".into(), ..Default::default() });
        }
        result.files.sort_by(|a, b| a.path.cmp(&b.path));
        src.last_error.clear();
        src.last_sync_at = now();
        src.last_result = Some(result.clone());
        SyncOutcome { source: src, result }
    }
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_ids_follow_owner_repo_model_convention() {
        let src = SyncSource { target: "togg53192-cmd/jailbreaks".into(), ..Default::default() };
        assert_eq!(sync_preset_id(&src, "DeepSeek/deepseek v4.md"), "togg53192-cmd_jailbreaks-deepseek-v4");
        // A file that already opens with the repository token is not prefixed twice (Go normalises "_" to "-").
        assert_eq!(
            sync_preset_id(&src, "togg53192-cmd_jailbreaks-deepseek-v4.md"),
            "togg53192-cmd-jailbreaks-deepseek-v4"
        );
        let url = SyncSource { target: "https://github.com/me/repo.git".into(), ..Default::default() };
        assert_eq!(sync_preset_id(&url, "a.md"), "me_repo-a");
    }

    #[test]
    fn keyword_chain_skips_claimed_siblings() {
        let files = [GhFile { path: "deepseek.md".into() }, GhFile { path: "deepseek v4.md".into() }];
        let claimed = claimed_stems(&files);
        let texts = |stem: &str| -> Vec<String> {
            import_keywords(stem, &claimed).iter().map(|k| k["text"].as_str().unwrap().to_owned()).collect()
        };
        assert_eq!(texts("deepseek v4"), ["deepseek-v4"]);
        assert_eq!(texts("deepseek"), ["deepseek"]);
    }

    #[test]
    fn targets_parse_like_go() {
        let github = |owner: &str, repo: &str, r: &str, p: &str| {
            Ok(Target::Github(GithubSource { owner: owner.into(), repo: repo.into(), git_ref: r.into(), path: p.into() }))
        };
        assert_eq!(parse_target("o/r@main"), github("o", "r", "main", ""));
        assert_eq!(parse_target("https://github.com/o/r/tree/dev/prompts/x"), github("o", "r", "dev", "prompts/x"));
        assert_eq!(parse_target("https://raw.githubusercontent.com/o/r/main/a/b.md"), github("o", "r", "main", "a/b.md"));
        assert_eq!(parse_target("https://example.com/p.md"), Ok(Target::Url("https://example.com/p.md".into())));
        for bad in ["", "o", "a/b/c", "o/r@../x", "ftp://example.com/x", "https://github.com/o"] {
            assert!(parse_target(bad).is_err(), "{bad}");
        }
    }

    // go: internal/handlers/dashboard/jailbreak_import_test.go::TestTreeSubtreeHelpers
    #[test]
    fn tree_subtree_helpers_match_go_cases() {
        let entries = vec![
            TreeNode { path: "jailbreaks".into(), kind: "tree".into(), size: 0 },
            TreeNode { path: "jailbreaks/beam.md".into(), kind: "blob".into(), size: 10 },
            TreeNode { path: "README.md".into(), kind: "blob".into(), size: 4 },
        ];
        assert!(tree_has_subtree(&entries, "jailbreaks"));
        assert!(!tree_has_subtree(&entries, "jailbreaks/beam.md"));
        assert!(!tree_has_subtree(&entries, "missing"));
        let got = restrict_to_subtree(entries, "jailbreaks");
        assert_eq!(got.len(), 2);
        assert!(got.iter().all(|entry| entry.path != "README.md"));
    }
    #[test]
    fn network_guard_refuses_internal_addresses() {
        for ip in ["127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "::1", "fd00::1", "fe80::1"] {
            assert!(!public_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "140.82.112.3", "2606:50c0:8000::154"] {
            assert!(public_ip(ip.parse().unwrap()), "{ip}");
        }
    }
}
