use aes::Aes128;
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD},
};
use cbc::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha1::Sha1;

const PREFIX: &str = "cursor-safe-storage:v1:";
const SESSION_REFRESH_PREFIX: &str = "session_rt_";
const REFRESH_LEAD: i64 = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DpopJwk {
    pub kty: String,
    pub crv: String,
    pub x: String,
    pub y: String,
    pub d: String,
}

pub(super) fn is_encrypted_secret(value: &str) -> bool {
    value.starts_with(PREFIX)
}

#[cfg_attr(not(test), expect(dead_code, reason = "Go cursorsession.go:66 derives Cursor safe-storage keys"))]
fn storage_key(password: &str) -> [u8; 16] {
    let mut key = [0u8; 16];
    let mut mac = Hmac::<Sha1>::new_from_slice(password.as_bytes()).expect("HMAC key");
    let mut block = b"saltysalt".to_vec();
    block.extend_from_slice(&1u32.to_be_bytes());
    mac.update(&block);
    let mut u = mac.finalize().into_bytes();
    let mut out = u;
    for _ in 1..1003 {
        let mut mac = Hmac::<Sha1>::new_from_slice(password.as_bytes()).expect("HMAC key");
        mac.update(&u);
        u = mac.finalize().into_bytes();
        for (left, right) in out.iter_mut().zip(u.iter()) {
            *left ^= right;
        }
    }
    key.copy_from_slice(&out[..16]);
    key
}

#[cfg_attr(not(test), expect(dead_code, reason = "Go oauth special.go:172 decrypts imported Cursor tokens"))]
pub(super) fn decrypt_safe_storage(wrapped: &str, password: &str) -> Result<String, String> {
    if !is_encrypted_secret(wrapped) {
        return Err("cursor secret is not a cursor-safe-storage value".into());
    }
    let blob = STANDARD
        .decode(&wrapped[PREFIX.len()..])
        .map_err(|error| error.to_string())?;
    decrypt_electron_safe_storage(&blob, password)
}

#[cfg_attr(not(test), expect(dead_code, reason = "Go oauth special.go:178 decrypts imported Electron Cursor tokens"))]
pub(super) fn decrypt_electron_safe_storage(blob: &[u8], password: &str) -> Result<String, String> {
    type Decryptor = cbc::Decryptor<Aes128>;
    if blob.len() < 16 || !(blob.starts_with(b"v10") || blob.starts_with(b"v11")) {
        return Err("cursor safe-storage value is not an Electron secret".into());
    }
    let body = &blob[3..];
    if body.is_empty() || !body.len().is_multiple_of(16) {
        return Err("cursor safe-storage value is not a valid CBC payload".into());
    }
    let key = storage_key(password);
    let plaintext = Decryptor::new((&key).into(), &[0x20; 16].into())
        .decrypt_padded_vec_mut::<Pkcs7>(body)
        .map_err(|_| "cursor safe-storage padding is invalid".to_owned())?;
    String::from_utf8(plaintext).map_err(|error| error.to_string())
}

pub(super) fn dpop_jwk_from_material(value: &Value) -> Option<DpopJwk> {
    if let Some(raw) = value.as_str() {
        return dpop_jwk_from_material(&serde_json::from_str(raw).ok()?);
    }
    let object = value.as_object()?;
    let wrapped = object.get("kind").and_then(Value::as_str) == Some("webcrypto-p256");
    let source = if wrapped {
        object.get("publicJwk")?.as_object()?
    } else {
        object
    };
    let jwk = DpopJwk {
        kty: source.get("kty")?.as_str()?.to_owned(),
        crv: source.get("crv")?.as_str()?.to_owned(),
        x: source.get("x")?.as_str()?.to_owned(),
        y: source.get("y")?.as_str()?.to_owned(),
        d: if wrapped {
            object.get("privateKeyD")?.as_str()?.to_owned()
        } else {
            source.get("d")?.as_str()?.to_owned()
        },
    };
    // Shape only (Go `IsDPoPJWK`): key material that does not decode fails at signing time.
    (jwk.kty == "EC"
        && jwk.crv == "P-256"
        && !jwk.x.is_empty()
        && !jwk.y.is_empty()
        && !jwk.d.is_empty())
    .then_some(jwk)
}

pub(super) fn access_token_expires_at(token: &str) -> Option<i64> {
    let mut parts = token.split('.');
    let _header = parts.next()?;
    let payload = parts.next()?;
    let _signature = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| URL_SAFE.decode(payload))
        .ok()?;
    let expiry = serde_json::from_slice::<Value>(&bytes)
        .ok()?
        .get("exp")?
        .as_i64()?;
    (expiry != 0).then_some(expiry)
}

pub(super) fn needs_refresh(
    access_token: &str,
    refresh_token: &str,
    has_valid_jwk: bool,
    now: i64,
) -> bool {
    refresh_token.starts_with(SESSION_REFRESH_PREFIX)
        && has_valid_jwk
        && access_token_expires_at(access_token)
            .is_some_and(|expiry| expiry <= now.saturating_add(REFRESH_LEAD))
}

pub(super) fn trailer_error(payload: &[u8]) -> Option<(String, bool)> {
    // A gzip-wrapped document decodes like a plain one; an undecodable one is not a trailer error.
    let unzipped;
    let payload = if payload.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(payload), &mut out).ok()?;
        unzipped = out;
        unzipped.as_slice()
    } else {
        payload
    };
    let value: Value = serde_json::from_slice(payload).ok()?;
    let error = value.get("error")?;
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let code = error
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let detail = error
        .pointer("/details/0/debug/details/detail")
        .and_then(Value::as_str)
        .or_else(|| {
            error
                .pointer("/details/0/debug/details/title")
                .and_then(Value::as_str)
        })
        .unwrap_or_default();
    let debug_code = error
        .pointer("/details/0/debug/error")
        .and_then(Value::as_str)
        .unwrap_or(code);
    let mut parts = Vec::new();
    if !debug_code.is_empty() && debug_code != "Error" {
        parts.push(debug_code);
    }
    if !detail.is_empty() && detail != "Error" {
        parts.push(detail);
    }
    if message.is_empty()
        && error
            .get("details")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
    {
        return None;
    }
    let result = if parts.is_empty() {
        if message.is_empty() || message == "Error" {
            code.to_owned()
        } else {
            message.to_owned()
        }
    } else {
        parts.join(": ")
    };
    (!result.is_empty()).then(|| {
        (
            result,
            debug_code == "ERROR_NOT_LOGGED_IN" || code == "unauthenticated",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use cbc::cipher::BlockEncryptMut;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Fixture {
        #[serde(rename = "safeStorage")]
        safe_storage: SafeStorage,
    }
    #[derive(Deserialize)]
    struct SafeStorage {
        plaintext: String,
        password: String,
        wrapped: String,
    }
    fn fixture() -> Fixture {
        serde_json::from_str(include_str!("fixtures.json")).expect("fixture JSON")
    }

    // go: internal/proxy/executor/cursor_session_test.go::TestCursorSessionNeedsRefresh
    #[test]
    fn cursor_refresh_gate_requires_window_prefix_and_valid_jwk() {
        let token = format!("header.{}.sig", URL_SAFE_NO_PAD.encode(br#"{"exp":1700000000}"#));
        assert!(needs_refresh(&token, "session_rt_key", true, 1_699_999_950));
        assert!(!needs_refresh(&token, "other", true, 1_699_999_950));
        assert!(!needs_refresh(&token, "session_rt_key", false, 1_699_999_950));
        assert!(!needs_refresh(&token, "session_rt_key", true, 1_699_996_000));
        assert!(!needs_refresh("opaque-token", "session_rt_key", true, 1_699_999_950), "an opaque token has no expiry to read");
        assert_eq!(access_token_expires_at(&token), Some(1_700_000_000));
        assert_eq!(access_token_expires_at("opaque-token"), None);
    }

    // go: internal/proxy/executor/cursor_session_test.go::TestCursorConnectTrailerError
    #[test]
    fn cursor_trailer_errors_decode_status_and_auth_guidance() {
        // The upstream-generated auth trailer: the fixture frame re-flagged as a trailer.
        let fixture: Value = serde_json::from_str(include_str!("fixtures.json")).expect("fixture JSON");
        let mut trailer = STANDARD.decode(fixture["trailerAuth"].as_str().expect("trailerAuth")).expect("base64");
        trailer[0] = 0x02;
        let (frames, rest) = super::super::protobuf::decode_frames(&trailer);
        assert!(rest.is_empty() && frames.len() == 1 && frames[0].flags & 0x02 != 0, "trailer fixture did not decode to a trailer frame");
        let (message, auth) = trailer_error(&frames[0].payload).expect("an auth trailer");
        assert!(auth);
        assert!(message.contains("ERROR_NOT_LOGGED_IN") && message.contains("try logging out and back in"), "{message}");
        // A gzip-wrapped trailer still decodes, both flagged in the frame and as a bare payload.
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut gz, &frames[0].payload).unwrap();
        let zipped = gz.finish().unwrap();
        let mut framed = vec![0x02 | 0x01];
        framed.extend_from_slice(&(zipped.len() as u32).to_be_bytes());
        framed.extend_from_slice(&zipped);
        let (gz_frames, _) = super::super::protobuf::decode_frames(&framed);
        assert_eq!(gz_frames.len(), 1);
        assert_eq!(trailer_error(&gz_frames[0].payload), Some((message.clone(), true)));
        assert_eq!(trailer_error(&zipped), Some((message, true)));
        assert_eq!(trailer_error(b"plain protobuf bytes"), None);
        assert_eq!(trailer_error(br#"{"not":"an error"}"#), None);
        assert_eq!(trailer_error(b"not json"), None);
        assert_eq!(trailer_error(br#"{"error":{"message":"Error"}}"#), None);
        assert_eq!(trailer_error(br#"{"error":{"code":"unauthenticated","message":"Unauthorized"}}"#), Some(("unauthenticated".into(), true)));
        let body = br#"{"error":{"code":"unauthenticated","message":"Error","details":[{"debug":{"error":"ERROR_NOT_LOGGED_IN","details":{"title":"Authentication error","detail":"Log in again"}}}]}}"#;
        assert_eq!(trailer_error(body), Some(("ERROR_NOT_LOGGED_IN: Log in again".into(), true)));
    }

    // go: internal/proxy/executor/cursor_session_test.go::TestCursorSafeStorageRoundTrip
    #[test]
    fn safe_storage_round_trip_matches_cursor_fixture() {
        let fixture = fixture();
        assert_eq!(
            decrypt_safe_storage(
                &fixture.safe_storage.wrapped,
                &fixture.safe_storage.password
            )
            .as_deref(),
            Ok(fixture.safe_storage.plaintext.as_str())
        );
        // Round trip through a fresh encryption (Go `EncryptSafeStorage`: v10 + AES-128-CBC, 0x20 IV).
        let key = storage_key("keychain-secret");
        let sealed = cbc::Encryptor::<Aes128>::new((&key).into(), &[0x20; 16].into())
            .encrypt_padded_vec_mut::<Pkcs7>(b"cursor-jwt-token");
        let mut blob = b"v10".to_vec();
        blob.extend_from_slice(&sealed);
        let wrapped = format!("{PREFIX}{}", STANDARD.encode(blob));
        assert!(is_encrypted_secret(&wrapped), "wrapped value lost its prefix");
        assert_eq!(decrypt_safe_storage(&wrapped, "keychain-secret").as_deref(), Ok("cursor-jwt-token"));
        assert!(decrypt_safe_storage(&wrapped, "wrong-password").is_err());
        assert!(decrypt_safe_storage(&fixture.safe_storage.wrapped, "wrong-password").is_err());
        assert!(decrypt_safe_storage("not-a-secret", "pw").is_err());
    }

    #[test]
    // go: internal/proxy/executor/cursor_session_test.go::TestCursorSessionNeedsRefresh
    fn expiry_and_refresh_window_match_jwt_claim() {
        let token = format!(
            "header.{}.sig",
            URL_SAFE_NO_PAD.encode(br#"{"exp":1700000000}"#)
        );
        assert!(needs_refresh(&token, "session_rt_key", true, 1_699_999_950));
        assert!(!needs_refresh(&token, "other", true, 1_699_999_950));
        assert_eq!(access_token_expires_at(&token), Some(1_700_000_000));
    }

    // go: internal/proxy/executor/cursor_session_test.go::TestCursorDpopJWKFromMaterial
    #[test]
    fn dpop_material_accepts_webcrypto_and_json_material() {
        let coordinate = URL_SAFE_NO_PAD.encode([1u8; 32]);
        let material = serde_json::json!({
            "kind": "webcrypto-p256",
            "publicJwk": {"kty":"EC", "crv":"P-256", "x":coordinate, "y":coordinate},
            "privateKeyD": coordinate
        });
        assert_eq!(
            dpop_jwk_from_material(&material),
            Some(DpopJwk {
                kty: "EC".into(),
                crv: "P-256".into(),
                x: coordinate.clone(),
                y: coordinate.clone(),
                d: coordinate
            })
        );
        assert!(
            dpop_jwk_from_material(&serde_json::json!({"kty":"EC","crv":"P-256","x":"x"}))
                .is_none()
        );
        // The bare JWK, and the same JWK stored as a JSON string.
        let jwk = serde_json::json!({"kty":"EC","crv":"P-256","x":"a","y":"b","d":"c"});
        let want = Some(DpopJwk { kty: "EC".into(), crv: "P-256".into(), x: "a".into(), y: "b".into(), d: "c".into() });
        assert_eq!(dpop_jwk_from_material(&jwk), want);
        assert_eq!(dpop_jwk_from_material(&Value::String(jwk.to_string())), want);
        assert!(dpop_jwk_from_material(&Value::Null).is_none(), "null must not parse");
    }

    #[test]
    fn jwt_expiry_format_and_trailer_invalid_input_match_cursor_rules() {
        assert_eq!(access_token_expires_at("header.eyJleHAiOjB9.sig"), None);
        assert_eq!(trailer_error(b"not json"), None);
        assert_eq!(trailer_error(br#"{"error":{"message":"Error"}}"#), None);
        assert_eq!(
            trailer_error(br#"{"error":{"code":"unauthenticated","message":"Unauthorized"}}"#),
            Some(("unauthenticated".into(), true))
        );
    }

    #[test]
    fn trailer_error_includes_auth_detail() {
        let body = br#"{"error":{"code":"unauthenticated","message":"Error","details":[{"debug":{"error":"ERROR_NOT_LOGGED_IN","details":{"title":"Authentication error","detail":"Log in again"}}}]}}"#;
        assert_eq!(
            trailer_error(body),
            Some(("ERROR_NOT_LOGGED_IN: Log in again".into(), true))
        );
    }
}
