mod agent;
mod composer_thinking;
mod lane;
#[cfg(test)]
mod lane_go_test;
mod protobuf;
pub mod session;

use crate::{ExecMetrics, ExecRequest, ExecResponse, Executor};
use async_trait::async_trait;
use http::{HeaderMap, HeaderValue, header};
use busbar_core::{Error, Result};
use serde_json::Value;
use sha1::Digest as _;
use sha2::Sha256;
use std::sync::Arc;

pub(super) fn cursor_new_uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub(super) fn cursor_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

/// Refusal for a safe-storage-wrapped token (Go `cursorsession.ErrEncryptedToken`).
const ENCRYPTED_TOKEN_MESSAGE: &str = "cursor access token is still encrypted at rest (cursor-safe-storage); import the decrypted session";

pub struct CursorExecutor;

#[async_trait]
impl Executor for CursorExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        let metrics = Arc::new(ExecMetrics::default());
        let token = clean_token(&req.credential);
        if token.is_empty() {
            return Err(Error::Unauthorized("Cursor access token is missing".into()));
        }
        if session::is_encrypted_secret(&token) {
            return Err(Error::BadRequest(ENCRYPTED_TOKEN_MESSAGE.into()));
        }
        if req.auth_type == "oauth"
            && req
                .conn_data
                .get("refreshToken")
                .and_then(Value::as_str)
                .is_some_and(|value| value.starts_with("session_rt_"))
            && session::access_token_expires_at(&token)
                .is_some_and(|expiry| expiry <= now_ms() / 1000 + 60)
        {
            return Err(Error::Unauthorized("Cursor session expired".into()));
        }
        let target = cursor_url(&req)?;
        match lane::execute_lane(&req, &token, &target, metrics).await? {
            Some(response) => Ok(response),
            // A connection the lane cannot serve (no machine id) keeps the bearer stub path:
            // the OpenAI-shaped forward at the registry base URL.
            None => crate::OpenAiExecutor.execute(req).await,
        }
    }
}

fn cursor_url(req: &ExecRequest) -> Result<String> {
    let base = req
        .conn_data
        .get("baseUrl")
        .and_then(Value::as_str)
        .or_else(|| req.conn_data.get("base_url").and_then(Value::as_str))
        .unwrap_or("https://api2.cursor.sh")
        .trim_end_matches('/');
    if base.is_empty() {
        return Err(Error::bad_request("Cursor baseUrl must not be empty"));
    }
    let target = if base.ends_with("StreamUnifiedChatWithTools") {
        base.to_owned()
    } else {
        format!("{base}/aiserver.v1.ChatService/StreamUnifiedChatWithTools")
    };
    let parsed = url::Url::parse(&target)
        .map_err(|error| Error::bad_request(format!("invalid Cursor baseUrl: {error}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(Error::bad_request("Cursor baseUrl must use HTTP or HTTPS"));
    }
    Ok(parsed.to_string())
}

/// The connection's ghost-mode flag: on unless explicitly `false` (Go `cursorGhostMode`).
fn ghost_mode(conn_data: &serde_json::Map<String, Value>) -> bool {
    conn_data.get("ghostMode").and_then(Value::as_bool) != Some(false)
}

/// Client timezone header: the host `TZ` when set, UTC otherwise (Go `cursorTimezone`).
fn timezone(tz: Option<&str>) -> &str {
    tz.filter(|value| !value.is_empty()).unwrap_or("UTC")
}

pub(super) fn cursor_headers(req: &ExecRequest, token: &str) -> Result<HeaderMap> {
    let machine = req
        .conn_data
        .get("machineId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let tz = std::env::var("TZ").ok();
    let mut headers = build_headers(
        token,
        machine,
        ghost_mode(&req.conn_data),
        now_ms(),
        timezone(tz.as_deref()),
        &mut uuid,
    )?;
    for (name, value) in &req.upstream.headers {
        let name = http::header::HeaderName::try_from(name.as_str())
            .map_err(|error| Error::BadRequest(error.to_string()))?;
        let value =
            HeaderValue::from_str(value).map_err(|error| Error::BadRequest(error.to_string()))?;
        headers.insert(name, value);
    }
    Ok(headers)
}

/// Connect RPC headers of the Cursor lanes (Go `cursorBuildHeaders`). A token still wrapped in the
/// safe-storage envelope is refused rather than shipped as a bearer.
fn build_headers(
    access_token: &str,
    machine: &str,
    ghost: bool,
    now: i64,
    timezone: &str,
    uuid: &mut impl FnMut() -> String,
) -> Result<HeaderMap> {
    if session::is_encrypted_secret(access_token) {
        return Err(Error::BadRequest(ENCRYPTED_TOKEN_MESSAGE.into()));
    }
    let token = clean_token(access_token);
    let token = token.as_str();
    let machine = if machine.is_empty() {
        hash(token, "machineId")
    } else {
        machine.to_owned()
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, hv(&format!("Bearer {token}"))?);
    headers.insert("connect-accept-encoding", HeaderValue::from_static("gzip"));
    headers.insert("connect-protocol-version", HeaderValue::from_static("1"));
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/connect+proto"),
    );
    headers.insert(
        header::USER_AGENT,
        HeaderValue::from_static("connect-es/1.6.1"),
    );
    headers.insert("x-amzn-trace-id", hv(&format!("Root={}", uuid()))?);
    headers.insert("x-client-key", hv(&hash(token, ""))?);
    headers.insert("x-cursor-checksum", hv(&checksum(&machine, now))?);
    for (name, value) in [
        ("x-cursor-client-version", "3.12.17"),
        (
            "x-cursor-client-commit",
            "0fb762053c34788bb7760d5673f8a6d4c8589d50",
        ),
        ("x-cursor-client-type", "ide"),
        ("x-cursor-client-device-type", "desktop"),
        ("x-cursor-client-os", std::env::consts::OS),
        (
            "x-cursor-client-arch",
            if cfg!(target_arch = "x86_64") {
                "x64"
            } else if cfg!(target_arch = "aarch64") {
                "aarch64"
            } else {
                std::env::consts::ARCH
            },
        ),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    headers.insert("x-cursor-timezone", hv(timezone)?);
    headers.insert("x-cursor-config-version", hv(&uuid())?);
    headers.insert("x-ghost-mode", HeaderValue::from_static(if ghost { "true" } else { "false" }));
    headers.insert("x-request-id", hv(&uuid())?);
    headers.insert("x-session-id", hv(&session_id(token))?);
    Ok(headers)
}

fn hv(value: &str) -> Result<HeaderValue> {
    HeaderValue::from_str(value).map_err(|error| Error::bad_request(error.to_string()))
}
fn clean_token(token: &str) -> String {
    token
        .split_once("::")
        .map_or(token, |(_, value)| value)
        .to_owned()
}
pub(super) fn now_ms() -> i64 {
    cursor_now_ms()
}
pub(super) fn uuid() -> String {
    cursor_new_uuid()
}
fn hash(value: &str, salt: &str) -> String {
    format!("{:x}", Sha256::digest(format!("{value}{salt}").as_bytes()))
}

pub(super) fn checksum(machine: &str, now: i64) -> String {
    let t = (now / 1_000_000) as u32;
    let mut bytes = [
        (t >> 8) as u8,
        t as u8,
        (t >> 24) as u8,
        (t >> 16) as u8,
        (t >> 8) as u8,
        t as u8,
    ];
    let mut last = 165i32;
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = ((*byte as i32 ^ last) + index as i32) as u8;
        last = *byte as i32;
    }
    format!(
        "{}{}",
        base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, bytes),
        machine
    )
}

fn session_id(token: &str) -> String {
    let mut bytes = vec![
        0x6b, 0xa7, 0xb8, 0x10, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0, 0xc0, 0x4f, 0xd4, 0x30, 0xc8,
    ];
    bytes.extend_from_slice(token.as_bytes());
    let digest = sha1::Sha1::digest(bytes);
    let mut id = [0; 16];
    id.copy_from_slice(&digest[..16]);
    id[6] = (id[6] & 15) | 80;
    id[8] = (id[8] & 63) | 128;
    uuid::Uuid::from_bytes(id).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    // go: internal/proxy/executor/cursor_checksum_test.go::TestCursorChecksumParity
    // go: internal/proxy/executor/cursor_checksum_test.go::TestCursorHashAndSessionIDParity
    // go: internal/proxy/executor/cursor_checksum_test.go::TestCursorChecksumIsTimeBound
    #[test]
    fn cursor_checksum_and_session_id_match_fixture() {
        assert_eq!(hash("eyJhbGciOiJIUzI1NiJ9.payload.sig", ""), "0ff1b43a294b838cd97a9c4cb544dd6be515018602e869f274b849fd02ff6d79");
        assert_eq!(hash("eyJhbGciOiJIUzI1NiJ9.payload.sig", "machineId"), "b784c548b81f25e692f81d4a6c75c5fef831394312a89d028043ece590307ee3");
        assert_ne!(checksum("machine-1", 1_700_000_000_123), checksum("machine-1", 1_700_002_000_123));
        assert!(checksum("machine-1", 1_700_000_000_123).ends_with("machine-1"));
        assert_eq!(clean_token("user_1::tok_part"), "tok_part");
        assert_eq!(clean_token("plain_token"), "plain_token");
        assert_eq!(
            checksum("123e4567-e89b-12d3-a456-426614174000", 1_700_000_000_123),
            "Vfb45Bi9123e4567-e89b-12d3-a456-426614174000"
        );
        assert_eq!(
            session_id("eyJhbGciOiJIUzI1NiJ9.payload.sig"),
            "8d465033-4dcb-5aa9-8622-4da3d5a439ce"
        );
    }

    // go: internal/proxy/executor/cursor_checksum_test.go::TestCursorBuildHeadersParity
    #[cfg(unix)] // the fixture names a Linux client
    #[test]
    fn cursor_headers_match_the_upstream_fixture() {
        let fixture: Value = serde_json::from_str(include_str!("fixtures.json")).expect("fixture JSON");
        let input = &fixture["headersInput"];
        let token = input["token"].as_str().expect("token");
        assert!(token.contains("::"), "fixture token lost its :: prefix: {token:?}");
        let mut sequence = [
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
            "33333333-3333-4333-8333-333333333333",
        ]
        .into_iter()
        .map(str::to_owned);
        let headers = build_headers(
            token,
            input["machineId"].as_str().expect("machine id"),
            input["ghostMode"].as_bool().expect("ghost mode"),
            fixture["nowMs"].as_i64().expect("clock"),
            timezone(Some("Asia/Shanghai")),
            &mut || sequence.next().expect("uuid sequence"),
        )
        .expect("buildCursorHeaders");
        for (name, want) in fixture["headers"].as_object().expect("headers") {
            let got = headers.get(name.as_str()).and_then(|value| value.to_str().ok()).unwrap_or_default();
            assert_eq!(got, want.as_str().expect("header value"), "header {name}");
        }
        let clean = token.split_once("::").expect("prefix").1;
        assert_eq!(headers["authorization"], format!("Bearer {clean}").as_str());
    }

    // go: internal/proxy/executor/cursor_checksum_test.go::TestCursorBuildHeadersRefusesEncryptedToken
    #[test]
    fn cursor_headers_refuse_an_encrypted_token() {
        let error = build_headers("cursor-safe-storage:v1:anything", "machine", true, 0, "UTC", &mut uuid)
            .expect_err("expected an encrypted-token refusal");
        assert!(error.to_string().contains("cursor-safe-storage"), "error = {error}");
    }

    // go: internal/proxy/executor/cursor_checksum_test.go::TestCursorBuildHeadersGhostModeOff
    #[test]
    fn cursor_headers_carry_ghost_mode_off() {
        let headers = build_headers("token_abc", "machine-1", false, 0, "UTC", &mut uuid).expect("headers");
        assert_eq!(headers["x-ghost-mode"], "false");
    }

    // go: internal/proxy/executor/cursor_checksum_test.go::TestCursorGhostModeDefault
    #[test]
    fn cursor_ghost_mode_defaults_on() {
        assert!(ghost_mode(&serde_json::Map::new()), "missing flag should default ghost mode on");
        let off = serde_json::json!({"ghostMode": false});
        assert!(!ghost_mode(off.as_object().unwrap()), "explicit false should turn ghost mode off");
        let odd = serde_json::json!({"ghostMode": "no"});
        assert!(ghost_mode(odd.as_object().unwrap()), "a non-bool flag keeps the default");
        assert_eq!(timezone(None), "UTC");
        assert_eq!(timezone(Some("")), "UTC");
        assert_eq!(timezone(Some("Asia/Shanghai")), "Asia/Shanghai");
    }

    // go: internal/proxy/executor/cursor_checksum_test.go::TestCursorCleanToken
    #[test]
    fn cursor_clean_token_strips_the_user_prefix() {
        assert_eq!(clean_token("user_1::tok_part"), "tok_part");
        assert_eq!(clean_token("plain_token"), "plain_token");
    }

    // go: internal/proxy/executor/cursor_checksum_test.go::TestCursorHeadersAreConnectShaped
    #[test]
    fn cursor_headers_are_connect_shaped() {
        let headers = build_headers("token_abc", "machine-1", true, 0, "UTC", &mut uuid).expect("headers");
        for (name, want) in [
            ("content-type", "application/connect+proto"),
            ("connect-protocol-version", "1"),
            ("connect-accept-encoding", "gzip"),
            ("user-agent", "connect-es/1.6.1"),
        ] {
            assert_eq!(headers[name], want, "header {name}");
        }
        for name in ["x-cursor-checksum", "x-session-id", "x-client-key"] {
            assert!(!headers[name].is_empty(), "checksum-bearing header {name} is missing");
        }
    }
}
