//! Go `syncEnvFromViper`: `ALL_PROXY` set only in `DATA_DIR/.env` reaches the upstream HTTP client, through
//! the real binary's `main`.

#[path = "server4_real/harness.rs"]
mod harness;

use harness::{Boot, Upstream, common};

#[tokio::test]
async fn dotenv_all_proxy_routes_upstream_calls_through_the_proxy() {
    let data = tempfile::tempdir().expect("data dir");
    let cwd = tempfile::tempdir().expect("someone's project");
    // Stands in for the forward proxy: an absolute-form request lands here whatever its host.
    let proxy = Upstream::start(|_| common::chat_completion()).await;
    std::fs::write(data.path().join(".env"), format!("ALL_PROXY={}\n", proxy.url)).expect(".env");
    // A project's own file: taken, this database address would stop the start.
    std::fs::write(cwd.path().join(".env"), "DATABASE_URL=postgres://app@db/app\nALL_PROXY=http://127.0.0.1:1\n")
        .expect("project .env");

    let mut proc = Boot::new(data.path()).cwd(cwd.path()).start().await;
    proc.login().await;
    let (_, key) = proc.create_key("dotenv-proxy").await;
    proc.create_connection(
        "deepseek",
        "DS",
        "sk-up",
        "http://behind-proxy.invalid/chat/completions",
        1,
    )
    .await;

    let reply = proc.chat(&key, "deepseek/deepseek-chat", false).await;
    assert_eq!(reply.status(), 200, "{}", proc.diagnostics());
    // The boot's own https calls (update check, catalog sync) tunnel through the same proxy as
    // CONNECT requests; only the plain-http chat call arrives in absolute form.
    let chat: Vec<_> = proxy.requests().into_iter().filter(|r| r.method != "CONNECT").collect();
    assert_eq!(chat.len(), 1, "the upstream call bypassed the .env proxy: {:?}", proxy.requests().iter().map(|r| format!("{} {}", r.method, r.path)).collect::<Vec<_>>());
    assert_eq!(chat[0].path, "/chat/completions");
    proc.stop().await;
}
