use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use base64::Engine;
use busbar_api::ApiState;
use rsa::{
    Oaep, Pkcs1v15Encrypt, RsaPrivateKey, RsaPublicKey,
    pkcs1::{DecodeRsaPrivateKey, EncodeRsaPrivateKey, EncodeRsaPublicKey, LineEnding},
    rand_core::OsRng,
};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use std::collections::HashMap;
use uuid::Uuid;

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error":message}))).into_response()
}

pub(super) async fn authorize(Query(query): Query<HashMap<String, String>>) -> Response {
    let port = query
        .get("port")
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|port| *port > 0)
        .unwrap_or(58443);
    let mut rng = OsRng;
    let private = match RsaPrivateKey::new(&mut rng, 2048) {
        Ok(key) => key,
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "generate RSA keypair failed",
            );
        }
    };
    let public = RsaPublicKey::from(&private);
    let private_key = match private.to_pkcs1_pem(LineEnding::LF) {
        Ok(pem) => base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pem.as_bytes()),
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "generate RSA keypair failed",
            );
        }
    };
    let public_key = match public.to_pkcs1_der() {
        Ok(der) => base64::engine::general_purpose::URL_SAFE.encode(der.as_bytes()),
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "generate RSA keypair failed",
            );
        }
    };
    let system_id = Uuid::new_v4().to_string();
    let mut url = match url::Url::parse("https://zed.dev/native_app_signin") {
        Ok(url) => url,
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "invalid Zed authorize URL",
            );
        }
    };
    url.query_pairs_mut()
        .append_pair("native_app_port", &port.to_string())
        .append_pair("native_app_public_key", &public_key)
        .append_pair("system_id", &system_id);
    Json(json!({"url":url.as_str(),"authUrl":url.as_str(),"codeVerifier":format!("zed-rsa-pkcs1:{private_key}"),"systemId":system_id,"nativeAppPort":port,"flowType":"rsa_key_exchange","provider":"zed"})).into_response()
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
pub(super) struct Exchange {
    pub code: String,
    pub code_verifier: String,
    pub system_id: String,
    pub name: String,
}

/// Go `zedOrgID`: the default organization, else the personal one, else the first listed.
fn organization_id(user: &Value) -> String {
    for key in ["default_organization_id", "defaultOrganizationId"] {
        if let Some(id) = user.get(key).and_then(Value::as_str).filter(|id| !id.is_empty()) {
            return id.to_owned();
        }
    }
    let mut pick = String::new();
    for organization in user
        .get("organizations")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(id) = organization
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        if pick.is_empty() {
            pick = id.to_owned();
        }
        if organization.get("is_personal").and_then(Value::as_bool) == Some(true) {
            return id.to_owned();
        }
    }
    pick
}

pub(super) async fn exchange(State(state): State<ApiState>, body: axum::body::Bytes) -> Response {
    let request: Exchange =
        serde_json::from_slice(&body[..body.len().min(1 << 20)]).unwrap_or_default();
    let (user_id, encrypted) = match parse_callback(&request.code) {
        Ok(value) => value,
        Err(message) => return error(StatusCode::BAD_REQUEST, &message),
    };
    let token = match decrypt_token(&encrypted, &request.code_verifier) {
        Ok(token) => token,
        Err(message) => return error(StatusCode::BAD_REQUEST, &message),
    };

    // Best-effort userinfo and organization: a failure leaves the identity blank, not the login.
    let (mut email, mut account_name, mut organization) =
        (String::new(), String::new(), String::new());
    let mut me = state
        .http
        .get(crate::endpoint::endpoint("https://cloud.zed.dev/client/users/me").as_ref())
        .timeout(std::time::Duration::from_secs(10))
        .header("Accept", "application/json")
        .header("Authorization", format!("{user_id} {token}"));
    if !request.system_id.is_empty() {
        me = me.header("x-zed-system-id", &request.system_id);
    }
    if let Ok(response) = me.send().await
        && response.status() == StatusCode::OK
        && let Ok(bytes) = response.bytes().await
        && let Ok(user) = serde_json::from_slice::<Value>(&bytes[..bytes.len().min(1 << 20)])
    {
        let text = |key: &str| user.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
        email = text("email");
        account_name = text("name");
        if account_name.is_empty() {
            account_name = text("display_name");
        }
        organization = organization_id(&user);
    }

    let name = super::pkce_core::connection_display_name("zed", &request.name, &email, &account_name);
    let id = format!("zed-{}", super::pkce_core::short_hash(&token));
    let mut specific = Map::from_iter([
        ("authMethod".into(), json!("oauth")),
        ("userId".into(), json!(user_id)),
    ]);
    if !request.system_id.is_empty() {
        specific.insert("systemId".into(), json!(request.system_id));
    }
    if !organization.is_empty() {
        specific.insert("organizationId".into(), json!(organization));
    }
    let mut data = Map::from_iter([
        ("apiKey".into(), json!(token)),
        ("accessToken".into(), json!(token)),
    ]);
    if !email.is_empty() {
        data.insert("email".into(), json!(email));
    }
    data.insert("providerSpecificData".into(), Value::Object(specific));
    if let Err(message) =
        super::pkce_core::upsert_exchange_connection(&state, &id, "zed", &name, &mut data, false)
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":format!("failed to save connection: {message}")})),
        )
            .into_response();
    }
    Json(json!({"status":"authorized","id":id,"connectionId":id,"provider":"zed","name":name,"email":email,"userId":user_id,"organizationId":organization})).into_response()
}

fn parse_callback(raw: &str) -> Result<(String, String), String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err("missing Zed callback URL".into());
    }
    let fields: Map<String, Value> = if text.starts_with('{') {
        serde_json::from_str(text).map_err(|_| "invalid Zed callback JSON".to_owned())?
    } else {
        let query = text.split_once('?').map_or(text, |(_, query)| query);
        url::form_urlencoded::parse(query.as_bytes())
            .map(|(key, value)| (key.into_owned(), Value::String(value.into_owned())))
            .collect()
    };
    let user = fields
        .get("user_id")
        .or_else(|| fields.get("userId"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let token = fields
        .get("access_token")
        .or_else(|| fields.get("accessToken"))
        .or_else(|| fields.get("token"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if user.is_empty() || token.is_empty() {
        return Err("Zed callback must include user_id and access_token".into());
    }
    Ok((user.to_owned(), token.to_owned()))
}

fn decode_url64(value: &str) -> Result<Vec<u8>, String> {
    base64::engine::general_purpose::URL_SAFE
        .decode(value)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(value))
        .map_err(|_| "invalid base64url data".to_owned())
}

fn decrypt_token(encrypted: &str, verifier: &str) -> Result<String, String> {
    let encoded = verifier
        .strip_prefix("zed-rsa-pkcs1:")
        .ok_or("missing Zed private key verifier; restart the login flow")?;
    let pem = decode_url64(encoded)?;
    let pem = std::str::from_utf8(&pem).map_err(|_| "invalid Zed private key")?;
    let key = RsaPrivateKey::from_pkcs1_pem(pem).map_err(|_| "invalid Zed private key")?;
    let ciphertext = decode_url64(encrypted)?;
    let invalid = || "failed to decrypt Zed access token".to_owned();
    if let Ok(plain) = key.decrypt(Oaep::new::<Sha256>(), &ciphertext) {
        return String::from_utf8(plain).map_err(|_| invalid());
    }
    // PKCS#1 v1.5 unpadding carries no integrity check: with the wrong key implicit rejection
    // yields random bytes, so the fallback also has to look like a token.
    let plain = key
        .decrypt(Pkcs1v15Encrypt, &ciphertext)
        .map_err(|_| invalid())?;
    let token = String::from_utf8(plain).map_err(|_| invalid())?;
    if plausible_token(&token) {
        Ok(token)
    } else {
        Err(invalid())
    }
}

fn plausible_token(token: &str) -> bool {
    token.len() >= 16
        && token
            .bytes()
            .all(|byte| (0x20..=0x7e).contains(&byte) || matches!(byte, b'\r' | b'\n' | b'\t'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plausible_zed_token_matches_go_guard() {
        assert!(!plausible_token(""));
        assert!(!plausible_token("k7#Q"));
        assert!(!plausible_token("fifteen-chars!!"));
        assert!(!plausible_token("sixteen chars éé"));
        assert!(!plausible_token("abc\0defghijklmnop"));
        assert!(plausible_token("zed-access-token-0123456789abcdef\n"));
    }

    #[test]
    fn decrypt_zed_token_round_trip() {
        let mut rng = OsRng;
        let private = RsaPrivateKey::new(&mut rng, 2048).unwrap();
        let public = RsaPublicKey::from(&private);
        let message = b"zed-access-token-0123456789abcdef";
        let encrypted = public
            .encrypt(&mut rng, Oaep::new::<Sha256>(), message)
            .unwrap();
        let encoded_cipher = base64::engine::general_purpose::URL_SAFE.encode(encrypted);
        let pem = private.to_pkcs1_pem(LineEnding::LF).unwrap();
        let verifier = format!(
            "zed-rsa-pkcs1:{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pem.as_bytes())
        );
        assert_eq!(
            decrypt_token(&encoded_cipher, &verifier).unwrap(),
            String::from_utf8(message.to_vec()).unwrap()
        );
    }

    #[test]
    fn decrypt_zed_token_pkcs1v15_round_trip() {
        let mut rng = OsRng;
        let private = RsaPrivateKey::new(&mut rng, 2048).unwrap();
        let public = RsaPublicKey::from(&private);
        let encrypted = public
            .encrypt(&mut rng, Pkcs1v15Encrypt, b"plain-token-1234567")
            .unwrap();
        let encoded = base64::engine::general_purpose::URL_SAFE.encode(encrypted);
        let pem = private.to_pkcs1_pem(LineEnding::LF).unwrap();
        let verifier = format!(
            "zed-rsa-pkcs1:{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pem.as_bytes())
        );
        assert_eq!(
            decrypt_token(&encoded, &verifier).unwrap(),
            "plain-token-1234567"
        );
    }

    // go: internal/handlers/oauth/custom_test.go::TestZedRoundTrip
    #[test]
    fn oaep_short_token_is_not_subject_to_the_plausibility_guard() {
        let mut rng = OsRng;
        let private = RsaPrivateKey::new(&mut rng, 2048).unwrap();
        let encrypted = RsaPublicKey::from(&private)
            .encrypt(&mut rng, Oaep::new::<Sha256>(), b"plain-token-123")
            .unwrap();
        let pem = private.to_pkcs1_pem(LineEnding::LF).unwrap();
        let verifier = format!(
            "zed-rsa-pkcs1:{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pem.as_bytes())
        );
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(encrypted);
        assert_eq!(
            decrypt_token(&encoded, &verifier).unwrap(),
            "plain-token-123"
        );
    }
}
