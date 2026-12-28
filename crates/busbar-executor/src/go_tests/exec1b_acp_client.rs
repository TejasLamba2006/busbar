//! Go AGY ACP client, credentials and subprocess-isolation behavior.

use std::{
    collections::HashMap,
    process::Stdio,
    time::{Duration, SystemTime},
};

use serde_json::json;

use crate::acp::{self, Client, Credentials, UpdateKind, build_prompt};

#[cfg(unix)]
async fn fake_acp() -> (tempfile::TempDir, String) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("fake-agy");
    std::fs::write(&binary, r##"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  if [ -n "${CAPTURE_ENV-}" ]; then
    printf '%s\n%s\n' "${GEMINI_API_KEY-}" "${GOOGLE_API_KEY-}" > "$CAPTURE_ENV"
  fi
  case "$method" in
    initialize) result='"protocolVersion":1,"serverInfo":{"name":"fake"}' ;;
    session/new) result='"sessionId":"s"' ;;
    session/set_model)
      model=$(printf '%s' "$line" | sed -n 's/.*"modelId":"\([^"]*\)".*/\1/p')
      if [ -n "${MODEL_LOG-}" ]; then printf '%s' "$model" > "$MODEL_LOG"; fi
      case "${MODEL_BEHAVIOR-}" in
        missing) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"method not found"}}\n' "$id"; continue ;;
        reject) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32602,"message":"Unknown model ID"}}\n' "$id"; continue ;;
      esac
      result='' ;;
    session/prompt)
      case "${MODEL_BEHAVIOR-}" in
        banner) result='"stopReason":"end_turn","content":[{"type":"text","text":"⚠ authentication failed; sign in"}]' ;;
        warning) result='"stopReason":"end_turn","content":[{"type":"text","text":"The warning sign ⚠ appears in this answer."}]' ;;
        queued) printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"queued notification"}}}\n'; result='"stopReason":"end_turn","content":[]' ;;
        *) result='"stopReason":"end_turn","content":[{"type":"text","text":"Hello world"}]' ;;
      esac ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":{%s}}\n' "$id" "$result"
done
"##).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    (dir, binary.to_string_lossy().into_owned())
}

/// An agent that logs every prompt line to `$PROMPT_LOG`, then answers per `$MODE`: `banner` and
/// `status` say that one chunk on every prompt; `nudge` says the deferred status on the first
/// prompt only and `The answer is 42.` after; anything else echoes the `turn-N` it was asked.
#[cfg(unix)]
fn scripted_acp() -> (tempfile::TempDir, String) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("fake-agy-scripted");
    std::fs::write(&binary, r##"#!/bin/sh
n=0
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  case "$method" in
    initialize) result='"protocolVersion":1' ;;
    session/new) result='"sessionId":"s-1"' ;;
    session/prompt)
      n=$((n+1))
      [ -n "${PROMPT_LOG-}" ] && printf '%s\n' "$line" >> "$PROMPT_LOG"
      case "${MODE-}" in
        banner) text='⚠ needs sign-in: run agy to log in' ;;
        status) text='Checking model and configuration in the background...' ;;
        nudge) if [ "$n" -eq 1 ]; then text='Checking model and configuration in the background...'; else text='The answer is 42.'; fi ;;
        *) text=$(printf '%s' "$line" | sed -n 's/.*"text":"\(turn-[0-9]*\)".*/\1/p') ;;
      esac
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"%s"}}}\n' "$text"
      result='"stopReason":"end_turn","content":[]' ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":{%s}}\n' "$id" "$result"
done
"##).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    (dir, binary.to_string_lossy().into_owned())
}

/// One cold turn of the scripted agent: the text it streamed and how the turn ended.
#[cfg(unix)]
async fn scripted_turn(binary: &str, mode: &str, log: &std::path::Path) -> (String, Result<(), String>) {
    let mut env = vec![("MODE".to_owned(), mode.to_owned()), ("PROMPT_LOG".to_owned(), log.to_string_lossy().into_owned())];
    let mut turn = acp::start_turn(binary, &[], &mut env, json!({"mcpServers":[]}), None, prompt(), Vec::new(), HashMap::new(), Duration::from_secs(5))
        .await
        .expect("start turn");
    let mut text = String::new();
    let outcome = loop {
        match turn.next().await {
            Ok(Some(event)) if event.kind == UpdateKind::Text => text.push_str(&event.text),
            Ok(Some(_)) => {}
            Ok(None) => break Ok(()),
            Err(error) => break Err(error),
        }
    };
    turn.close().await;
    (text, outcome)
}

// go: internal/acp/agy/pool_test.go::TestStatusOnlyTurnNudgesForAnswer
#[cfg(unix)]
#[tokio::test]
async fn status_only_turn_nudges_for_the_answer() {
    let (dir, binary) = scripted_acp();
    let log = dir.path().join("prompts");
    let (text, outcome) = scripted_turn(&binary, "nudge", &log).await;
    outcome.expect("the turn continues after the status line");
    assert!(text.contains("answer is 42"), "turn did not continue after status line; text={text:?}");
    assert!(!text.contains("Checking model"), "status line leaked to client: {text:?}");
    let prompts = std::fs::read_to_string(&log).unwrap();
    let prompts: Vec<&str> = prompts.lines().collect();
    assert_eq!(prompts.len(), 2, "one nudge: {prompts:?}");
    assert!(prompts[1].contains("Continue and finish the previous request now"), "the second prompt is the nudge: {}", prompts[1]);
}

// go: internal/acp/agy/pool_test.go::TestStatusOnlyTurnEventuallyFails
#[cfg(unix)]
#[tokio::test]
async fn status_only_turn_eventually_fails() {
    let (dir, binary) = scripted_acp();
    let log = dir.path().join("prompts");
    let (text, outcome) = scripted_turn(&binary, "status", &log).await;
    let error = outcome.expect_err("repeated deferral must not become an empty success");
    assert!(error.contains("returned only a status message and no answer"), "{error}");
    assert!(text.is_empty(), "status line leaked to client: {text:?}");
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 3, "the first prompt and two nudges");
}

// go: internal/acp/agy/pool_test.go::TestPoolDisabledFallsBackToColdPath
#[cfg(unix)]
#[tokio::test]
async fn disabled_pool_runs_the_turn_cold() {
    let (dir, binary) = scripted_acp();
    let account = tempfile::tempdir().unwrap();
    let root = account.path().to_str().unwrap();
    let credentials = Credentials { access_token: "a".into(), refresh_token: "r".into(), expires_at: None };
    let mut env = vec![("MODE".to_owned(), "echo".to_owned()), ("PROMPT_LOG".to_owned(), dir.path().join("prompts").to_string_lossy().into_owned())];
    let mut turn = acp::start_turn_in(None, &binary, &[], &mut env, json!({"mcpServers":[]}), None, prompt(), Vec::new(), HashMap::new(), Duration::from_secs(5), root, &credentials)
        .await
        .expect("start turn");
    while turn.next().await.expect("turn event").is_some() {}
    turn.close().await;
    assert_eq!(acp::pool::default_pool().close_account(root).await, 0, "pool workers with the pool off, want 0");
    assert!(!account.path().join(".gemini/antigravity-cli/antigravity-oauth-token").exists(), "a cold turn clears its credentials");
}

// go: internal/acp/agy/turn_banner_test.go::TestStreamPromptDrainsQueuedNotifications
#[cfg(unix)]
#[tokio::test]
async fn queued_notifications_are_neither_dropped_nor_leaked() {
    let (dir, binary) = scripted_acp();
    let log = dir.path().join("prompts");
    // A banner turn is an auth error that never reaches the client as text.
    for i in 0..30 {
        let (text, outcome) = scripted_turn(&binary, "banner", &log).await;
        let error = outcome.expect_err("a banner is never a successful turn");
        assert!(error.contains("needs sign-in"), "iter {i}: {error}");
        assert!(text.is_empty(), "iter {i}: leaked banner text {text:?}");
    }
    // A status-only turn always stalls.
    for i in 0..30 {
        let (_, outcome) = scripted_turn(&binary, "status", &log).await;
        let error = outcome.expect_err("a deferred status is never a successful turn");
        assert!(error.contains("returned only a status message"), "iter {i}: {error}");
    }
    // One pooled worker serves many turns: each streams exactly its own text.
    let account = tempfile::tempdir().unwrap();
    let pool = acp::pool::Pool::new(0, Duration::ZERO);
    let credentials = Credentials { access_token: "a".into(), refresh_token: "r".into(), expires_at: None };
    for i in 0..30 {
        let want = format!("turn-{i}");
        let mut env = vec![("MODE".to_owned(), "echo".to_owned())];
        let mut turn = acp::start_turn_in(Some(&pool), &binary, &[], &mut env, json!({"mcpServers":[]}), None, vec![json!({"type":"text","text":want})], Vec::new(), HashMap::new(), Duration::from_secs(5), account.path().to_str().unwrap(), &credentials)
            .await
            .expect("start turn");
        let mut got = String::new();
        while let Some(event) = turn.next().await.expect("turn event") {
            if event.kind == UpdateKind::Text {
                got.push_str(&event.text);
            }
        }
        turn.close().await;
        assert_eq!(got, want, "iter {i}");
    }
    assert_eq!(pool.len(), 1, "the worker was reused");
    pool.close().await;
}

#[tokio::test]
async fn acp_manager_releases_workers_between_turns() {
    let manager = acp::Manager::new();
    let slot = manager.acquire("agy-acp").await.expect("worker slot");
    drop(slot);
    assert!(manager.acquire("agy-acp").await.is_ok());
}

// go: internal/acp/agy/pool_test.go::TestIsDeferredStatus
#[test]
fn is_deferred_status_matches_go_cases() {
    for (text, expected) in [
        ("Checking model and configuration in the background...", true),
        ("Checking model and config in background", true),
        ("Cek model dan konfigurasi sedang berjalan di latar belakang...", true),
        ("The answer is 42", false),
        ("", false),
    ] {
        assert_eq!(crate::acp::is_deferred_status(text), expected, "{text}");
    }
}

fn prompt() -> Vec<serde_json::Value> {
    build_prompt(
        &acp::ChatRequest {
            model: String::new(),
            messages: Vec::new(),
            tools: serde_json::Value::Null,
        },
        "pre",
    )
}

// go: internal/acp/agy/client_test.go::TestWriteCredentials
#[test]
fn write_credentials_and_clear() {
    let root = tempfile::tempdir().unwrap();
    let account = acp::AccountDir::new(root.path().join("acct")).unwrap();
    let credentials = Credentials {
        access_token: "a".into(),
        refresh_token: "r".into(),
        expires_at: Some(SystemTime::now() + Duration::from_secs(3600)),
    };
    account.write_credentials(&credentials).unwrap();
    let token_path = account
        .root
        .join(".gemini/antigravity-cli/antigravity-oauth-token");
    let metadata = std::fs::metadata(&token_path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    }
    let payload: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&token_path).unwrap()).unwrap();
    assert_eq!(
        payload
            .pointer("/token/access_token")
            .and_then(serde_json::Value::as_str),
        Some("a")
    );
    assert_eq!(
        payload
            .pointer("/token/refresh_token")
            .and_then(serde_json::Value::as_str),
        Some("r")
    );
    assert_eq!(
        payload
            .get("auth_method")
            .and_then(serde_json::Value::as_str),
        Some("consumer")
    );
    account.clear().unwrap();
    assert!(!token_path.exists());
}

// go: internal/acp/agy/credentials_atomic_test.go::TestWriteCredentials_AtomicReplace
#[test]
fn credentials_atomic_replace_preserves_mode() {
    let root = tempfile::tempdir().unwrap();
    let account = acp::AccountDir::new(root.path()).unwrap();
    let app_data = root.path().join(".gemini/antigravity-cli");
    let token = app_data.join("antigravity-oauth-token");
    std::fs::write(&token, br#"{"token":{}}"#).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o640)).unwrap();
    }
    account
        .write_credentials(&Credentials {
            access_token: "synthetic-access".into(),
            refresh_token: "synthetic-refresh".into(),
            expires_at: None,
        })
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&token).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }
    let parsed: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&token).unwrap()).unwrap();
    assert_eq!(
        parsed
            .pointer("/token/access_token")
            .and_then(serde_json::Value::as_str),
        Some("synthetic-access")
    );
    let state = app_data.join("cache/acp-auth-state.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(state).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    for directory in [app_data.clone(), app_data.join("cache")] {
        assert!(std::fs::read_dir(directory).unwrap().all(|entry| {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            !name.starts_with(".tmp-") && !name.ends_with(".tmp")
        }));
    }
}

// go: internal/acp/agy/client_test.go::TestClientCall
#[cfg(unix)]
#[tokio::test]
async fn client_call() {
    let (_dir, binary) = fake_acp().await;
    let mut command = tokio::process::Command::new(binary);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let client = Client::spawn(&mut command).await.unwrap();
    let response = client
        .call(
            "initialize",
            json!({"protocolVersion":1}),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    assert_eq!(
        response
            .pointer("/serverInfo/name")
            .and_then(serde_json::Value::as_str),
        Some("fake")
    );
    client.close().await;
}

// go: internal/acp/agy/client_test.go::TestRunTurnStream
#[cfg(unix)]
#[tokio::test]
async fn run_turn_stream() {
    let (_dir, binary) = fake_acp().await;
    let mut env = Vec::new();
    let events = acp::run_turn(
        &binary,
        &[],
        &mut env,
        json!({"mcpServers":[],"model":"gemini-3.8-flash-high"}),
        None,
        prompt(),
        Vec::new(),
        HashMap::new(),
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    let text: String = events
        .into_iter()
        .filter(|event| event.kind == UpdateKind::Text)
        .map(|event| event.text)
        .collect();
    assert!(text.contains("Hello") && text.contains("world"), "{text:?}");
}

// go: internal/acp/agy/turn_model_test.go::TestSelectModelAsksForTheRequestedModel
#[cfg(unix)]
#[tokio::test]
async fn select_model_asks_for_requested_model() {
    let (_dir, binary) = fake_acp().await;
    let account = tempfile::tempdir().unwrap();
    let log = account.path().join("model-requested");
    let mut env = vec![("MODEL_LOG".to_owned(), log.to_string_lossy().into_owned())];
    let events = acp::run_turn(
        &binary,
        &[],
        &mut env,
        json!({"mcpServers":[]}),
        Some((
            "session/set_model",
            json!({"modelId":"gemini-4-hydrogen-medium"}),
        )),
        prompt(),
        Vec::new(),
        HashMap::new(),
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert!(events.iter().any(|event| event.kind == UpdateKind::Text));
    assert_eq!(
        std::fs::read_to_string(log).unwrap(),
        "gemini-4-hydrogen-medium"
    );
}

// go: internal/acp/agy/turn_model_test.go::TestSelectModelRejectsModelTheAccountDoesNotOffer
#[cfg(unix)]
#[tokio::test]
async fn select_model_rejects_unoffered_model() {
    let (_dir, binary) = fake_acp().await;
    let mut env = vec![("MODEL_BEHAVIOR".to_owned(), "reject".to_owned())];
    let error = acp::run_turn(
        &binary,
        &[],
        &mut env,
        json!({"mcpServers":[]}),
        Some(("session/set_model", json!({"modelId":"claude-sonnet-5-5"}))),
        prompt(),
        Vec::new(),
        HashMap::new(),
        Duration::from_secs(2),
    )
    .await
    .unwrap_err();
    assert!(error.contains("Unknown model ID"), "{error}");
}

// go: internal/acp/agy/turn_model_test.go::TestSelectModelToleratesOlderAgyWithoutTheMethod
#[cfg(unix)]
#[tokio::test]
async fn select_model_tolerates_older_server_without_method() {
    let (_dir, binary) = fake_acp().await;
    let mut env = vec![("MODEL_BEHAVIOR".to_owned(), "missing".to_owned())];
    let events = acp::run_turn(
        &binary,
        &[],
        &mut env,
        json!({"mcpServers":[]}),
        Some((
            "session/set_model",
            json!({"modelId":"gemini-4-hydrogen-medium"}),
        )),
        prompt(),
        Vec::new(),
        HashMap::new(),
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert!(events.iter().any(|event| event.kind == UpdateKind::Text));
}

// go: internal/acp/agy/turn_banner_test.go::TestRunTurnBannerIsError
#[cfg(unix)]
#[tokio::test]
async fn run_turn_banner_is_error() {
    let (_dir, binary) = fake_acp().await;
    let mut env = vec![("MODEL_BEHAVIOR".into(), "banner".into())];
    let error = acp::run_turn(
        &binary,
        &[],
        &mut env,
        json!({"mcpServers":[]}),
        None,
        prompt(),
        Vec::new(),
        HashMap::new(),
        Duration::from_secs(2),
    )
    .await
    .unwrap_err();
    assert!(error.contains("authentication failed"), "{error}");
}

// go: internal/acp/agy/turn_banner_test.go::TestRunTurnWarningContentStillStreams
#[cfg(unix)]
#[tokio::test]
async fn run_turn_warning_content_still_streams() {
    let (_dir, binary) = fake_acp().await;
    let mut env = vec![("MODEL_BEHAVIOR".into(), "warning".into())];
    let events = acp::run_turn(
        &binary,
        &[],
        &mut env,
        json!({"mcpServers":[]}),
        None,
        prompt(),
        Vec::new(),
        HashMap::new(),
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    let text: String = events
        .iter()
        .filter(|event| event.kind == UpdateKind::Text)
        .map(|event| event.text.as_str())
        .collect();
    assert!(text.contains("warning sign"), "{text:?}");
}

// go: internal/acp/agy/turn_banner_test.go::TestIsAgentDiagnostic
#[test]
fn is_agent_diagnostic_cases() {
    for (message, expected) in [
        ("⚠ authentication failed", true),
        ("⚠ unauthorized", true),
        ("⚠ ordinary warning", false),
        ("Answer is 42", false),
    ] {
        assert_eq!(crate::acp::is_diagnostic(message), expected, "{message}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_notification_queued_before_the_result_is_delivered() {
    let (_dir, binary) = fake_acp().await;
    let mut env = vec![("MODEL_BEHAVIOR".into(), "queued".into())];
    let events = acp::run_turn(
        &binary,
        &[],
        &mut env,
        json!({"mcpServers":[]}),
        None,
        prompt(),
        Vec::new(),
        HashMap::new(),
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.text == "queued notification"),
        "{events:?}"
    );
}

#[test]
fn classify_error_categories() {
    for (message, status) in [
        ("401 unauthorized", 401),
        ("quota exhausted 429", 429),
        ("account disabled policy", 403),
    ] {
        let error = crate::providers::agy_acp::acp_error(message.to_owned());
        assert_eq!(error.status().as_u16(), status, "{message}: {error}");
    }
}

// go: internal/acp/agy/client_test.go::TestBuildCommandIsolatesEnv
#[cfg(unix)]
#[tokio::test]
async fn build_command_isolates_env() {
    let (_dir, binary) = fake_acp().await;
    let account = tempfile::tempdir().unwrap();
    let credentials = Credentials {
        access_token: "token".into(),
        refresh_token: "refresh".into(),
        expires_at: None,
    };
    let captured = account.path().join("subprocess-env");
    let mut env = vec![
        ("HOME".into(), account.path().to_string_lossy().into_owned()),
        (
            "USERPROFILE".into(),
            account.path().to_string_lossy().into_owned(),
        ),
        (
            "CAPTURE_ENV".into(),
            captured.to_string_lossy().into_owned(),
        ),
    ];
    let result = acp::run_turn_with_credentials(
        &binary,
        &[],
        &mut env,
        json!({"mcpServers":[]}),
        None,
        prompt(),
        Vec::new(),
        HashMap::new(),
        Duration::from_secs(2),
        account.path().to_str().unwrap(),
        &credentials,
    )
    .await;
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(std::fs::read_to_string(captured).unwrap(), "\n\n");
    // The ambient credentials are stripped from the child's environment, the isolation variables replaced.
    let command = acp::build_command(&binary, &[], &env, acp::AGY_LAUNCH);
    let set = |key: &str| -> Vec<Option<String>> {
        command.as_std().get_envs().filter(|(name, _)| *name == key).map(|(_, value)| value.map(|v| v.to_string_lossy().into_owned())).collect()
    };
    for key in ["GEMINI_API_KEY", "GOOGLE_API_KEY", "GOOGLE_APPLICATION_CREDENTIALS", "ANTIGRAVITY_APP_DATA_DIR"] {
        assert_eq!(set(key), vec![None], "ambient {key} reaches the child");
    }
    assert_eq!(set("HOME"), vec![Some(account.path().to_string_lossy().into_owned())]);
    // The worker stays warm for the next turn (Go pool); ending it clears the credentials.
    let token = account.path().join(".gemini/antigravity-cli/antigravity-oauth-token");
    assert!(token.exists(), "a warm worker keeps its credentials");
    let root = account.path().to_str().unwrap();
    assert_eq!(acp::pool::default_pool().close_account(root).await, 1);
    assert!(!token.exists());
}
