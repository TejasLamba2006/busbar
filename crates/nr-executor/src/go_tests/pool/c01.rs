//! Go `internal/acp/agy/pool_test.go`: the warm worker pool.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use serde_json::json;

use crate::acp::{
    Credentials, UpdateKind,
    pool::{Pool, Worker, cred_key, start_turn_pooled},
};

/// An agent that counts its sessions (`s-1`, `s-2`, ...) and answers a prompt with `OK:<session>`.
/// It logs every `initialize` and every `session/cancel` into `$LOG_DIR`; while `$LOG_DIR/hold`
/// exists it keeps a prompt open until the cancel arrives.
#[cfg(unix)]
fn pool_fake(dir: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let binary = dir.join("poolfake");
    std::fs::write(
        &binary,
        r##"#!/bin/sh
n=0
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  case "$method" in
    initialize) echo i >> "$LOG_DIR/init"; result='{"protocolVersion":1}' ;;
    session/new) n=$((n+1)); result="{\"sessionId\":\"s-$n\",\"models\":{\"currentModelId\":\"m\"}}" ;;
    session/prompt)
      sid=$(printf '%s' "$line" | sed -n 's/.*"sessionId":"\([^"]*\)".*/\1/p')
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"%s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"OK:%s"}}}}\n' "$sid" "$sid"
      if [ -e "$LOG_DIR/hold" ]; then
        IFS= read -r cancel
        echo c >> "$LOG_DIR/cancel"
      fi
      result='{"stopReason":"end_turn"}' ;;
    session/cancel) continue ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"##,
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    binary.to_string_lossy().into_owned()
}

fn credentials(access: &str, refresh: &str) -> Credentials {
    Credentials { access_token: access.into(), refresh_token: refresh.into(), expires_at: None }
}

fn log_env(dir: &Path) -> Vec<(String, String)> {
    vec![("LOG_DIR".into(), dir.to_string_lossy().into_owned())]
}

fn lines(path: impl AsRef<Path>) -> usize {
    std::fs::read_to_string(path).map(|text| text.lines().count()).unwrap_or(0)
}

async fn start(
    pool: &Arc<Pool>,
    binary: &str,
    env: &[(String, String)],
    root: &Path,
    credentials: &Credentials,
) -> Result<crate::acp::Turn, String> {
    let worker = Worker { binary, args: &[], env, account_root: root.to_str().unwrap(), credentials };
    start_turn_pooled(
        pool,
        &worker,
        json!({"mcpServers": [], "model": "gemini-3.8-flash-high"}),
        Some(("session/set_model", json!({"modelId": "gemini-3.8-flash-high"}))),
        vec![json!({"type": "text", "text": "hi"})],
        Vec::new(),
        HashMap::new(),
        Duration::from_secs(5),
    )
    .await
}

/// Runs one turn to its end and returns what the agent said.
async fn run(pool: &Arc<Pool>, binary: &str, env: &[(String, String)], root: &Path, credentials: &Credentials) -> String {
    let mut turn = start(pool, binary, env, root, credentials).await.expect("start turn");
    let mut text = String::new();
    while let Some(event) = turn.next().await.expect("turn event") {
        if event.kind == UpdateKind::Text {
            text.push_str(&event.text);
        }
    }
    turn.close().await;
    text
}

async fn until(what: &str, mut condition: impl FnMut() -> bool) {
    for _ in 0..300 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

// go: internal/acp/agy/pool_test.go::TestPoolReusesWorkerAndSession
#[cfg(unix)]
#[tokio::test]
async fn second_turn_reuses_worker_and_refilled_session() {
    let bin_dir = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let binary = pool_fake(bin_dir.path());
    let env = log_env(logs.path());
    let pool = Pool::new(0, Duration::ZERO);
    let creds = credentials("a", "r");

    let first = run(&pool, &binary, &env, root.path(), &creds).await;
    until("the background refill", || pool.has_ready_session()).await;
    let second = run(&pool, &binary, &env, root.path(), &creds).await;

    assert_eq!(first, "OK:s-1");
    assert_eq!(second, "OK:s-2", "the second turn must run on the refilled session");
    assert_eq!(pool.len(), 1, "worker was not reused");
    assert_eq!(lines(logs.path().join("init")), 1, "the reused worker was initialized again");
    pool.close().await;
}

// go: internal/acp/agy/pool_test.go::TestPoolRotatedCredentialsDiscardsWorker
#[cfg(unix)]
#[tokio::test]
async fn rotated_credentials_replace_the_worker() {
    let bin_dir = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let binary = pool_fake(bin_dir.path());
    let env = log_env(logs.path());
    let pool = Pool::new(0, Duration::ZERO);

    run(&pool, &binary, &env, root.path(), &credentials("a", "r")).await;
    let second = credentials("b", "r2");
    run(&pool, &binary, &env, root.path(), &second).await;

    assert_eq!(pool.cred_keys(), vec![cred_key(&second)]);
    assert_eq!(lines(logs.path().join("init")), 2, "the old worker was reused for the rotated pair");
    pool.close().await;
}

// go: internal/acp/agy/pool_test.go::TestPoolCancelledTurnKeepsWorker
#[cfg(unix)]
#[tokio::test]
async fn cancelled_turn_keeps_its_worker() {
    let bin_dir = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let binary = pool_fake(bin_dir.path());
    let env = log_env(logs.path());
    let pool = Pool::new(0, Duration::ZERO);
    let creds = credentials("a", "r");
    run(&pool, &binary, &env, root.path(), &creds).await;

    // The agent keeps the prompt open after its first update; the client goes away then.
    std::fs::write(logs.path().join("hold"), "").unwrap();
    let mut turn = start(&pool, &binary, &env, root.path(), &creds).await.expect("start turn");
    let first = turn.next().await.expect("event").expect("first update");
    assert_eq!(first.kind, UpdateKind::Text);
    turn.close().await;

    assert_eq!(lines(logs.path().join("cancel")), 1, "the agent was never told to cancel");
    assert_eq!(pool.len(), 1, "cancelled turn discarded its pooled worker; want it retained");
    std::fs::remove_file(logs.path().join("hold")).unwrap();
    run(&pool, &binary, &env, root.path(), &creds).await;
    assert_eq!(lines(logs.path().join("init")), 1, "the worker kept after the cancel was not reused");
    pool.close().await;
}

// go: internal/acp/agy/pool_test.go::TestSpawnRespectsCancelledCallerContext
#[cfg(unix)]
#[tokio::test]
async fn abandoned_spawn_leaves_no_worker_behind() {
    use std::os::unix::fs::PermissionsExt;

    let bin_dir = tempfile::tempdir().unwrap();
    let logs = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    // An agent that never answers `initialize`: the handshake is still running when the caller leaves.
    let binary = bin_dir.path().join("hang");
    std::fs::write(&binary, "#!/bin/sh\necho $$ > \"$LOG_DIR/pid\"\nexec sleep 30\n").unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let binary = binary.to_string_lossy().into_owned();
    let env = log_env(logs.path());
    let pool = Pool::new(1, Duration::from_secs(60));
    let creds = credentials("a", "r");
    let token = root.path().join(".gemini/antigravity-cli/antigravity-oauth-token");

    let started = tokio::time::timeout(Duration::from_millis(300), start(&pool, &binary, &env, root.path(), &creds)).await;
    assert!(started.is_err(), "the handshake should still be waiting");
    let pid: i32 = std::fs::read_to_string(logs.path().join("pid")).unwrap().trim().parse().unwrap();

    assert_eq!(pool.len(), 0, "the abandoned slot stayed in the pool");
    until("the worker to be killed and its token cleared", || {
        let gone = unsafe { libc::kill(pid, 0) } == -1;
        gone && !token.exists()
    })
    .await;
}

// go: internal/acp/agy/pool_test.go::TestPoolCloseClearsCredentialsAndWorker
#[cfg(unix)]
#[tokio::test]
async fn close_kills_worker_and_clears_credentials() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("fake-agy");
    let pid_file = dir.path().join("pid");
    std::fs::write(
        &binary,
        r##"#!/bin/sh
printf '%s' "$$" > "$PID_FILE"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  case "$method" in
    initialize) result='{"protocolVersion":1}' ;;
    session/new) result='{"sessionId":"s"}' ;;
    session/prompt) continue ;;
    *) result='{}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"##,
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();

    let account = tempfile::tempdir().unwrap();
    let token_file = account.path().join(".gemini/antigravity-cli/antigravity-oauth-token");
    let env = vec![("PID_FILE".to_owned(), pid_file.to_string_lossy().into_owned())];
    let pool = Pool::new(1, Duration::from_secs(60));
    let turn = start(&pool, binary.to_str().unwrap(), &env, account.path(), &credentials("test-access", "test-refresh"))
        .await
        .expect("start worker");
    let pid: i32 = std::fs::read_to_string(pid_file).unwrap().parse().unwrap();
    assert!(token_file.exists(), "credential file not seeded");

    pool.close().await;

    assert!(!token_file.exists(), "credential file survived shutdown");
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "worker survived shutdown");
    assert_eq!(pool.len(), 0, "pool entries after close");
    turn.close().await;
}
