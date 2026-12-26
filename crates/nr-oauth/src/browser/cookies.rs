use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use base64::Engine;
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Cookie {
    pub host: String,
    pub name: String,
    pub value: String,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Result {
    pub header: String,
    pub cookies: Vec<Cookie>,
    pub decrypted: usize,
    pub plain: usize,
    pub failed: usize,
    pub key_found: bool,
    pub expired: Vec<String>,
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("no browser cookie database found")]
    NoDatabase,
    #[error("the browser cookie encryption key could not be read")]
    NoKey,
    #[error("browser cookie database: {0}")]
    Database(String),
    #[error("browser cookie database IO: {0}")]
    Io(#[from] std::io::Error),
}

const BROWSERS: [&str; 6] = ["chrome", "chromium", "brave", "edge", "vivaldi", "arc"];
const GOOGLE_NAMES: [&str; 16] = [
    "SID",
    "HSID",
    "SSID",
    "APISID",
    "SAPISID",
    "__Secure-1PSID",
    "__Secure-1PAPISID",
    "__Secure-3PSID",
    "__Secure-3PAPISID",
    "__Secure-1PSIDTS",
    "__Secure-3PSIDTS",
    "SIDCC",
    "__Secure-1PSIDCC",
    "__Secure-3PSIDCC",
    "NID",
    "AEC",
];
const DEEPSEEK_NAMES: [&str; 3] = ["aws-waf-token", "ds_session_id", "smidV2"];
const EPOCH_OFFSET: i64 = 11_644_473_600;

#[derive(Deserialize)]
struct LocalState {
    os_crypt: OsCrypt,
}
#[derive(Deserialize)]
struct OsCrypt {
    encrypted_key: String,
}

#[derive(Debug)]
struct Row {
    host: String,
    name: String,
    encrypted: Vec<u8>,
    plain: String,
    expires_at: i64,
}

pub fn find_cookie_db(hint: &str) -> std::result::Result<PathBuf, Error> {
    let hint = hint.trim();
    if hint.is_empty() {
        for browser in BROWSERS {
            if let Ok(path) = find_in_browser(browser, "") {
                return Ok(path);
            }
        }
        return Err(Error::NoDatabase);
    }
    if BROWSERS.contains(&hint.to_ascii_lowercase().as_str()) {
        return find_in_browser(&hint.to_ascii_lowercase(), "");
    }
    if let Some((browser, profile)) = hint.split_once(':')
        && BROWSERS.contains(&browser.trim().to_ascii_lowercase().as_str())
    {
        return find_in_browser(&browser.trim().to_ascii_lowercase(), profile.trim());
    }
    let path = PathBuf::from(hint);
    if path.exists() {
        if path.is_file() {
            return Ok(path);
        }
        return cookie_candidates(&path, "Default")
            .into_iter()
            .find(|candidate| candidate.is_file())
            .ok_or(Error::NoDatabase);
    }
    for browser in BROWSERS {
        if let Ok(path) = find_in_browser(browser, hint) {
            return Ok(path);
        }
    }
    Err(Error::NoDatabase)
}

fn find_in_browser(browser: &str, profile: &str) -> std::result::Result<PathBuf, Error> {
    let profiles = user_data_dirs(browser);
    for dir in profiles {
        let name = if profile.is_empty() {
            "Default"
        } else {
            profile
        };
        for path in cookie_candidates(&dir, name) {
            if path.is_file() {
                return Ok(path);
            }
        }
    }
    Err(Error::NoDatabase)
}

fn user_data_dirs(browser: &str) -> Vec<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join("AppData/Local"));
    let support = home.join("Library/Application Support");
    let config = home.join(".config");
    match browser {
        "chrome" => vec![
            local.join("Google/Chrome/User Data"),
            support.join("Google/Chrome"),
            config.join("google-chrome"),
            home.join(".var/app/com.google.Chrome/config/google-chrome"),
            home.join(".var/app/com.google.Chrome/config"),
        ],
        "chromium" => vec![
            local.join("Chromium/User Data"),
            support.join("Chromium"),
            config.join("chromium"),
            home.join(".var/app/org.chromium.Chromium/config/chromium"),
            home.join(".var/app/org.chromium.Chromium/config"),
        ],
        "brave" => vec![
            local.join("BraveSoftware/Brave-Browser/User Data"),
            support.join("BraveSoftware/Brave-Browser"),
            config.join("BraveSoftware/Brave-Browser"),
            home.join(".var/app/com.brave.Browser/config/brave-browser"),
            home.join(".var/app/com.brave.Browser/config"),
        ],
        "edge" => vec![
            local.join("Microsoft/Edge/User Data"),
            support.join("Microsoft Edge"),
            config.join("microsoft-edge"),
        ],
        "vivaldi" => vec![
            local.join("Vivaldi/User Data"),
            support.join("Vivaldi"),
            config.join("vivaldi"),
        ],
        "arc" => vec![local.join("Arc/User Data"), support.join("Arc/User Data")],
        _ => Vec::new(),
    }
}

fn cookie_candidates(dir: &Path, profile: &str) -> [PathBuf; 2] {
    [
        dir.join(profile).join("Network/Cookies"),
        dir.join(profile).join("Cookies"),
    ]
}

pub fn read(db_path: &Path) -> std::result::Result<Result, Error> {
    read_domain(db_path, "google")
}

pub fn read_domain(db_path: &Path, domain: &str) -> std::result::Result<Result, Error> {
    read_domain_report(db_path, domain, std::env::var("CHROME_PASS").ok()).map_err(|(error, _)| error)
}

/// [`read_domain`] that hands back what was read alongside a failure, so a caller can report how
/// many cookies could not be opened.
#[allow(clippy::result_large_err, reason = "caller uses partial cookie results alongside decryption failure")]
pub(crate) fn read_domain_report(
    db_path: &Path,
    domain: &str,
    chrome_pass: Option<String>,
) -> std::result::Result<Result, (Error, Option<Result>)> {
    let result = read_domain_inner(db_path, domain, chrome_pass).map_err(|error| (error, None))?;
    if result.header.is_empty() && result.failed > 0 {
        return Err((Error::NoKey, Some(result)));
    }
    Ok(result)
}

fn read_domain_inner(db_path: &Path, domain: &str, chrome_pass: Option<String>) -> std::result::Result<Result, Error> {
    let temp = tempfile::tempdir()?;
    let copied = temp.path().join("Cookies.db");
    fs::copy(db_path, &copied)?;
    for suffix in ["-wal", "-shm"] {
        if db_path
            .with_file_name(format!(
                "{}{}",
                db_path.file_name().unwrap_or_default().to_string_lossy(),
                suffix
            ))
            .is_file()
        {
            let source = PathBuf::from(format!("{}{}", db_path.display(), suffix));
            let target = PathBuf::from(format!("{}{}", copied.display(), suffix));
            let _ = fs::copy(source, target);
        }
    }
    let connection = Connection::open_with_flags(&copied, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| Error::Database(error.to_string()))?;
    // An older table has no expiry columns.
    let mut stmt = connection
        .prepare("SELECT host_key,name,encrypted_value,value,COALESCE(has_expires,0),COALESCE(expires_utc,0) FROM cookies WHERE host_key LIKE ?1")
        .or_else(|_| connection.prepare("SELECT host_key,name,encrypted_value,value FROM cookies WHERE host_key LIKE ?1"))
        .map_err(|error| Error::Database(error.to_string()))?;
    let rows = stmt
        .query_map([format!("%{domain}%")], |row| {
            let (has_expires, expires_utc) = if row.as_ref().column_count() > 5 {
                (row.get::<_, i64>(4)?, row.get::<_, i64>(5)?)
            } else {
                (0, 0)
            };
            let expires_at = if has_expires != 0 && expires_utc > 0 {
                expires_utc / 1_000_000 - EPOCH_OFFSET
            } else {
                0
            };
            Ok(Row {
                host: row.get(0)?,
                name: row.get(1)?,
                encrypted: row.get(2)?,
                plain: row.get(3)?,
                expires_at,
            })
        })
        .map_err(|error| Error::Database(error.to_string()))?;
    let now = chrono::Utc::now().timestamp();
    let mut records = Vec::new();
    for row in rows {
        // A row that cannot be scanned means the table's columns moved; skipping it would report
        // an empty jar as a healthy "session not found".
        let row = row.map_err(|error| Error::Database(format!("scan chromium cookie row: {error}")))?;
        if row.expires_at > 0 && row.expires_at <= now {
            continue;
        }
        records.push(row);
    }
    if records.is_empty() {
        return Err(Error::NoDatabase);
    }
    let keys = load_chromium_key(db_path, &records, chrome_pass);
    let mut result = Result {
        key_found: keys.is_some(),
        ..Result::default()
    };
    for row in records {
        let value = if row.encrypted.is_empty() {
            result.plain += 1;
            row.plain
        } else if let Some((key, key128)) = &keys {
            if let Some(value) = decrypt_cookie(&row.encrypted, key, key128)
                .map(|bytes| strip_domain_prefix(&bytes, &row.host))
            {
                result.decrypted += 1;
                String::from_utf8_lossy(&value).into_owned()
            } else {
                result.failed += 1;
                continue;
            }
        } else {
            result.failed += 1;
            continue;
        };
        result.cookies.push(Cookie {
            host: row.host,
            name: row.name,
            value,
            expires_at: row.expires_at,
        });
    }
    result.header = build_header(&result.cookies, domain);
    result.expired = expiring_session_cookies(&result, Duration::from_secs(7 * 24 * 3600));
    Ok(result)
}

fn load_chromium_key(db_path: &Path, rows: &[Row], chrome_pass: Option<String>) -> Option<(Vec<u8>, Vec<u8>)> {
    let browser = browser_from_path(db_path);
    let local_state = db_path
        .ancestors()
        .take(5)
        .map(|parent| parent.join("Local State"))
        .find(|path| path.is_file());
    if cfg!(windows)
        && let Some(path) = local_state
            && let Ok(bytes) = fs::read(path)
            && let Ok(state) = serde_json::from_slice::<LocalState>(&bytes)
            && let Ok(mut data) =
                base64::engine::general_purpose::STANDARD.decode(state.os_crypt.encrypted_key)
        {
            if data.starts_with(b"DPAPI") {
                data.drain(..5);
            }
            return dpapi_unprotect(&data).map(|key| (key, Vec::new()));
        }
    let mut passwords = Vec::new();
    if let Some(pass) = chrome_pass {
        passwords.push(pass);
    } else {
        let secrets = match std::env::consts::OS {
            "macos" => keychain_password(browser).into_iter().collect(),
            "windows" => Vec::new(),
            _ => super::keyring::secrets(),
        };
        passwords.extend(secrets.into_iter().filter(|secret| !secret.is_empty()));
    }
    passwords.extend(["peanuts".to_owned(), String::new()]);
    let mut best = None;
    let mut best_score = 0;
    for password in passwords {
        let candidate = pbkdf2_key(&password, 32);
        let candidate128 = pbkdf2_key_rounds(&password, 16, 1003);
        let legacy128 = pbkdf2_key(&password, 16);
        let score = rows
            .iter()
            .filter(|row| {
                !row.encrypted.is_empty()
                    && (decrypt_cookie(&row.encrypted, &candidate, &candidate128).is_some()
                        || decrypt_cookie(&row.encrypted, &candidate, &legacy128).is_some())
            })
            .count();
        if score > best_score {
            best = Some((candidate, candidate128));
            best_score = score;
        }
    }
    best
}

pub(crate) fn browser_from_path(path: &Path) -> &str {
    let lower = path.to_string_lossy().to_lowercase().replace('\\', "/");
    if lower.contains("brave") {
        "brave"
    } else if lower.contains("edge") {
        "edge"
    } else if lower.contains("vivaldi") {
        "vivaldi"
    } else if lower.contains("arc") {
        "arc"
    } else if lower.contains("chromium") {
        "chromium"
    } else {
        "chrome"
    }
}

fn keychain_password(browser: &str) -> Option<String> {
    let service = match browser {
        "chrome" => "Chrome Safe Storage",
        "chromium" => "Chromium Safe Storage",
        "brave" => "Brave Safe Storage",
        "edge" => "Microsoft Edge Safe Storage",
        "vivaldi" => "Vivaldi Safe Storage",
        "arc" => "Arc Safe Storage",
        _ => return None,
    };
    let output = std::process::Command::new("security")
        .args(["find-generic-password", "-s", service, "-w"])
        .output()
        .ok()?;
    String::from_utf8(output.stdout)
        .ok()
        .map(|s| s.trim().to_owned())
}

fn pbkdf2_key(password: &str, length: usize) -> Vec<u8> {
    let mut output = vec![0u8; length];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA1,
        std::num::NonZeroU32::MIN,
        b"saltysalt",
        password.as_bytes(),
        &mut output,
    );
    output
}

fn pbkdf2_key_rounds(password: &str, length: usize, rounds: u32) -> Vec<u8> {
    let mut output = vec![0u8; length];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA1,
        std::num::NonZeroU32::new(rounds.max(1)).unwrap_or(std::num::NonZeroU32::MIN),
        b"saltysalt",
        password.as_bytes(),
        &mut output,
    );
    output
}
fn decrypt_cookie(buf: &[u8], key: &[u8], key128: &[u8]) -> Option<Vec<u8>> {
    if buf.len() < 4 {
        return None;
    }
    if buf.starts_with(b"v10") || buf.starts_with(b"v11") {
        let rest = &buf[3..];
        if key.len() == 32 && rest.len() >= 12 + 16 {
            let cipher = Aes256Gcm::new_from_slice(key).ok()?;
            if let Ok(value) = cipher.decrypt(Nonce::from_slice(&rest[..12]), &rest[12..]) {
                return Some(value);
            }
        }
        if key128.len() == 16 && rest.len() >= 16 && rest.len().is_multiple_of(16) {
            use aes::cipher::{BlockDecrypt, generic_array::GenericArray};
            let cipher = aes::Aes128::new_from_slice(key128).ok()?;
            let mut previous = [0x20u8; 16];
            let mut plain = Vec::with_capacity(rest.len());
            for block in rest.as_chunks::<16>().0 {
                let mut current = GenericArray::clone_from_slice(block);
                cipher.decrypt_block(&mut current);
                for index in 0..16 {
                    plain.push(current[index] ^ previous[index]);
                }
                previous.copy_from_slice(block);
            }
            let plain = strip_padding(plain)?;
            return Some(plain);
        }
        return None;
    }
    dpapi_unprotect(buf)
}

/// Removes PKCS#7 padding; an impossible padding length is refused.
fn strip_padding(mut plain: Vec<u8>) -> Option<Vec<u8>> {
    let padding = usize::from(*plain.last()?);
    if padding == 0
        || padding > 16
        || plain.len() < padding
        || plain[plain.len() - padding..].iter().any(|byte| usize::from(*byte) != padding)
    {
        return None;
    }
    plain.truncate(plain.len() - padding);
    Some(plain)
}

#[cfg(windows)]
fn dpapi_unprotect(_buf: &[u8]) -> Option<Vec<u8>> {
    None
}
#[cfg(not(windows))]
fn dpapi_unprotect(_buf: &[u8]) -> Option<Vec<u8>> {
    None
}

fn strip_domain_prefix(value: &[u8], host: &str) -> Vec<u8> {
    if value.len() >= 32 && value[..32] == Sha256::digest(host.as_bytes())[..] {
        value[32..].to_vec()
    } else {
        value.to_vec()
    }
}

/// Long-lived session cookies already expired or expiring within `within`. The rotating
/// `__Secure-1PSIDTS` is left out on purpose: its rotation is not a sign of a dead session.
pub fn expiring_session_cookies(result: &Result, within: Duration) -> Vec<String> {
    let cutoff = chrono::Utc::now().timestamp() + within.as_secs() as i64;
    result
        .cookies
        .iter()
        .filter(|cookie| {
            matches!(
                cookie.name.as_str(),
                "SID" | "HSID" | "SSID" | "APISID" | "SAPISID" | "__Secure-1PSID" | "__Secure-3PSID"
            ) && cookie.expires_at > 0
                && cookie.expires_at <= cutoff
        })
        .map(|cookie| cookie.name.clone())
        .collect()
}

fn build_header(cookies: &[Cookie], domain: &str) -> String {
    let names: &[&str] = match domain {
        "google" => &GOOGLE_NAMES,
        "deepseek" => &DEEPSEEK_NAMES,
        _ => {
            return cookies
                .iter()
                .filter(|cookie| !cookie.value.is_empty())
                .map(|cookie| format!("{}={}", cookie.name, cookie.value))
                .collect::<Vec<_>>()
                .join("; ");
        }
    };
    let mut best: HashMap<&str, &Cookie> = HashMap::new();
    for cookie in cookies
        .iter()
        .filter(|cookie| names.contains(&cookie.name.as_str()) && !cookie.value.is_empty())
    {
        let score = host_score(&cookie.host);
        if best.get(cookie.name.as_str()).is_none_or(|previous| {
            score > host_score(&previous.host)
                || (score == host_score(&previous.host) && cookie.expires_at > previous.expires_at)
        }) {
            best.insert(&cookie.name, cookie);
        }
    }
    names
        .iter()
        .filter_map(|name| {
            best.get(name)
                .map(|cookie| format!("{}={}", name, cookie.value))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

pub fn normalize_cookie_header_input(raw: &str) -> std::result::Result<String, String> {
    let mut input = raw.trim();
    if input
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("bearer "))
    {
        input = input[7..].trim();
    }
    if input
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("cookie:"))
    {
        input = input[7..].trim();
    }
    if !input.starts_with(['[', '{']) {
        return Ok(input.to_owned());
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(input) else {
        return Err("invalid cookie JSON: expected an array of cookie objects or an object with a cookies array".into());
    };
    if let Some(items) = value.as_array().or_else(|| value.get("cookies").and_then(serde_json::Value::as_array))
        && items.is_empty()
    {
        return Ok(String::new());
    }
    let entries = if let Some(items) = value.as_array() {
        items
    } else if let Some(items) = value.get("cookies").and_then(serde_json::Value::as_array) {
        items
    } else {
        return Err("invalid cookie JSON: expected an array of cookie objects or an object with a cookies array".into());
    };
    entries
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let Some(object) = item.as_object() else {
                return Err(format!(
                    "invalid cookie JSON at index {index}: expected an object"
                ));
            };
            let Some(name) = object
                .get("name")
                .and_then(serde_json::Value::as_str)
                .filter(|name| !name.is_empty())
            else {
                return Err(format!(
                    "invalid cookie JSON at index {index}: missing required field 'name'"
                ));
            };
            let Some(value) = object.get("value").and_then(serde_json::Value::as_str) else {
                return Err(format!(
                    "invalid cookie JSON at index {index}: missing required field 'value'"
                ));
            };
            Ok(format!("{name}={value}"))
        })
        .collect::<std::result::Result<Vec<_>, _>>()
        .map(|parts| parts.join("; "))
}
fn host_score(host: &str) -> u8 {
    if host.starts_with('.') {
        3
    } else if host.contains('.') {
        2
    } else {
        1
    }
}

pub fn profile_from_cookie_db(path: &Path) -> PathBuf {
    let mut profile = path.parent().unwrap_or(path);
    if profile
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("Network"))
    {
        profile = profile.parent().unwrap_or(profile);
    }
    profile.to_path_buf()
}

pub fn detect_profile_lock(path: &Path) -> Option<PathBuf> {
    let profile = profile_from_cookie_db(path);
    let user_data = profile.parent().unwrap_or(&profile);
    for dir in [profile.as_path(), user_data] {
        for lock in ["SingletonLock", "lockfile", "parent.lock", ".parentlock"] {
            let candidate = dir.join(lock);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_header_uses_canonical_order_and_wide_cookie() {
        let cookies = [
            Cookie {
                host: ".google.com".into(),
                name: "NID".into(),
                value: "nid".into(),
                expires_at: 0,
            },
            Cookie {
                host: "accounts.google.com".into(),
                name: "SID".into(),
                value: "narrow".into(),
                expires_at: 0,
            },
            Cookie {
                host: ".google.com".into(),
                name: "SID".into(),
                value: "wide".into(),
                expires_at: 0,
            },
        ];
        assert_eq!(build_header(&cookies, "google"), "SID=wide; NID=nid");
    }

    #[test]
    fn find_cookie_db_accepts_profile_and_database_paths() {
        let root = tempfile::tempdir().expect("tempdir");
        let profile = root.path().join("Default/Network");
        fs::create_dir_all(&profile).expect("profile dir");
        let db = profile.join("Cookies");
        fs::write(&db, b"SQLite format 3").expect("cookie db");
        assert_eq!(
            find_cookie_db(db.to_str().expect("path")).expect("found"),
            db
        );
        assert!(matches!(
            find_cookie_db(root.path().join("missing").to_str().expect("path")),
            Err(Error::NoDatabase)
        ));
    }

    fn cookie(host: &str, name: &str, value: &str, expires_at: i64) -> Cookie {
        Cookie { host: host.into(), name: name.into(), value: value.into(), expires_at }
    }

    // go: internal/browsercookies/header_test.go::TestNormalizeCookieHeaderInput
    #[test]
    fn normalize_cookie_header_input_cases() {
        let ok = [
            (r#"[{"name":"hatch_sess","value":"abc==","domain":".muse.ai","path":"/"},{"name":"hatch_gw","value":"gw1"}]"#, "hatch_sess=abc==; hatch_gw=gw1"),
            (r#"{"cookies":[{"name":"hatch_sess","value":"abc=="},{"name":"hatch_gw","value":"gw1"}]}"#, "hatch_sess=abc==; hatch_gw=gw1"),
            ("hatch_sess=abc==; hatch_gw=gw1", "hatch_sess=abc==; hatch_gw=gw1"),
            ("Bearer hatch_sess=abc==", "hatch_sess=abc=="),
            ("Cookie: hatch_sess=abc==", "hatch_sess=abc=="),
            ("[]", ""),
            (r#"{"cookies":[]}"#, ""),
            ("", ""),
        ];
        for (raw, want) in ok {
            assert_eq!(normalize_cookie_header_input(raw).as_deref(), Ok(want), "{raw}");
        }
        for raw in [
            r#"[{"name":"hatch_sess","value":"#,
            r#"{"cookies":"not an array"}"#,
            r#"{"cookies":[{"name":"hatch_sess"}]}"#,
            r#"[{"value":"abc"}]"#,
            r#"["hatch_sess=abc"]"#,
        ] {
            assert!(normalize_cookie_header_input(raw).is_err(), "{raw}");
        }
    }

    // go: internal/browsercookies/header_test.go::TestBuildHeaderUsesTheCanonicalOrder
    #[test]
    fn build_header_canonical_order() {
        let cookies = [
            cookie(".google.com", "NID", "nid-value", 0),
            cookie(".google.com", "__Secure-1PSIDTS", "ts-value", 0),
            cookie(".google.com", "__Secure-1PSID", "psid-value", 0),
            cookie(".google.com", "SID", "sid-value", 0),
            cookie(".google.com", "COMPASS", "compass-value", 0),
        ];
        assert_eq!(
            build_header(&cookies, "google"),
            "SID=sid-value; __Secure-1PSID=psid-value; __Secure-1PSIDTS=ts-value; NID=nid-value"
        );
    }

    // go: internal/browsercookies/header_test.go::TestBuildHeaderPrefersTheCookieThatCoversEveryHost
    #[test]
    fn build_header_prefers_the_cookie_covering_every_host() {
        let cookies = [
            cookie(".google.com", "SID", "the-wide-one", 0),
            cookie("accounts.google.com", "SID", "the-narrow-one", 0),
        ];
        assert!(build_header(&cookies, "google").contains("SID=the-wide-one"));
    }

    // go: internal/browsercookies/header_test.go::TestBuildHeaderSkipsAnEmptyValue
    #[test]
    fn build_header_skips_an_empty_value() {
        let cookies = [cookie(".google.com", "SID", "", 0), cookie(".google.com", "NID", "nid-value", 0)];
        assert_eq!(build_header(&cookies, "google"), "NID=nid-value");
    }

    // go: internal/browsercookies/header_test.go::TestFindCookieDBFindsAProfilePath
    #[test]
    fn find_cookie_db_finds_a_profile_path() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("Default/Network");
        fs::create_dir_all(&profile).unwrap();
        let db = profile.join("Cookies");
        fs::write(&db, b"sqlite").unwrap();
        assert_eq!(find_cookie_db(db.to_str().unwrap()).unwrap(), db);
    }

    // go: internal/browsercookies/header_test.go::TestFindCookieDBReportsAMissingPath
    #[test]
    fn find_cookie_db_reports_a_missing_path() {
        let dir = tempfile::tempdir().unwrap();
        assert!(find_cookie_db(dir.path().join("nope/Cookies").to_str().unwrap()).is_err());
    }

    // go: internal/browsercookies/header_test.go::TestDetectProfileLockFindsTheLock
    #[test]
    fn detect_profile_lock_finds_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("Default");
        fs::create_dir_all(profile.join("Network")).unwrap();
        let lock = profile.join("SingletonLock");
        fs::write(&lock, b"").unwrap();
        assert_eq!(detect_profile_lock(&profile.join("Network/Cookies")), Some(lock));
    }

    // go: internal/browsercookies/header_test.go::TestDetectProfileLockReportsNoLock
    #[test]
    fn detect_profile_lock_reports_no_lock() {
        let dir = tempfile::tempdir().unwrap();
        let profile = dir.path().join("Default");
        fs::create_dir_all(profile.join("Network")).unwrap();
        assert_eq!(detect_profile_lock(&profile.join("Network/Cookies")), None);
    }

    // go: internal/browsercookies/header_test.go::TestExpiringSessionCookiesIgnoresTheRotatingOne
    #[test]
    fn expiring_session_cookies_ignore_the_rotating_one() {
        let result = Result {
            cookies: vec![cookie("", "__Secure-1PSIDTS", "", 1), cookie("", "SID", "", 1)],
            ..Result::default()
        };
        assert_eq!(expiring_session_cookies(&result, Duration::ZERO), ["SID"]);
    }

    // go: internal/browsercookies/header_test.go::TestBrowserFromDBPathNamesTheBrowser
    #[test]
    fn browser_from_path_names_the_browser() {
        for (path, want) in [
            ("/home/u/.config/google-chrome/Default/Network/Cookies", "chrome"),
            ("/home/u/.config/BraveSoftware/Brave-Browser/Default/Cookies", "brave"),
            (r"/home/u/AppData/Local/Microsoft/Edge/User Data/Default/Cookies", "edge"),
            ("/home/u/.config/chromium/Default/Cookies", "chromium"),
            ("/home/u/.config/vivaldi/Default/Cookies", "vivaldi"),
        ] {
            assert_eq!(browser_from_path(Path::new(path)), want, "{path}");
        }
    }

    use aes::cipher::{BlockEncrypt, generic_array::GenericArray};

    fn random(len: usize) -> Vec<u8> {
        use rand::RngCore;
        let mut bytes = vec![0u8; len];
        rand::rng().fill_bytes(&mut bytes);
        bytes
    }

    fn seal_gcm(key: &[u8], version: &str, value: &str) -> Vec<u8> {
        let cipher = Aes256Gcm::new_from_slice(key).unwrap();
        let nonce = random(12);
        let sealed = cipher.encrypt(Nonce::from_slice(&nonce), value.as_bytes()).unwrap();
        [version.as_bytes(), &nonce, &sealed].concat()
    }

    // go: internal/browsercookies/decrypt_test.go::TestDecryptCookieBytesOpensAGCMValue
    #[test]
    fn decrypt_opens_a_gcm_value() {
        let key = random(32);
        let sealed = seal_gcm(&key, "v11", "the cookie value");
        assert_eq!(decrypt_cookie(&sealed, &key, &[]).as_deref(), Some(&b"the cookie value"[..]));
    }

    // go: internal/browsercookies/decrypt_test.go::TestDecryptCookieBytesOpensACBCValue
    #[test]
    fn decrypt_opens_a_cbc_value() {
        let key = random(16);
        let plain = b"an older cookie value";
        let pad = 16 - plain.len() % 16;
        let mut padded = plain.to_vec();
        padded.extend(std::iter::repeat_n(pad as u8, pad));
        let cipher = aes::Aes128::new_from_slice(&key).unwrap();
        let mut previous = [0x20u8; 16];
        let mut sealed = b"v10".to_vec();
        for block in padded.chunks(16) {
            let mut mixed: [u8; 16] = std::array::from_fn(|i| block[i] ^ previous[i]);
            let mut generic = GenericArray::from(mixed);
            cipher.encrypt_block(&mut generic);
            mixed = generic.into();
            sealed.extend_from_slice(&mixed);
            previous = mixed;
        }
        assert_eq!(decrypt_cookie(&sealed, &[], &key).as_deref(), Some(&plain[..]));
    }

    // go: internal/browsercookies/decrypt_test.go::TestDecryptCookieBytesRefusesTheWrongKey
    #[test]
    fn decrypt_refuses_the_wrong_key() {
        let sealed = seal_gcm(&random(32), "v11", "secret");
        assert_eq!(decrypt_cookie(&sealed, &random(32), &[]), None);
    }

    // go: internal/browsercookies/decrypt_test.go::TestStripDomainPrefixRemovesTheHostBinding
    #[test]
    fn strip_domain_prefix_removes_the_host_binding() {
        let host = ".google.com";
        let bound = [&Sha256::digest(host.as_bytes())[..], b"the value"].concat();
        assert_eq!(strip_domain_prefix(&bound, host), b"the value");
    }

    // go: internal/browsercookies/decrypt_test.go::TestStripDomainPrefixKeepsAValueWithoutTheBinding
    #[test]
    fn strip_domain_prefix_keeps_an_unbound_value() {
        let value = b"a value from an older browser";
        assert_eq!(strip_domain_prefix(value, ".google.com"), value);
    }

    // go: internal/browsercookies/decrypt_test.go::TestStripPaddingRefusesABadPadding
    #[test]
    fn strip_padding_refuses_an_impossible_length() {
        let mut block = vec![0xAB; 16];
        block[15] = 0xFF;
        assert_eq!(strip_padding(block), None);
    }

    struct SeedRow {
        host: &'static str,
        name: &'static str,
        encrypted: Vec<u8>,
        plain: &'static str,
    }

    fn write_cookie_database(path: &Path, rows: &[SeedRow]) {
        let db = Connection::open(path).unwrap();
        db.execute_batch(
            "CREATE TABLE cookies (host_key TEXT, name TEXT, value TEXT, encrypted_value BLOB,
             has_expires INTEGER DEFAULT 0, expires_utc INTEGER DEFAULT 0, is_persistent INTEGER DEFAULT 1)",
        )
        .unwrap();
        for row in rows {
            db.execute(
                "INSERT INTO cookies (host_key, name, value, encrypted_value, has_expires, expires_utc) VALUES (?, ?, ?, ?, 0, 0)",
                rusqlite::params![row.host, row.name, row.plain, row.encrypted],
            )
            .unwrap();
        }
    }

    // go: internal/browsercookies/read_test.go::TestReadSealsAndUnsealsAWholeDatabase
    #[test]
    fn read_unseals_a_whole_database() {
        let password = "a-password-only-this-suite-knows";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Cookies");
        write_cookie_database(
            &path,
            &[
                SeedRow { host: ".google.com", name: "__Secure-1PSIDTS", encrypted: seal_gcm(&pbkdf2_key(password, 32), "v11", "the-session-value"), plain: "" },
                SeedRow { host: ".google.com", name: "NID", encrypted: Vec::new(), plain: "a cookie stored without a seal" },
            ],
        );
        let result = read_domain_report(&path, "google", Some(password.to_owned())).map_err(|(error, _)| error).unwrap();
        assert!(result.header.contains("__Secure-1PSIDTS=the-session-value"), "{}", result.header);
        assert!(result.header.contains("NID=a cookie stored without a seal"), "{}", result.header);
        assert_eq!((result.decrypted, result.plain, result.key_found), (1, 1, true));
    }

    // go: internal/browsercookies/read_test.go::TestReadReportsAKeyItCannotFind
    #[test]
    fn read_reports_a_key_it_cannot_find() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Cookies");
        write_cookie_database(
            &path,
            &[SeedRow { host: ".google.com", name: "__Secure-1PSIDTS", encrypted: seal_gcm(&[0; 32], "v11", "a value nobody can open"), plain: "" }],
        );
        let outcome = read_domain_report(&path, "google", Some("a-password-that-opens-nothing".into()));
        let (error, result) = outcome.expect_err("a database whose key cannot be found must not read");
        assert!(matches!(error, Error::NoKey), "{error}");
        assert_eq!(result.expect("a result alongside the error").failed, 1);
    }

    // go: internal/browsercookies/read_test.go::TestReadReportsAnEmptyDatabase
    #[test]
    fn read_reports_an_empty_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Cookies");
        write_cookie_database(&path, &[]);
        assert!(read(&path).is_err(), "a database with no Google cookies");
    }

    // go: internal/browsercookies/read_test.go::TestReadChromiumRowsSurfacesScanErrors
    #[test]
    fn a_row_that_cannot_be_scanned_is_an_error_not_a_skip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Cookies");
        write_cookie_database(
            &path,
            &[SeedRow { host: ".google.com", name: "__Secure-1PSIDTS", encrypted: Vec::new(), plain: "a-session-value" }],
        );
        Connection::open(&path)
            .unwrap()
            .execute("UPDATE cookies SET expires_utc = 'not-a-number'", [])
            .unwrap();
        let error = read_domain(&path, "google.com").expect_err("the scan failure must surface");
        assert!(error.to_string().contains("scan chromium cookie row"), "{error}");
    }
}
