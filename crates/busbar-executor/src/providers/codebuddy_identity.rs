//! CodeBuddy CN anti-ban identity (Go `codebuddy_identity.go`, upstream decolua/9router
//! #3257). Every value is derived deterministically from the credential: the same
//! credential always yields the same identity and different credentials never share one.
//! The raw secret is never stored, logged or sent.

use md5::{Digest as _, Md5};
use sha2::Sha256;

/// The official CLI build this identity mimics (`@tencent-ai/codebuddy-code` 2.133.1).
pub(crate) const CLI_VERSION: &str = "2.133.1";
const BUILD_RELEASE_DATE: i64 = 1_785_400_746_436;
const BUILD_COMMIT: &str = "e9991e2be9dcafcce0fad23fc065dd91a7f3efed";

/// Material the identity is anchored to; prefer the longest-lived secret available.
#[derive(Debug, Clone, Default)]
pub(crate) struct Credential {
    pub api_key: String,
    pub refresh_token: String,
    pub access_token: String,
    pub id: String,
    /// `x-user-id` for the telemetry head.
    pub uid: String,
    /// The operator's per-provider Custom Headers; telemetry calls are upstream requests too.
    pub header_overrides: Vec<(String, String)>,
}

impl Credential {
    fn seed(&self) -> &str {
        [
            &self.api_key,
            &self.refresh_token,
            &self.access_token,
            &self.id,
        ]
        .into_iter()
        .find(|value| !value.is_empty())
        .map_or("anonymous", String::as_str)
    }
}

fn sha256_hex(input: &str) -> String {
    hex::encode(Sha256::digest(input.as_bytes()))
}

fn md5_hex(input: &str) -> String {
    hex::encode(Md5::digest(input.as_bytes()))
}

/// UUID-shaped string from a hex hash.
fn hash_to_uuid(hex_text: &str) -> String {
    let clean: String = hex_text
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let b: String = clean.repeat(3).chars().take(32).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &b[0..8],
        &b[8..12],
        &b[12..16],
        &b[16..20],
        &b[20..32]
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Vcs {
    pub repo: String,
    pub branch: String,
    pub rev_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hardware {
    pub os: &'static str,
    pub arch: &'static str,
    pub os_version: &'static str,
    pub cpu_model: &'static str,
    pub cpu_cores: u32,
    pub memory_size: u32,
    pub timezone: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Identity {
    pub qimei36: String,
    pub machine_id: String,
    pub session_id: String,
    pub device_id: String,
    pub host_id: String,
    pub vcs: Vcs,
    pub hardware: Hardware,
    pub cli_version: &'static str,
    pub release_date: i64,
    pub commit: &'static str,
}

pub(crate) fn derive_machine_id(credential: &Credential) -> String {
    hash_to_uuid(&sha256_hex(&format!("1|machineId|{}", credential.seed())))
}

/// Full stable identity; always complete (fail-open).
pub(crate) fn identity(credential: &Credential) -> Identity {
    let seed = credential.seed();
    let vcs_hash = sha256_hex(&format!("1|vcs|{seed}"));
    let hardware_hash = md5_hex(&format!("1|hw|{seed}")).into_bytes();
    let (a, b) = (
        u32::from(hardware_hash[0] & 0xf),
        u32::from(hardware_hash[1] & 0xf),
    );
    Identity {
        qimei36: sha256_hex(&format!("1|qimei36|{seed}"))[..36].to_owned(),
        machine_id: derive_machine_id(credential),
        session_id: hash_to_uuid(&sha256_hex(&format!("1|sessionId|{seed}"))),
        device_id: md5_hex(&format!("1|deviceId|{seed}"))[..16].to_owned(),
        host_id: sha256_hex(&format!("1|hostId|{seed}"))[..32].to_owned(),
        vcs: Vcs {
            repo: format!("github.com/user/project-{}", &vcs_hash[..6]),
            branch: "main".into(),
            rev_id: vcs_hash[..40].to_owned(),
        },
        hardware: Hardware {
            os: "win32",
            arch: "x64",
            os_version: "10.0.26200",
            cpu_model: "13th Gen Intel(R) Core(TM) i5-13420H",
            cpu_cores: 12 + a % 4,
            memory_size: 16 + (b % 2) * 16,
            timezone: "Asia/Shanghai",
        },
        cli_version: CLI_VERSION,
        release_date: BUILD_RELEASE_DATE,
        commit: BUILD_COMMIT,
    }
}
