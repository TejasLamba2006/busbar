use aes_gcm::{Aes256Gcm, KeyInit, Nonce, aead::Aead};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use rand::TryRngCore;
use std::{env, error::Error as StdError, fmt, sync::RwLock};

pub const MASTER_KEY_ENV: &str = "ROUTER_MASTER_KEY";
pub const PREVIOUS_MASTER_KEY_ENV: &str = "ROUTER_MASTER_KEY_PREVIOUS";
pub const KEY_SIZE: usize = 32;

#[derive(Debug)]
pub enum VaultError {
    Disabled,
    Tampered,
    InvalidKey(String),
    Crypto(String),
    Poisoned,
}
impl fmt::Display for VaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => f.write_str("vault: no master key configured"),
            Self::Tampered => f.write_str("vault: authentication failed"),
            Self::InvalidKey(e) | Self::Crypto(e) => f.write_str(e),
            Self::Poisoned => f.write_str("vault key lock poisoned"),
        }
    }
}
impl StdError for VaultError {}

pub struct Vault {
    keys: RwLock<Keys>,
}
struct Keys {
    current: Vec<u8>,
    previous: Vec<u8>,
}

impl Vault {
    pub fn new_disabled() -> Self {
        Self {
            keys: RwLock::new(Keys {
                current: Vec::new(),
                previous: Vec::new(),
            }),
        }
    }
    pub fn new(master_key: &[u8]) -> Result<Self, VaultError> {
        if master_key.len() != KEY_SIZE {
            return Err(VaultError::InvalidKey(format!(
                "vault.New: master key must be {KEY_SIZE} bytes, got {}",
                master_key.len()
            )));
        }
        Ok(Self {
            keys: RwLock::new(Keys {
                current: master_key.to_vec(),
                previous: Vec::new(),
            }),
        })
    }
    pub fn new_from_env() -> Self {
        let current = master_key_from_env(MASTER_KEY_ENV).unwrap_or_else(|error| {
            tracing::warn!("credential vault disabled: {error}");
            Vec::new()
        });
        let previous = master_key_from_env(PREVIOUS_MASTER_KEY_ENV).unwrap_or_default();
        Self {
            keys: RwLock::new(Keys { current, previous }),
        }
    }
    pub fn enabled(&self) -> bool {
        self.keys
            .read()
            .is_ok_and(|keys| keys.current.len() == KEY_SIZE)
    }
    pub fn seal(&self, plaintext: &str) -> Result<(String, String), VaultError> {
        let keys = self.keys.read().map_err(|_| VaultError::Poisoned)?;
        if keys.current.len() != KEY_SIZE {
            return Err(VaultError::Disabled);
        }
        let mut dek = [0_u8; KEY_SIZE];
        rand::rngs::OsRng
            .try_fill_bytes(&mut dek)
            .map_err(|e| VaultError::Crypto(format!("vault.Seal: read DEK: {e}")))?;
        let ciphertext = seal_with(&dek, plaintext.as_bytes())?;
        let wrapped = seal_with(&keys.current, &dek)?;
        Ok((STANDARD.encode(wrapped), STANDARD.encode(ciphertext)))
    }
    pub fn open(&self, wrapped_dek: &str, ciphertext: &str) -> Result<String, VaultError> {
        if wrapped_dek.is_empty() {
            return Ok(ciphertext.to_owned());
        }
        let keys = self.keys.read().map_err(|_| VaultError::Poisoned)?;
        if keys.current.len() != KEY_SIZE && keys.previous.len() != KEY_SIZE {
            return Err(VaultError::Disabled);
        }
        let raw_dek = decode_base64(wrapped_dek)?;
        let dek = open_with(&keys.current, &raw_dek)
            .or_else(|_| open_with(&keys.previous, &raw_dek))
            .map_err(|_| VaultError::Tampered)?;
        let encrypted = decode_base64(ciphertext)?;
        let plain = open_with(&dek, &encrypted)?;
        String::from_utf8(plain).map_err(|e| VaultError::Crypto(format!("vault.Open: {e}")))
    }
    pub fn rotate(&self, new_master_key: &[u8]) -> Result<(), VaultError> {
        if new_master_key.len() != KEY_SIZE {
            return Err(VaultError::InvalidKey(format!(
                "vault.Rotate: master key must be {KEY_SIZE} bytes, got {}",
                new_master_key.len()
            )));
        }
        let mut keys = self.keys.write().map_err(|_| VaultError::Poisoned)?;
        if keys.current.len() != KEY_SIZE {
            return Err(VaultError::Disabled);
        }
        keys.previous = std::mem::replace(&mut keys.current, new_master_key.to_vec());
        Ok(())
    }
    pub fn rewrap(&self, wrapped_dek: &str, new_master_key: &[u8]) -> Result<String, VaultError> {
        if new_master_key.len() != KEY_SIZE {
            return Err(VaultError::InvalidKey(format!(
                "vault.Rewrap: master key must be {KEY_SIZE} bytes, got {}",
                new_master_key.len()
            )));
        }
        let keys = self.keys.read().map_err(|_| VaultError::Poisoned)?;
        if keys.current.len() != KEY_SIZE {
            return Err(VaultError::Disabled);
        }
        if wrapped_dek.is_empty() {
            return Ok(String::new());
        }
        let raw = decode_base64(wrapped_dek)?;
        let dek = open_with(&keys.current, &raw)
            .or_else(|_| open_with(&keys.previous, &raw))
            .map_err(|_| VaultError::Tampered)?;
        Ok(STANDARD.encode(seal_with(new_master_key, &dek)?))
    }
}

pub fn decode_master_key(encoded: &str) -> Result<Vec<u8>, VaultError> {
    let encoded = encoded.trim();
    if encoded.is_empty() {
        return Err(VaultError::InvalidKey("no master key configured".into()));
    }
    let key = decode_base64(encoded)?;
    if key.len() != KEY_SIZE {
        return Err(VaultError::InvalidKey(format!(
            "masterKey must decode to {KEY_SIZE} bytes, got {}",
            key.len()
        )));
    }
    Ok(key)
}
fn master_key_from_env(name: &str) -> Result<Vec<u8>, VaultError> {
    let value = env::var(name).unwrap_or_default();
    if value.trim().is_empty() {
        return Err(VaultError::Disabled);
    }
    decode_master_key(&value).map_err(|error| VaultError::InvalidKey(format!("{name}: {error}")))
}
fn decode_base64(encoded: &str) -> Result<Vec<u8>, VaultError> {
    STANDARD
        .decode(encoded.trim())
        .map_err(|error| VaultError::InvalidKey(format!("decode base64: {error}")))
}
fn seal_with(key: &[u8], plain: &[u8]) -> Result<Vec<u8>, VaultError> {
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|error| VaultError::Crypto(format!("new cipher: {error}")))?;
    let mut nonce = [0_u8; 12];
    rand::rngs::OsRng
        .try_fill_bytes(&mut nonce)
        .map_err(|error| VaultError::Crypto(format!("read nonce: {error}")))?;
    let encrypted = cipher
        .encrypt(Nonce::from_slice(&nonce), plain)
        .map_err(|_| VaultError::Crypto("AES-GCM encryption failed".into()))?;
    let mut out = Vec::with_capacity(nonce.len() + encrypted.len());
    out.extend_from_slice(&nonce);
    out.extend(encrypted);
    Ok(out)
}
fn open_with(key: &[u8], sealed: &[u8]) -> Result<Vec<u8>, VaultError> {
    if key.len() != KEY_SIZE || sealed.len() < 12 {
        return Err(VaultError::Tampered);
    }
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| VaultError::Tampered)?;
    cipher
        .decrypt(Nonce::from_slice(&sealed[..12]), &sealed[12..])
        .map_err(|_| VaultError::Tampered)
}

#[cfg(test)]
pub(crate) static VAULT_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub struct RepoVault(pub Vault);
impl RepoVault {
    pub fn rotate(&self, new_key: &[u8]) -> Result<(), VaultError> {
        self.0.rotate(new_key)
    }
}
impl busbar_db::repo::Vault for RepoVault {
    fn enabled(&self) -> bool {
        self.0.enabled()
    }
    fn seal(&self, plaintext: &str) -> busbar_db::Result<(String, String)> {
        self.0
            .seal(plaintext)
            .map_err(|error| busbar_core::Error::Internal(error.to_string()))
    }
    fn open(&self, wrapped_dek: &str, ciphertext: &str) -> busbar_db::Result<String> {
        self.0
            .open(wrapped_dek, ciphertext)
            .map_err(|error| busbar_core::Error::Internal(error.to_string()))
    }
    fn rewrap(&self, wrapped_dek: &str, new_master_key: &[u8]) -> busbar_db::Result<String> {
        self.0
            .rewrap(wrapped_dek, new_master_key)
            .map_err(|error| busbar_core::Error::Internal(error.to_string()))
    }
    fn rotate(&self, new_master_key: &[u8]) -> busbar_db::Result<()> {
        self.0
            .rotate(new_master_key)
            .map_err(|error| busbar_core::Error::Internal(error.to_string()))
    }
}

#[cfg(test)]
#[path = "go_tests_vault.rs"]
mod go_tests_vault;
#[cfg(test)]
mod tests {
    use super::*;
    fn key(byte: u8) -> Vec<u8> {
        vec![byte; KEY_SIZE]
    }
    #[test]
    fn seal_roundtrip_is_randomized_and_rewrap_keeps_ciphertext() {
        let vault = Vault::new(&key(1)).expect("vault");
        let (wrapped, ciphertext) = vault.seal("secret").expect("seal");
        let (other_wrapped, other_ciphertext) = vault.seal("secret").expect("seal again");
        assert_ne!(wrapped, other_wrapped);
        assert_ne!(ciphertext, other_ciphertext);
        assert_eq!(vault.open(&wrapped, &ciphertext).expect("open"), "secret");
        let new_key = key(2);
        let rewrapped = vault.rewrap(&wrapped, &new_key).expect("rewrap");
        assert_ne!(wrapped, rewrapped);
        let new_vault = Vault::new(&new_key).expect("new vault");
        assert_eq!(
            new_vault
                .open(&rewrapped, &ciphertext)
                .expect("open unchanged ciphertext"),
            "secret"
        );
    }
    #[test]
    fn rotation_reads_old_rows_and_env_previous_key() {
        let _guard = VAULT_ENV_LOCK.lock().expect("vault env test lock");
        let vault = Vault::new(&key(3)).expect("vault");
        let (wrapped, ciphertext) = vault.seal("secret").expect("seal");
        vault.rotate(&key(4)).expect("rotate");
        assert_eq!(
            vault
                .open(&wrapped, &ciphertext)
                .expect("old row remains readable"),
            "secret"
        );
        let encoded = STANDARD.encode(key(3));
        let current = STANDARD.encode(key(4));
        let old = env::var(MASTER_KEY_ENV).ok();
        let old_previous = env::var(PREVIOUS_MASTER_KEY_ENV).ok();
        unsafe {
            env::set_var(MASTER_KEY_ENV, &current);
            env::set_var(PREVIOUS_MASTER_KEY_ENV, &encoded);
        }
        assert_eq!(
            Vault::new_from_env()
                .open(&wrapped, &ciphertext)
                .expect("previous key opens row"),
            "secret"
        );
        unsafe {
            if let Some(v) = old {
                env::set_var(MASTER_KEY_ENV, v)
            } else {
                env::remove_var(MASTER_KEY_ENV)
            }
            if let Some(v) = old_previous {
                env::set_var(PREVIOUS_MASTER_KEY_ENV, v)
            } else {
                env::remove_var(PREVIOUS_MASTER_KEY_ENV)
            }
        }
    }
    #[test]
    fn disabled_and_tampered_handling() {
        let disabled = Vault::new_disabled();
        assert!(!disabled.enabled());
        assert!(matches!(disabled.seal("x"), Err(VaultError::Disabled)));
        assert_eq!(
            disabled.open("", "plain").expect("plaintext pass through"),
            "plain"
        );
        let vault = Vault::new(&key(8)).expect("vault");
        let (wrapped, ciphertext) = vault.seal("secret").expect("seal");
        let mut bytes = STANDARD.decode(&ciphertext).expect("decode");
        let index = bytes.len() - 1;
        bytes[index] ^= 1;
        let tampered = STANDARD.encode(bytes);
        assert!(matches!(
            vault.open(&wrapped, &tampered),
            Err(VaultError::Tampered)
        ));
        let stranger = Vault::new(&key(9)).expect("stranger");
        assert!(matches!(
            stranger.open(&wrapped, &ciphertext),
            Err(VaultError::Tampered)
        ));
    }
    #[test]
    fn master_key_decoder_checks_base64_and_exact_length() {
        assert!(decode_master_key("").is_err());
        assert!(decode_master_key("bad base64!").is_err());
        assert!(decode_master_key(&STANDARD.encode([1_u8; 8])).is_err());
        assert_eq!(
            decode_master_key(&STANDARD.encode(key(1))).expect("valid key"),
            key(1)
        );
    }
}
