//! Browser-driven DeepSeek sign-in (Go `browserlogin/deepseek.go`): the session cookies plus the
//! `userToken` the site keeps in localStorage.

use super::login::{
    ERR_NO_BROWSER, browser_endpoint, cdp_call, cookie_header, display_gate,
    find_browser, launch, resolve_display_env, wait_for_session,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub const DEEPSEEK_APP_URL: &str = "https://chat.deepseek.com/";
pub const ERR_NO_DEEPSEEK_SIGN_IN: &str = "the browser window was closed before the DeepSeek sign-in completed";
const DEEPSEEK_HOST: &str = "deepseek.com";
const READ_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Eq, PartialEq)]
pub struct DeepSeekResult {
    pub user_token: String,
    pub cookie_header: String,
    pub user_agent: String,
}

/// A Flatpak browser cannot see the system temp directory, so its profile goes under the home cache.
fn browser_profile_root(binary: &Path) -> PathBuf {
    let flatpak = format!("{0}flatpak{0}exports{0}", std::path::MAIN_SEPARATOR);
    if binary.to_string_lossy().contains(&flatpak) {
        return std::env::var_os("HOME")
            .filter(|home| !home.is_empty())
            .map_or_else(std::env::temp_dir, |home| PathBuf::from(home).join(".cache"));
    }
    std::env::temp_dir()
}

pub async fn run_deepseek() -> std::result::Result<DeepSeekResult, String> {
    let binary = find_browser().ok_or_else(|| ERR_NO_BROWSER.to_owned())?;
    let environ = resolve_display_env(std::env::vars().collect(), Path::new("/tmp/.X11-unix"));
    display_gate(&environ, "the userToken from chat.deepseek.com localStorage")?;
    let profile = tempfile::Builder::new()
        .prefix("9router-deepseek-login-")
        .tempdir_in(browser_profile_root(&binary))
        .map_err(|error| format!("create the temporary browser profile: {error}"))?;
    let (mut guard, port) = launch(&binary, profile.path(), DEEPSEEK_APP_URL, environ)?;
    wait_for_session(&mut guard, ERR_NO_DEEPSEEK_SIGN_IN, || read_deepseek_session(port)).await
}

async fn read_deepseek_session(port: u16) -> Option<DeepSeekResult> {
    tokio::time::timeout(READ_TIMEOUT, async {
        let (user_agent, socket) = browser_endpoint(port, DEEPSEEK_APP_URL).await;
        if socket.is_empty() {
            return None;
        }
        let cookie_header = read_deepseek_cookies(&socket).await?;
        let user_token = read_deepseek_user_token(&socket).await?;
        Some(DeepSeekResult { user_token, cookie_header, user_agent })
    })
    .await
    .ok()
    .flatten()
}

async fn read_deepseek_cookies(socket: &str) -> Option<String> {
    let reply = cdp_call(socket, r#"{"id":1,"method":"Network.getAllCookies"}"#).await.ok()?;
    cookie_header(&reply, DEEPSEEK_HOST, 8).filter(|header| !header.is_empty())
}

/// Asks the page for `localStorage.userToken`. The expression is JavaScript source, not a JSON
/// string literal: Chrome would evaluate a literal to its own text.
pub(crate) async fn read_deepseek_user_token(socket: &str) -> Option<String> {
    let payload = json!({
        "id": 2,
        "method": "Runtime.evaluate",
        "params": {"expression": r#"localStorage.getItem("userToken")"#, "returnByValue": true},
    });
    let reply = cdp_call(socket, &payload.to_string()).await.ok()?;
    // A real browser nests the value one level down (`result.result.value`).
    let value = reply.get("value").or_else(|| reply.pointer("/result/value"))?;
    Some(deepseek_user_token_from_local_storage(&value.to_string())).filter(|token| !token.is_empty())
}

/// The bearer token from whatever shape the site stored it in: its own `{"value": ...}` envelope,
/// a JSON string, or the bare value.
pub fn deepseek_user_token_from_local_storage(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        return serde_json::from_str::<Value>(trimmed)
            .ok()
            .and_then(|stored| stored.get("value")?.as_str().map(|value| value.trim().to_owned()))
            .unwrap_or_default();
    }
    if !trimmed.starts_with('"') {
        return trimmed.to_owned();
    }
    match serde_json::from_str::<String>(trimmed) {
        // `evaluate` hands back the stored text as a string; it may itself be the envelope.
        Ok(inner) if inner.trim_start().starts_with('{') => deepseek_user_token_from_local_storage(&inner),
        Ok(value) => value.trim().to_owned(),
        Err(_) => trimmed.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    // go: internal/browserlogin/deepseek_test.go::TestDeepSeekUserTokenReadsEveryStoredShape
    #[test]
    fn user_token_reads_every_stored_shape() {
        let cases = [
            (
                r#"{"value":"tfWDPBARqgRC/+KfPOmhLFeW78PdKOKWiI3ro8MaP9hvRd1IoKZrMSd2L5jEaUZN","__version":"0"}"#,
                "tfWDPBARqgRC/+KfPOmhLFeW78PdKOKWiI3ro8MaP9hvRd1IoKZrMSd2L5jEaUZN",
            ),
            (r#"{"value":null,"__version":"0"}"#, ""),
            (r#""the-token""#, "the-token"),
            ("the-token", "the-token"),
            ("  the-token\n", "the-token"),
            ("", ""),
            // `Runtime.evaluate` returns the stored envelope as a JSON string.
            (r#""{\"value\":\"enveloped\",\"__version\":\"0\"}""#, "enveloped"),
        ];
        for (raw, want) in cases {
            assert_eq!(deepseek_user_token_from_local_storage(raw), want, "{raw}");
        }
    }

    // go: internal/browserlogin/deepseek_cdp_test.go::TestReadDeepSeekUserTokenSendsJavaScriptSource
    #[tokio::test]
    async fn the_user_token_request_carries_javascript_source() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socket = format!("ws://{}", listener.local_addr().unwrap());
        let expression = Arc::new(Mutex::new(String::new()));
        let seen = Arc::clone(&expression);
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let request: Value = serde_json::from_str(&text).unwrap();
                *seen.lock().unwrap() = request["params"]["expression"].as_str().unwrap_or_default().to_owned();
                let reply = json!({"id": request["id"], "result": {"type": "string", "value": "THE-REAL-TOKEN"}});
                ws.send(Message::text(reply.to_string())).await.unwrap();
            }
        });
        let token = read_deepseek_user_token(&socket).await.expect("the credential was not read");
        assert_eq!(token, "THE-REAL-TOKEN");
        let expression = expression.lock().unwrap().clone();
        assert_eq!(expression, r#"localStorage.getItem("userToken")"#, "the JavaScript source");
        assert!(
            serde_json::from_str::<String>(&expression).is_err(),
            "a JSON string literal would be evaluated to its own text"
        );
    }
}
