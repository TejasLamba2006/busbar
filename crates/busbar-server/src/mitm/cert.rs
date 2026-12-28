//! Root CA and per-domain leaf certificates (Go `internal/mitm/cert.go`).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose, SanType,
};
use time::{Duration, OffsetDateTime};

pub const MITM_DIR_NAME: &str = "mitm";
pub const CA_CERT_NAME: &str = "rootCA.pem";
pub const CA_KEY_NAME: &str = "rootCA-key.pem";
pub const CERT_DIR_NAME: &str = "certs";
const LEAF_VALIDITY: Duration = Duration::days(365);
const CA_VALIDITY: Duration = Duration::days(3650);

/// A signing CA: the certificate (re-created from its params so it can issue)
/// plus the original PEM that is shown to users and installed in trust stores.
pub struct RootCa {
    pub cert_pem: String,
    cert: rcgen::Certificate,
    key: KeyPair,
}

pub fn mitm_dir(base_dir: &Path) -> PathBuf {
    base_dir.join(MITM_DIR_NAME)
}

pub fn cert_dir(base_dir: &Path) -> PathBuf {
    mitm_dir(base_dir).join(CERT_DIR_NAME)
}

/// Paths of the root CA certificate and key.
pub fn root_ca_paths(base_dir: &Path) -> (PathBuf, PathBuf) {
    let d = mitm_dir(base_dir);
    (d.join(CA_CERT_NAME), d.join(CA_KEY_NAME))
}

/// Generates a root CA if one does not exist, else loads it (Go `EnsureRootCA`); a fresh CA is
/// installed into the system trust store (needs `sudo`) only when `install_trust` is set.
pub fn ensure_root_ca_with(base_dir: &Path, install_trust: bool) -> Result<RootCa, String> {
    std::fs::create_dir_all(cert_dir(base_dir)).map_err(|e| format!("create mitm dir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ =
            std::fs::set_permissions(cert_dir(base_dir), std::fs::Permissions::from_mode(0o700));
    }
    let (cert_path, key_path) = root_ca_paths(base_dir);
    if let Ok(ca) = load_root_ca(&cert_path, &key_path) {
        return Ok(ca);
    }
    let ca = generate_root_ca().map_err(|e| format!("generate root CA: {e}"))?;
    save_root_ca(&cert_path, &key_path, &ca).map_err(|e| format!("save root CA: {e}"))?;
    // Non-fatal: the cert file is saved; install manually if sudo is unavailable.
    if install_trust && let Err(e) = install_root_ca(&cert_path) {
        eprintln!(
            "[mitm] warning: root CA install failed: {e} (cert saved at {})",
            cert_path.display()
        );
    }
    Ok(ca)
}

pub fn load_root_ca(cert_path: &Path, key_path: &Path) -> Result<RootCa, String> {
    let cert_pem = std::fs::read_to_string(cert_path).map_err(|e| e.to_string())?;
    let key_pem = std::fs::read_to_string(key_path).map_err(|e| e.to_string())?;
    let key = KeyPair::from_pem(&key_pem).map_err(|e| e.to_string())?;
    let params = CertificateParams::from_ca_cert_pem(&cert_pem).map_err(|e| e.to_string())?;
    if !matches!(params.is_ca, IsCa::Ca(_)) {
        return Err("root CA certificate is not a CA".into());
    }
    let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
    Ok(RootCa {
        cert_pem,
        cert,
        key,
    })
}

/// A fresh self-signed root CA. shortcut: ECDSA P-256 (ring cannot generate RSA);
/// existing RSA CAs written by the Go build still load.
pub fn generate_root_ca() -> Result<RootCa, String> {
    let key = KeyPair::generate().map_err(|e| e.to_string())?;
    let mut params = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "Busbar MITM Root CA");
    dn.push(DnType::OrganizationName, "Busbar");
    params.distinguished_name = dn;
    let now = OffsetDateTime::now_utc();
    params.not_before = now - Duration::hours(24);
    params.not_after = now + CA_VALIDITY;
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(1));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
    Ok(RootCa {
        cert_pem: cert.pem(),
        cert,
        key,
    })
}

pub fn save_root_ca(cert_path: &Path, key_path: &Path, ca: &RootCa) -> Result<(), String> {
    busbar_core::atomicfile::write_file(cert_path, ca.cert_pem.as_bytes(), 0o644)
        .map_err(|e| format!("write root CA cert {}: {e}", cert_path.display()))?;
    busbar_core::atomicfile::write_file(key_path, ca.key.serialize_pem().as_bytes(), 0o600)
        .map_err(|e| format!("write root CA key {}: {e}", key_path.display()))
}

fn install_root_ca(cert_path: &Path) -> std::io::Result<()> {
    if std::env::var("NO_INSTALL_CA").is_ok_and(|v| v == "1") {
        return Ok(());
    }
    let run = |args: &[&str]| -> std::io::Result<()> {
        let status = std::process::Command::new("sudo").args(args).status()?;
        if status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(format!("sudo {} failed", args[0])))
        }
    };
    let cert = cert_path.to_string_lossy();
    match std::env::consts::OS {
        "macos" => run(&[
            "security",
            "add-trusted-cert",
            "-d",
            "-r",
            "trustRoot",
            "-k",
            "/Library/Keychains/System.keychain",
            &cert,
        ]),
        "linux" => {
            run(&[
                "cp",
                &cert,
                "/usr/local/share/ca-certificates/busbar-mitm-root.crt",
            ])?;
            run(&["update-ca-certificates"])
        }
        _ => {
            eprintln!("[mitm] Install root CA manually:\n  cp {cert} ~/.busbar-mitm-root.crt");
            Ok(())
        }
    }
}

/// A TLS leaf certificate for `domain` signed by `ca`.
pub struct Leaf {
    pub cert_pem: String,
    pub key_pem: String,
    pub cert_der: Vec<u8>,
}

pub fn generate_leaf_cert(domain: &str, ca: &RootCa) -> Result<Leaf, String> {
    let key = KeyPair::generate().map_err(|e| e.to_string())?;
    let mut params = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, domain);
    params.distinguished_name = dn;
    params.subject_alt_names = vec![SanType::DnsName(
        domain.try_into().map_err(|e: rcgen::Error| e.to_string())?,
    )];
    let now = OffsetDateTime::now_utc();
    params.not_before = now - Duration::hours(1);
    params.not_after = now + LEAF_VALIDITY;
    params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let cert = params
        .signed_by(&key, &ca.cert, &ca.key)
        .map_err(|e| e.to_string())?;
    Ok(Leaf {
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
        cert_der: cert.der().to_vec(),
    })
}

/// Only DNS-safe characters: a domain must not escape the cert directory.
pub fn valid_cert_domain(domain: &str) -> bool {
    !domain.is_empty()
        && domain.len() <= 253
        && domain
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
}

static LEAF_LOCKS: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The cached leaf for `domain`, generating one when missing or expired. Serialized
/// per domain so concurrent handshakes cannot generate two different certs.
pub fn get_or_create_leaf_cert(base_dir: &Path, domain: &str, ca: &RootCa) -> Result<Leaf, String> {
    if !valid_cert_domain(domain) {
        return Err(format!("invalid cert domain: {domain:?}"));
    }
    let dir = cert_dir(base_dir);
    let cert_path = dir.join(format!("{domain}.pem"));
    let key_path = dir.join(format!("{domain}-key.pem"));
    let lock = LEAF_LOCKS
        .lock()
        .map_err(|e| e.to_string())?
        .entry(domain.to_owned())
        .or_default()
        .clone();
    let _guard = lock.lock().map_err(|e| e.to_string())?;
    if let (Ok(cert_pem), Ok(key_pem)) = (
        std::fs::read_to_string(&cert_path),
        std::fs::read_to_string(&key_path),
    ) && let Some(der) = pem_first_der(&cert_pem)
        && cert_not_expired(&der)
        && KeyPair::from_pem(&key_pem).is_ok()
    {
        return Ok(Leaf {
            cert_pem,
            key_pem,
            cert_der: der,
        });
    }
    let leaf = generate_leaf_cert(domain, ca)?;
    busbar_core::atomicfile::write_file(&cert_path, leaf.cert_pem.as_bytes(), 0o644)
        .map_err(|e| format!("write leaf cert {}: {e}", cert_path.display()))?;
    busbar_core::atomicfile::write_file(&key_path, leaf.key_pem.as_bytes(), 0o600)
        .map_err(|e| format!("write leaf key {}: {e}", key_path.display()))?;
    Ok(leaf)
}

fn pem_first_der(pem: &str) -> Option<Vec<u8>> {
    let body: String = pem
        .lines()
        .skip_while(|l| !l.starts_with("-----BEGIN CERTIFICATE"))
        .skip(1)
        .take_while(|l| !l.starts_with("-----END"))
        .collect();
    base64::Engine::decode(&base64::engine::general_purpose::STANDARD, body.trim()).ok()
}

fn cert_not_expired(der: &[u8]) -> bool {
    x509_not_after(der).is_some_and(|t| t > OffsetDateTime::now_utc().unix_timestamp())
}

/// `notAfter` (unix seconds) of a DER certificate.
fn x509_not_after(der: &[u8]) -> Option<i64> {
    x509_parser::parse_x509_certificate(der)
        .ok()
        .map(|(_, cert)| cert.validity().not_after.timestamp())
}
