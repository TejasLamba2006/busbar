//! Go `agy.DefaultPool().Close()` at shutdown: running agents are killed and their credential
//! files cleared. Own test binary: `close_all` reaches every live turn of the process.
#![cfg(unix)]

use std::{collections::HashMap, os::unix::fs::PermissionsExt, time::Duration};

use busbar_executor::acp::{self, Credentials};
use serde_json::json;

const FAKE_AGENT: &str = r##"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  case "$method" in
    initialize) result='"protocolVersion":1' ;;
    session/new) result='"sessionId":"s"' ;;
    session/prompt) sleep 30; result='"stopReason":"end_turn","content":[]' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":{%s}}\n' "$id" "$result"
done
"##;

#[tokio::test]
async fn close_all_kills_running_agent_and_clears_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("fake-agy");
    std::fs::write(&binary, FAKE_AGENT).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let account = dir.path().join("acct");
    let token = account.join(".gemini/antigravity-cli/antigravity-oauth-token");

    let mut turn = acp::start_turn_with_credentials(
        binary.to_str().unwrap(),
        &[],
        &mut Vec::new(),
        json!({"mcpServers":[]}),
        None,
        acp::build_prompt(
            &acp::ChatRequest { model: String::new(), messages: Vec::new(), tools: serde_json::Value::Null },
            "pre",
        ),
        Vec::new(),
        HashMap::new(),
        Duration::from_secs(20),
        account.to_str().unwrap(),
        &Credentials { access_token: "a".into(), refresh_token: "r".into(), expires_at: None },
    )
    .await
    .expect("turn starts");
    assert!(token.exists(), "credentials are written while the agent runs");

    acp::close_all().await;

    assert!(!token.exists(), "shutdown clears the credential file");
    // The agent was killed mid-prompt, so the turn ends instead of waiting out the 30s sleep.
    let ended = tokio::time::timeout(Duration::from_secs(5), turn.next()).await;
    assert!(ended.is_ok(), "turn still waiting on a killed agent");
    turn.close().await;
}
