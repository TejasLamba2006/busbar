use aes::Aes128;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cbc::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use md5::{Digest as _, Md5};
use rsa::{Pkcs1v15Encrypt, RsaPublicKey, pkcs8::DecodePublicKey, rand_core::OsRng};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const QODER_RSA_PUBLIC_KEY: &str = "-----BEGIN PUBLIC KEY-----\nMIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDA8iMH5c02LilrsERw9t6Pv5Nc\n4k6Pz1EaDicBMpdpxKduSZu5OANqUq8er4GM95omAGIOPOh+Nx0spthYA2BqGz+l\n6HRkPJ7S236FZz73In/KVuLnwI8JJ2CbuJap8kvheCCZpmAWpb/cPx/3Vr/J6I17\nXcW+ML9FoCI6AOvOzwIDAQAB\n-----END PUBLIC KEY-----";

type Aes128CbcEnc = cbc::Encryptor<Aes128>;

#[derive(Clone, Debug, Default)]
pub struct QoderCosyCreds {
    pub user_id: String,
    pub auth_token: String,
    pub name: String,
    pub email: String,
    pub machine_id: String,
}

pub fn is_qoder_pat(token: &str) -> bool {
    token.trim().starts_with("pt-")
}

fn md5_hex(data: &[u8]) -> String {
    format!("{:x}", Md5::digest(data))
}

pub(crate) fn cosy_sig_path(request_url: &str) -> String {
    let path = url::Url::parse(request_url)
        .map(|url| url.path().to_owned())
        .unwrap_or_else(|_| request_url.to_owned());
    path.strip_prefix("/algo").unwrap_or(&path).to_owned()
}

fn stable_machine_id(user_id: &str) -> String {
    super::qoder_queue::derive_machine_id(user_id)
}

pub(crate) fn credentials(req: &crate::ExecRequest) -> QoderCosyCreds {
    let mut creds = cosy_creds(&req.conn_data, &req.credential);
    if creds.auth_token.is_empty() {
        creds.auth_token = ["authToken", "accessToken"]
            .iter()
            .find_map(|name| pick(&req.conn_data, &[*name]).into_non_empty())
            .unwrap_or_default();
    }
    creds
}

fn pick(data: &Map<String, Value>, names: &[&str]) -> String {
    names
        .iter()
        .find_map(|name| data.get(*name).and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or_default()
        .to_owned()
}

trait NonEmpty: Sized {
    fn into_non_empty(self) -> Option<Self>;
}
impl NonEmpty for String {
    fn into_non_empty(self) -> Option<Self> {
        (!self.is_empty()).then_some(self)
    }
}

/// Go `qoderCosyCreds`: the signing identity comes off the connection's `providerSpecificData`;
/// the user id is not optional, so a missing one stays empty and signing fails loudly.
pub(crate) fn cosy_creds(psd: &Map<String, Value>, token: &str) -> QoderCosyCreds {
    QoderCosyCreds {
        user_id: pick(psd, &["userId", "user_id", "id"]),
        auth_token: token.to_owned(),
        name: pick(psd, &["name", "displayName"]),
        email: pick(psd, &["email"]),
        machine_id: pick(psd, &["machineId", "machine_id"]),
    }
}

/// Go `qoderApplyChatHeaders`: Accept matters because the endpoint only ever streams; identity
/// encoding matters because gzip makes the CDN re-validate the signature.
pub(crate) fn apply_chat_headers(
    headers: &mut HashMap<String, String>,
    qoder_key: &str,
    model_config: &Map<String, Value>,
) {
    for (name, value) in [
        ("Content-Type", "application/json"),
        ("Accept", "text/event-stream"),
        ("Cache-Control", "no-cache"),
        ("User-Agent", "qodercli/1.0.0"),
        ("X-Model-Key", qoder_key),
        (
            "X-Model-Source",
            super::qoder_request::source(model_config).as_str(),
        ),
        ("Accept-Encoding", "identity"),
    ] {
        headers.insert(name.to_owned(), value.to_owned());
    }
}

#[cfg(test)]
pub(crate) fn md5_of(data: &[u8]) -> String {
    md5_hex(data)
}

pub fn build_cosy_headers(
    body: &[u8],
    request_url: &str,
    creds: &QoderCosyCreds,
    signature_body: Option<&[u8]>,
) -> Result<HashMap<String, String>, String> {
    if creds.user_id.is_empty() {
        return Err(
            "qoder: COSY signing needs the account user id — re-authorize this connection".into(),
        );
    }
    if creds.auth_token.is_empty() {
        return Err("qoder: COSY signing needs an auth token".into());
    }
    let request_id = Uuid::new_v4().to_string();
    let aes_key_id = Uuid::new_v4().to_string();
    let aes_key = &aes_key_id[..16];
    let user_json = serde_json::to_vec(&serde_json::json!({
        "uid": creds.user_id,
        "security_oauth_token": creds.auth_token,
        "name": creds.name,
        "aid": "",
        "email": creds.email,
    }))
    .map_err(|e| e.to_string())?;
    let cipher = Aes128CbcEnc::new_from_slices(aes_key.as_bytes(), aes_key.as_bytes())
        .map_err(|e| e.to_string())?;
    let encrypted = cipher.encrypt_padded_vec_mut::<Pkcs7>(&user_json);
    let info = STANDARD.encode(encrypted);
    let public_key =
        RsaPublicKey::from_public_key_pem(QODER_RSA_PUBLIC_KEY).map_err(|e| e.to_string())?;
    let encrypted_key = public_key
        .encrypt(&mut OsRng, Pkcs1v15Encrypt, aes_key.as_bytes())
        .map_err(|e| e.to_string())?;
    let cosy_key = STANDARD.encode(encrypted_key);
    let payload_json = serde_json::to_vec(&serde_json::json!({
        "version": "v1",
        "requestId": request_id,
        "info": info,
        "cosyVersion": "1.0.0",
        "ideVersion": "",
    }))
    .map_err(|e| e.to_string())?;
    let payload = STANDARD.encode(payload_json);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .to_string();
    let sig_path = cosy_sig_path(request_url);
    let mut sig_input = Vec::with_capacity(
        payload.len() + cosy_key.len() + timestamp.len() + sig_path.len() + body.len() + 4,
    );
    for part in [
        payload.as_bytes(),
        cosy_key.as_bytes(),
        timestamp.as_bytes(),
    ] {
        sig_input.extend_from_slice(part);
        sig_input.push(b'\n');
    }
    sig_input.extend_from_slice(signature_body.unwrap_or(body));
    sig_input.push(b'\n');
    sig_input.extend_from_slice(sig_path.as_bytes());
    let signature = md5_hex(&sig_input);
    let machine_id = if creds.machine_id.is_empty() {
        stable_machine_id(&creds.user_id)
    } else {
        creds.machine_id.clone()
    };
    let mut headers = HashMap::new();
    for (key, value) in [
        (
            "Authorization",
            format!("Bearer COSY.{payload}.{signature}"),
        ),
        ("Cosy-Key", cosy_key),
        ("Cosy-User", creds.user_id.clone()),
        ("Cosy-Date", timestamp),
        ("Cosy-Version", "1.0.0".into()),
        ("Cosy-Machineid", machine_id.clone()),
        ("Cosy-Machinetoken", machine_id),
        ("Cosy-Machinetype", "5".into()),
        ("Cosy-Machineos", "x86_64_windows".into()),
        ("Cosy-Clienttype", "5".into()),
        ("Cosy-Clientip", "127.0.0.1".into()),
        ("Cosy-Bodyhash", md5_hex(body)),
        ("Cosy-Bodylength", body.len().to_string()),
        ("Cosy-Sigpath", sig_path),
        ("Cosy-Data-Policy", "disagree".into()),
        ("Cosy-Organization-Id", String::new()),
        ("Cosy-Organization-Tags", String::new()),
        ("Login-Version", "v2".into()),
        ("X-Request-Id", request_id),
    ] {
        headers.insert(key.into(), value);
    }
    Ok(headers)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_machine_identity_uses_go_derivation_vector() {
        let first = stable_machine_id("user-1");
        assert_eq!(first, stable_machine_id("user-1"));
        assert_eq!(first.len(), 36);
        assert_eq!(first.as_bytes()[14], b'5');
        assert_eq!(first.as_bytes()[19], b'a');
    }

    #[test]
    fn qoder_cosy_sig_path_matches_go_vectors() {
        for (url, expected) in [
            (
                "https://api3.qoder.sh/algo/api/v2/service/pro/sse/agent_chat_generation",
                "/api/v2/service/pro/sse/agent_chat_generation",
            ),
            (
                "https://api2.qoder.sh/algo/api/v2/model/list",
                "/api/v2/model/list",
            ),
            (
                "https://api3.qoder.sh/api/v2/model/list",
                "/api/v2/model/list",
            ),
        ] {
            assert_eq!(cosy_sig_path(url), expected);
        }
    }

    #[test]
    fn qoder_cosy_signature_and_payload_are_consistent() {
        let creds = QoderCosyCreds {
            user_id: "user-1".into(),
            auth_token: "jt-abc".into(),
            ..Default::default()
        };
        let body = br#"{"model":"qfmodel"}"#;
        let url = "https://api2.qoder.sh/algo/api/v2/model/list";
        let headers = build_cosy_headers(body, url, &creds, None).unwrap();
        assert_eq!(headers["Cosy-Sigpath"], "/api/v2/model/list");
        assert!(headers["Authorization"].starts_with("Bearer COSY."));
        assert_eq!(headers["Cosy-Bodyhash"], md5_hex(body));
        assert_eq!(headers["Cosy-Bodylength"], body.len().to_string());
        let authorization = headers["Authorization"].trim_start_matches("Bearer COSY.");
        let (payload, signature) = authorization.split_once('.').unwrap();
        let decoded = STANDARD.decode(payload).unwrap();
        let value: Value = serde_json::from_slice(&decoded).unwrap();
        assert_eq!(headers["X-Request-Id"], value["requestId"]);
        let expected = md5_hex(
            format!(
                "{}\n{}\n{}\n{}\n{}",
                payload,
                headers["Cosy-Key"],
                headers["Cosy-Date"],
                String::from_utf8_lossy(body),
                headers["Cosy-Sigpath"]
            )
            .as_bytes(),
        );
        assert_eq!(signature, expected);
    }

    #[test]
    fn qoder_cosy_signs_override_body_without_changing_integrity_headers() {
        let creds = QoderCosyCreds {
            user_id: "user-1".into(),
            auth_token: "jt-abc".into(),
            ..Default::default()
        };
        let body = b"binary multipart body";
        let signature_body = body.len().to_string();
        let headers = build_cosy_headers(
            body,
            "https://api2.qoder.sh/algo/api/v2/image/upload?request_id=abc",
            &creds,
            Some(signature_body.as_bytes()),
        )
        .unwrap();
        assert_eq!(headers["Cosy-Bodyhash"], md5_hex(body));
        assert_eq!(headers["Cosy-Bodylength"], body.len().to_string());
        let authorization = headers["Authorization"].trim_start_matches("Bearer COSY.");
        let (payload, signature) = authorization.split_once('.').unwrap();
        let expected = md5_hex(
            format!(
                "{}\n{}\n{}\n{}\n{}",
                payload,
                headers["Cosy-Key"],
                headers["Cosy-Date"],
                signature_body,
                headers["Cosy-Sigpath"]
            )
            .as_bytes(),
        );
        assert_eq!(signature, expected);
    }
}
