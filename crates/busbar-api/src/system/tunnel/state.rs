//! Tunnel directory layout, `state.json` and short ids (Go `internal/tunnel/state.go`).

use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDate, Utc};
use rand::Rng;
use serde::{Deserialize, Serialize};

pub const MODE_QUICK: &str = "quick";
pub const MODE_NAMED: &str = "named";
/// Named tunnel provisioned through the Cloudflare API.
pub const MODE_AUTO: &str = "auto";

/// Omits the characters that read ambiguously when a URL is retyped: 0/O, 1/l/I.
pub(super) const SHORT_ID_CHARS: &str = "abcdefghijklmnpqrstuvwxyz23456789";
const SHORT_ID_MIN_LEN: usize = 3;
const SHORT_ID_MAX_LEN: usize = 20;

/// Where everything lives under one data dir. The layout is the upstream Node one
/// (`<DATA_DIR>/tunnel`, `<DATA_DIR>/bin`) so both binaries share state and download.
#[derive(Clone, Debug)]
pub struct Paths {
    data_dir: PathBuf,
}

impl Paths {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn tunnel_dir(&self) -> PathBuf {
        self.data_dir.join("tunnel")
    }

    pub fn state_file(&self) -> PathBuf {
        self.tunnel_dir().join("state.json")
    }

    pub fn pid_file(&self) -> PathBuf {
        self.tunnel_dir().join("cloudflared.pid")
    }

    pub fn bin_dir(&self) -> PathBuf {
        self.data_dir.join("bin")
    }

    pub(super) fn ensure_tunnel_dir(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(self.tunnel_dir())
    }
}

/// The year-1 instant Go's zero `time.Time` serialises as.
pub fn zero_time() -> DateTime<Utc> {
    NaiveDate::from_ymd_opt(1, 1, 1)
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .expect("0001-01-01 is a valid date")
        .and_utc()
}

#[cfg(test)]
pub(super) fn is_zero_time(t: &DateTime<Utc>) -> bool {
    *t == zero_time()
}

/// Persisted tunnel identity. `shortId` is what keeps the public URL stable across restarts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    #[serde(rename = "shortId", default)]
    pub short_id: String,
    #[serde(rename = "tunnelUrl", default)]
    pub tunnel_url: String,
    /// The address served before the current one, set only when it rotated.
    #[serde(
        rename = "previousUrl",
        default,
        skip_serializing_if = "String::is_empty"
    )]
    pub previous_url: String,
    /// When `tunnel_url` last changed.
    #[serde(rename = "rotatedAt", default = "zero_time")]
    pub rotated_at: DateTime<Utc>,
    /// Which kind of tunnel produced this state, so a restart knows what to respawn.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mode: String,
}

impl Default for State {
    fn default() -> Self {
        Self {
            short_id: String::new(),
            tunnel_url: String::new(),
            previous_url: String::new(),
            rotated_at: zero_time(),
            mode: String::new(),
        }
    }
}

impl State {
    pub fn new(short_id: &str, tunnel_url: &str, mode: &str) -> Self {
        Self {
            short_id: short_id.to_owned(),
            tunnel_url: tunnel_url.to_owned(),
            mode: mode.to_owned(),
            ..Self::default()
        }
    }
}

/// A short id becomes both the tunnel name and a hostname segment: lowercase alphanumerics
/// and interior hyphens, 3-20 bytes.
pub fn validate_short_id(id: &str) -> Result<(), String> {
    if id.len() < SHORT_ID_MIN_LEN || id.len() > SHORT_ID_MAX_LEN {
        return Err(format!(
            "tunnel.ValidateShortID: length must be {SHORT_ID_MIN_LEN}-{SHORT_ID_MAX_LEN} characters, got {}",
            id.len()
        ));
    }
    if id.starts_with('-') || id.ends_with('-') {
        return Err("tunnel.ValidateShortID: must not start or end with a hyphen".into());
    }
    if let Some(c) = id
        .chars()
        .find(|c| !matches!(c, 'a'..='z' | '0'..='9' | '-'))
    {
        return Err(format!(
            "tunnel.ValidateShortID: invalid character {c:?} (lowercase letters, digits and hyphens only)"
        ));
    }
    Ok(())
}

/// Six random characters from the unambiguous alphabet. A DNS label, not a secret.
pub fn generate_short_id() -> String {
    let alphabet = SHORT_ID_CHARS.as_bytes();
    let mut rng = rand::rng();
    (0..6)
        .map(|_| char::from(alphabet[rng.random_range(0..alphabet.len())]))
        .collect()
}

/// Keeps a valid operator id verbatim (`router`, `redfox` and `r2d2` are real ids), strips one
/// typed `r` prefix only from a value that does not validate, and otherwise generates one: an
/// invalid id never aborts the enable.
pub fn resolve_short_id(custom: &str) -> String {
    let custom = custom.trim().to_lowercase();
    if !custom.is_empty() && validate_short_id(&custom).is_ok() {
        return custom;
    }
    if let Some(trimmed) = custom.strip_prefix('r')
        && !trimmed.is_empty()
        && validate_short_id(trimmed).is_ok()
    {
        return trimmed.to_owned();
    }
    generate_short_id()
}

/// A missing or corrupt file is not an error: the tunnel simply has no history.
pub fn load_state(paths: &Paths) -> Option<State> {
    let data = std::fs::read(paths.state_file()).ok()?;
    serde_json::from_slice(&data).ok()
}

/// Replaces `state.json` through a temp file so a crash keeps the previous identity.
pub fn save_state(paths: &Paths, state: &State) -> Result<(), String> {
    paths
        .ensure_tunnel_dir()
        .map_err(|e| format!("tunnel.SaveState: create dir: {e}"))?;
    let data =
        serde_json::to_vec(state).map_err(|e| format!("tunnel.SaveState: marshal: {e}"))?;
    write_private(&paths.state_file(), &data).map_err(|e| format!("tunnel.SaveState: write: {e}"))
}

pub(super) fn write_private(path: &Path, data: &[u8]) -> Result<(), String> {
    busbar_core::atomicfile::write_file(path, data, 0o600).map_err(|e| e.to_string())
}

/// Stores the address a running tunnel reported, keeping the previous one when it changed. A
/// first record, or the same address again, is not a rotation.
pub fn record_tunnel_url(paths: &Paths, url: &str) -> Result<(), String> {
    let mut state = load_state(paths).unwrap_or_default();
    if !state.tunnel_url.is_empty() && state.tunnel_url != url {
        state.previous_url = std::mem::take(&mut state.tunnel_url);
        state.rotated_at = Utc::now();
    }
    state.tunnel_url = url.to_owned();
    save_state(paths, &state)
}

/// Keeps the short id but drops the URL, so a re-enable reuses the same public hostname.
pub fn clear_tunnel_url(paths: &Paths) -> Result<(), String> {
    let Some(mut state) = load_state(paths) else {
        return Ok(());
    };
    state.tunnel_url.clear();
    save_state(paths, &state)
}
