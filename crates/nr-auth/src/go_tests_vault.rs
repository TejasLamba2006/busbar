use crate::vault::{KEY_SIZE, VAULT_ENV_LOCK, Vault, VaultError, decode_master_key};
use base64::{Engine as _, engine::general_purpose::STANDARD};

fn test_key(byte: u8) -> Vec<u8> {
    vec![byte; KEY_SIZE]
}
fn test_vault() -> Vault {
    Vault::new(&test_key(1)).expect("valid test key")
}

// go: internal/vault/vault_test.go::TestNewRejectsWrongKeySize
#[test]
fn new_rejects_wrong_key_sizes() {
    for size in [0, 16, 31, 33, 64] {
        assert!(Vault::new(&vec![0; size]).is_err());
    }
}

// go: internal/vault/vault_test.go::TestSealOpenRoundTrip
#[test]
fn seal_open_round_trip() {
    let vault = test_vault();
    let secret = "sk-live-super-secret-value";
    let (wrapped, ciphertext) = vault.seal(secret).expect("seal");
    assert!(!wrapped.is_empty());
    assert!(!ciphertext.is_empty());
    assert!(!ciphertext.contains(secret));
    assert_eq!(vault.open(&wrapped, &ciphertext).expect("open"), secret);
}

// go: internal/vault/vault_test.go::TestSealIsNonDeterministic
#[test]
fn seal_is_non_deterministic() {
    let vault = test_vault();
    let (wrapped_a, ciphertext_a) = vault.seal("same-input").expect("seal first");
    let (wrapped_b, ciphertext_b) = vault.seal("same-input").expect("seal second");
    assert_ne!(ciphertext_a, ciphertext_b);
    assert_ne!(wrapped_a, wrapped_b);
    assert_eq!(
        vault.open(&wrapped_a, &ciphertext_a).expect("open first"),
        "same-input"
    );
    assert_eq!(
        vault.open(&wrapped_b, &ciphertext_b).expect("open second"),
        "same-input"
    );
}

// go: internal/vault/vault_test.go::TestOpenRejectsTamperedCiphertext
#[test]
fn open_rejects_tampered_ciphertext() {
    let vault = test_vault();
    let (wrapped, ciphertext) = vault.seal("secret").expect("seal");
    let mut raw = STANDARD.decode(ciphertext).expect("decode ciphertext");
    *raw.last_mut().expect("GCM authentication tag") ^= 0xff;
    assert!(matches!(
        vault.open(&wrapped, &STANDARD.encode(raw)),
        Err(VaultError::Tampered)
    ));
}

// go: internal/vault/vault_test.go::TestOpenRejectsForeignMasterKey
#[test]
fn open_rejects_foreign_master_key() {
    let owner = test_vault();
    let stranger = Vault::new(&test_key(9)).expect("stranger key");
    let (wrapped, ciphertext) = owner.seal("secret").expect("seal");
    assert!(matches!(
        stranger.open(&wrapped, &ciphertext),
        Err(VaultError::Tampered)
    ));
}

// go: internal/vault/vault_test.go::TestOpenPassesThroughWhenNotSealed
#[test]
fn open_passes_through_plaintext() {
    assert_eq!(
        test_vault()
            .open("", "sk-stored-in-the-clear")
            .expect("plaintext"),
        "sk-stored-in-the-clear"
    );
}

// go: internal/vault/vault_test.go::TestDisabledVault
#[test]
fn disabled_vault_still_reads_plaintext() {
    let vault = Vault::new_disabled();
    assert!(!vault.enabled());
    assert!(matches!(vault.seal("secret"), Err(VaultError::Disabled)));
    assert_eq!(vault.open("", "plain").expect("plaintext"), "plain");
    assert!(matches!(
        vault.rotate(&test_key(2)),
        Err(VaultError::Disabled)
    ));
}

// go: internal/vault/vault_test.go::TestRotateKeepsOldCiphertextReadable
#[test]
fn rotate_keeps_old_ciphertext_readable() {
    let vault = test_vault();
    let (wrapped, ciphertext) = vault.seal("secret").expect("seal");
    vault.rotate(&test_key(2)).expect("rotate");
    assert_eq!(
        vault.open(&wrapped, &ciphertext).expect("old row"),
        "secret"
    );
    let (new_wrapped, new_ciphertext) = vault.seal("second").expect("new seal");
    assert!(matches!(
        Vault::new(&test_key(1))
            .unwrap()
            .open(&new_wrapped, &new_ciphertext),
        Err(VaultError::Tampered)
    ));
}

// go: internal/vault/vault_test.go::TestRewrapOnlyTouchesTheDEK
#[test]
fn rewrap_only_touches_the_dek() {
    let vault = test_vault();
    let (wrapped, ciphertext) = vault.seal("secret").expect("seal");
    let new_key = test_key(7);
    let rewrapped = vault.rewrap(&wrapped, &new_key).expect("rewrap");
    assert_ne!(rewrapped, wrapped);
    assert_eq!(
        Vault::new(&new_key)
            .unwrap()
            .open(&rewrapped, &ciphertext)
            .expect("unchanged ciphertext"),
        "secret"
    );
    assert!(vault.rewrap(&rewrapped, b"short").is_err());
}

// go: internal/vault/vault_test.go::TestNewFromEnvUsesPreviousKeyForReads
#[test]
fn new_from_env_uses_previous_key_for_reads() {
    let _guard = VAULT_ENV_LOCK.lock().expect("environment lock");
    let old = test_key(3);
    let vault = Vault::new(&old).expect("old-key vault");
    let (wrapped, ciphertext) = vault.seal("secret").expect("seal");
    unsafe {
        std::env::set_var("ROUTER_MASTER_KEY", STANDARD.encode(test_key(4)));
        std::env::set_var("ROUTER_MASTER_KEY_PREVIOUS", STANDARD.encode(&old));
    }
    let opened = Vault::new_from_env().open(&wrapped, &ciphertext);
    unsafe {
        std::env::remove_var("ROUTER_MASTER_KEY");
        std::env::remove_var("ROUTER_MASTER_KEY_PREVIOUS");
    }
    assert_eq!(opened.expect("previous key opens row"), "secret");
}

// go: internal/vault/vault_test.go::TestOpenRejectsMalformedBase64
// go: internal/vault/vault_test.go::TestNewRejectsWrongKeySize
#[test]
fn open_rejects_malformed_base64() {
    let vault = test_vault();
    assert!(vault.open("!!!not base64!!!", "also not base64").is_err());
    assert!(vault.open("aGVsbG8=", "!!!not base64!!!").is_err());
    assert!(decode_master_key("").is_err());
    assert!(decode_master_key("bad base64!").is_err());
    assert!(decode_master_key(&STANDARD.encode([1_u8; 8])).is_err());
    assert_eq!(
        decode_master_key(&STANDARD.encode(test_key(1))).expect("valid key"),
        test_key(1)
    );
}

// go: internal/vault/vault_test.go::TestNewFromEnv
#[test]
fn new_from_env_enables_only_valid_master_keys() {
    let _guard = VAULT_ENV_LOCK.lock().expect("environment lock");
    for (master, expected) in [
        ("", false),
        ("   ", false),
        (&STANDARD.encode([1_u8; 8]), false),
        ("not base64!!", false),
        (&STANDARD.encode(test_key(2)), true),
    ] {
        unsafe {
            std::env::set_var("ROUTER_MASTER_KEY", master);
            std::env::remove_var("ROUTER_MASTER_KEY_PREVIOUS");
        }
        assert_eq!(Vault::new_from_env().enabled(), expected);
    }
    unsafe {
        std::env::remove_var("ROUTER_MASTER_KEY");
    }
}
