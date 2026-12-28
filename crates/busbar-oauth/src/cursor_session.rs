use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use busbar_auth::token_refresh::RefreshedToken;
use busbar_core::Error;
use serde_json::{Map, Value, json};
use std::time::Duration;

const MAX_BODY: usize = 1 << 20;
const SAFE_STORAGE_PREFIX: &str = "cursor-safe-storage:v1:";

/// True while a stored secret is still wrapped in Cursor's Electron safeStorage envelope.
pub(crate) fn is_encrypted_secret(value: &str) -> bool {
    value.starts_with(SAFE_STORAGE_PREFIX)
}

/// Unwrap a `cursor-safe-storage:v1:` value: base64 of `v10|v11` + AES-128-CBC (key from
/// PBKDF2-SHA1(password, "saltysalt", 1003), IV of 16 spaces, PKCS#7).
pub(crate) fn decrypt_safe_storage(wrapped: &str, password: &str) -> Result<String, String> {
    use aes::cipher::{BlockDecrypt, KeyInit, generic_array::GenericArray};
    let encoded = wrapped
        .strip_prefix(SAFE_STORAGE_PREFIX)
        .ok_or("cursor secret is not a cursor-safe-storage value")?;
    let blob = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| error.to_string())?;
    if blob.len() < 16 || !(blob.starts_with(b"v10") || blob.starts_with(b"v11")) {
        return Err("cursor safe-storage value is not an Electron secret".into());
    }
    let body = &blob[3..];
    if body.len() % 16 != 0 {
        return Err("cursor safe-storage value is not a valid CBC payload".into());
    }
    let mut key = [0u8; 16];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA1,
        std::num::NonZeroU32::new(1003).ok_or("bad iteration count")?,
        b"saltysalt",
        password.as_bytes(),
        &mut key,
    );
    let cipher = aes::Aes128::new(GenericArray::from_slice(&key));
    let mut previous = [0x20u8; 16];
    let mut plain = Vec::with_capacity(body.len());
    for block in body.as_chunks::<16>().0 {
        let mut current = GenericArray::clone_from_slice(block);
        cipher.decrypt_block(&mut current);
        plain.extend(current.iter().zip(previous).map(|(byte, iv)| byte ^ iv));
        previous.copy_from_slice(block);
    }
    let pad = usize::from(*plain.last().ok_or("cursor safe-storage padding is invalid")?);
    if pad == 0 || pad > 16 || pad > plain.len() {
        return Err("cursor safe-storage padding is invalid".into());
    }
    plain.truncate(plain.len() - pad);
    String::from_utf8(plain).map_err(|error| error.to_string())
}

pub(super) async fn refresh(
    http: &reqwest::Client,
    endpoint: &str,
    connection: &Map<String, Value>,
) -> Result<RefreshedToken, Error> {
    let refresh_token = string(connection, "refreshToken").unwrap_or_default();
    if !refresh_token.starts_with("session_rt_") {
        return Err(Error::BadRequest(
            "Cursor refresh token must use session_rt_ prefix".into(),
        ));
    }
    // Connections keep the key in providerSpecificData as a JSON string (Go `StringMap`); a bare
    // object at the top level is also read.
    let stored = connection
        .get("providerSpecificData")
        .and_then(Value::as_object)
        .and_then(|data| data.get("dpopJwk"))
        .or_else(|| connection.get("dpopJwk"));
    let material = match stored {
        Some(Value::String(raw)) => serde_json::from_str::<Map<String, Value>>(raw).ok(),
        Some(Value::Object(object)) => Some(object.clone()),
        _ => None,
    }
    .ok_or_else(|| Error::Unauthorized("cursor_dpop_key_missing".into()))?;
    let material = &material;
    let wrapped = material.get("kind").and_then(Value::as_str) == Some("webcrypto-p256");
    let jwk = if wrapped {
        material
            .get("publicJwk")
            .and_then(Value::as_object)
            .ok_or_else(|| Error::Unauthorized("cursor_dpop_key_missing".into()))?
    } else {
        material
    };
    let kty = string(jwk, "kty").unwrap_or_default();
    let crv = string(jwk, "crv").unwrap_or_default();
    let x = string(jwk, "x").unwrap_or_default();
    let y = string(jwk, "y").unwrap_or_default();
    let d = if wrapped {
        string(material, "privateKeyD").unwrap_or_default()
    } else {
        string(jwk, "d").unwrap_or_default()
    };
    if kty != "EC" || crv != "P-256" || x.is_empty() || y.is_empty() || d.is_empty() {
        return Err(Error::Unauthorized("cursor_dpop_key_missing".into()));
    }
    let now = Utc::now().timestamp();
    let proof = sign_proof(endpoint, x, y, d, now)?;
    let response = http
        .post(endpoint)
        .timeout(Duration::from_secs(30))
        .header("content-type", "application/json")
        .header("dpop", proof)
        .json(&json!({"grant_type":"refresh_token","refresh_token":refresh_token}))
        .send()
        .await
        .map_err(|error| Error::Transport(format!("cursor refresh: {error}")))?;
    let status = response.status();
    let mut bytes = Vec::new();
    let mut response = response;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| Error::Transport(format!("cursor refresh response: {error}")))?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_BODY {
            return Err(Error::Upstream {
                status: status.as_u16(),
                body: "Cursor OAuth response exceeds 1 MiB".into(),
            });
        }
        bytes.extend_from_slice(&chunk);
    }
    let wire: Value = serde_json::from_slice(&bytes)?;
    let access = wire
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !status.is_success() || access.is_empty() {
        return Err(Error::Upstream {
            status: status.as_u16(),
            body: wire
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("cursor_refresh_failed")
                .to_owned(),
        });
    }
    let rotated = wire
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(refresh_token);
    let expires_at = wire
        .get("expires_in")
        .and_then(Value::as_i64)
        .filter(|value| *value > 0)
        .map(|seconds| now.saturating_add(seconds))
        .or_else(|| token_exp(access))
        // Cursor's tokens are long-lived; no expiry would never be refreshed again, and a zero
        // one would re-select the row on every background tick.
        .or(Some(now.saturating_add(24 * 60 * 60)));
    Ok(RefreshedToken {
        access_token: access.to_owned(),
        refresh_token: Some(rotated.to_owned()),
        expires_at,
        extra: Map::new(),
    })
}

fn string<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}
fn token_exp(token: &str) -> Option<i64> {
    let payload = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload).ok()?;
    serde_json::from_slice::<Value>(&bytes)
        .ok()?
        .get("exp")?
        .as_i64()
}

pub(super) fn sign_proof(endpoint: &str, x: &str, y: &str, d: &str, iat: i64) -> Result<String, Error> {
    let key = URL_SAFE_NO_PAD
        .decode(d)
        .map_err(|error| Error::Unauthorized(format!("invalid cursor DPoP key: {error}")))?;
    if key.len() != 32 {
        return Err(Error::Unauthorized(
            "cursor DPoP private scalar must be 32 bytes".into(),
        ));
    }
    let x_bytes = URL_SAFE_NO_PAD
        .decode(x)
        .map_err(|error| Error::Unauthorized(format!("invalid cursor DPoP x: {error}")))?;
    let y_bytes = URL_SAFE_NO_PAD
        .decode(y)
        .map_err(|error| Error::Unauthorized(format!("invalid cursor DPoP y: {error}")))?;
    if x_bytes.len() != 32 || y_bytes.len() != 32 {
        return Err(Error::Unauthorized(
            "cursor DPoP coordinates must be 32 bytes".into(),
        ));
    }
    let url = url::Url::parse(endpoint)
        .map_err(|error| Error::BadRequest(format!("invalid Cursor token endpoint: {error}")))?;
    let header =
        json!({"typ":"dpop+jwt","alg":"ES256","jwk":{"kty":"EC","crv":"P-256","x":x,"y":y}});
    let htu = format!(
        "{}{}",
        url[..url::Position::BeforePath].trim_end_matches('/'),
        url.path()
    );
    let claims = json!({"jti":uuid::Uuid::new_v4().to_string(),"htm":"POST","htu":htu,"iat":iat});
    let head = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header)?);
    let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?);
    let input = format!("{head}.{body}");
    let mut public_key = Vec::with_capacity(65);
    public_key.push(0x04);
    public_key.extend_from_slice(&x_bytes);
    public_key.extend_from_slice(&y_bytes);
    let signature = openssl_es256_sign(&key, &public_key, input.as_bytes())?;
    Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature)))
}

fn openssl_es256_sign(
    private_scalar: &[u8],
    public_key: &[u8],
    signing_input: &[u8],
) -> Result<Vec<u8>, Error> {
    use ring::rand::SystemRandom;
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
    let key = EcdsaKeyPair::from_private_key_and_public_key(
        &ECDSA_P256_SHA256_FIXED_SIGNING,
        private_scalar,
        public_key,
        &SystemRandom::new(),
    )
    .map_err(|_| Error::Unauthorized("invalid Cursor DPoP private key".into()))?;
    key.sign(&SystemRandom::new(), signing_input)
        .map(|signature| signature.as_ref().to_vec())
        .map_err(|_| Error::Internal("Cursor DPoP signing failed".into()))
}
