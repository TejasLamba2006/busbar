#[path = "it/common.rs"]
mod common;

use std::{
    fs,
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

use common::Upstream;
use nr_db::{
    Db, SqlExt,
    repo::{CreateApiKeyParams, Repo},
};
use serde_json::{Map, json};

const BOOT_API_KEY: &str = "sk-server2-boot-key";

struct BootedServer {
    child: Child,
    _data_dir: tempfile::TempDir,
    port: u16,
    stderr_path: PathBuf,
    db: Option<Db>,
    repo: Option<Repo>,
    upstream: Upstream,
}

impl Drop for BootedServer {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) };
            let _ = self.child.wait();
        }
    }
}

impl BootedServer {
    async fn start() -> BootedServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("reserve server port");
        let port = listener.local_addr().expect("reserved address").port();
        drop(listener);
        let data_dir = tempfile::tempdir().expect("server data directory");
        let upstream = Upstream::start(|_| common::chat_completion()).await;

        let stderr_path = data_dir.path().join("server.stderr");
        let stderr = fs::File::create(&stderr_path).expect("create server stderr log");
        let child = Command::new(env!("CARGO_BIN_EXE_rs-router"))
            .env("HOST", "127.0.0.1")
            .env("PORT", port.to_string())
            .env("DATA_DIR", data_dir.path())
            .env("JWT_SECRET", "server2-boot-jwt-secret")
            .env("INITIAL_PASSWORD", "server2-boot-password")
            .env("AUTO_UPDATE", "false")
            .env("ALLOW_PRIVATE_NETWORKING", "true")
            .arg("serve")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr))
            .spawn()
            .expect("start rs-router process");
        let mut server = BootedServer {
            child,
            _data_dir: data_dir,
            port,
            stderr_path,
            db: None,
            repo: None,
            upstream,
        };
        let db = Db::open(server._data_dir.path().join("db/data.sqlite"))
            .expect("open application-created database");
        nr_db::schema::ensure_core_schema(&db).expect("create application schema");
        let repo = Repo::new(db.clone());
        repo.create_api_key(CreateApiKeyParams {
            id: "server2-boot-key".into(),
            key: BOOT_API_KEY.into(),
            name: Some("Server2 boot".into()),
            machine_id: Some("server2-machine".into()),
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("seed boot API key");
        let mut connection_data = Map::new();
        connection_data.insert("apiKey".into(), json!("sk-boot-upstream"));
        connection_data.insert("baseUrl".into(), json!(server.upstream.chat_url()));
        repo.create_provider_connection(
            "server2-boot-connection",
            "deepseek",
            "apikey",
            "Boot DeepSeek",
            Some(1),
            &connection_data,
        )
        .expect("seed provider connection");
        server.db = Some(db);
        server.repo = Some(repo);
        server.wait_ready().await;
        server
    }

    async fn wait_ready(&mut self) {
        let base_url = self.base_url();
        let client = reqwest::Client::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(response) = client.get(format!("{base_url}/health")).send().await
                && response.status().is_success()
            {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "server did not become healthy; {}",
                self.diagnostics()
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    fn diagnostics(&mut self) -> String {
        let status = self.child.try_wait().expect("check child status");
        #[cfg(unix)]
        let signal = {
            use std::os::unix::process::ExitStatusExt;
            status.as_ref().and_then(std::process::ExitStatus::signal)
        };
        #[cfg(not(unix))]
        let signal: Option<i32> = None;
        let stderr = fs::read_to_string(&self.stderr_path).unwrap_or_default();
        let tail = stderr.lines().rev().take(60).collect::<Vec<_>>();
        format!(
            "child status={status:?}, signal={signal:?}; stderr tail:\n{}",
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        )
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn stop(&mut self) {
        unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) };
        self.child.wait().expect("wait for rs-router process");
    }
}

// go: internal/integration/bootfx/main_test.go::TestMain
#[tokio::test]
async fn production_process_starts_and_exits() {
    let mut server = BootedServer::start().await;
    let health = reqwest::get(format!("{}/health", server.base_url()))
        .await
        .expect("GET /health");
    assert_eq!(health.status(), reqwest::StatusCode::OK);
    server.stop();
    let listener =
        TcpListener::bind(("127.0.0.1", server.port)).expect("server released listener on SIGTERM");
    drop(listener);
}

// go: internal/integration/bootfx/boot_test.go::TestRealApplicationBootAndServesTraffic
#[tokio::test]
async fn real_application_boot_and_serves_traffic() {
    let mut server = BootedServer::start().await;
    let table_exists = server
        .db
        .as_ref()
        .expect("database opened after application boot")
        .with(|connection| {
            connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='apiKeys')",
                    [],
                    |row| row.get::<_, bool>(0),
                )
                .db()
        })
        .expect("query live apiKeys schema");
    assert!(
        table_exists,
        "application boot did not create apiKeys schema"
    );

    let response = reqwest::Client::new()
        .post(format!("{}/v1/chat/completions", server.base_url()))
        .bearer_auth(BOOT_API_KEY)
        .json(&json!({
            "model": "deepseek/deepseek-chat",
            "messages": [{"role": "user", "content": "Say hello."}]
        }))
        .send()
        .await
        .unwrap_or_else(|error| panic!("POST /v1/chat/completions: {error}; {}", server.diagnostics()));
    let status = response.status();
    let body = response.text().await.unwrap_or_else(|error| {
        panic!("read chat response: {error}; {}", server.diagnostics())
    });
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "response body: {body}; {}",
        server.diagnostics()
    );
    assert_eq!(server.upstream.last().model(), "deepseek-chat");
    assert!(
        body.contains("upstream reply"),
        "unexpected response: {body}"
    );

    let repo = server
        .repo
        .as_ref()
        .expect("repository opened after application boot");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let rows = loop {
        let rows = repo.get_recent_usage_history(5).expect("usage history");
        if !rows.is_empty() || tokio::time::Instant::now() >= deadline {
            break rows;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].provider, "deepseek");
    assert_eq!(rows[0].status, "success");
    server.stop();
}

// go: internal/integration/bootfx/boot_test.go::TestUnauthenticatedRequestIsRejectedOnTheLiveServer
#[tokio::test]
async fn unauthenticated_request_is_rejected_on_the_live_server() {
    let mut server = BootedServer::start().await;
    let response = reqwest::Client::new()
        .get(format!("{}/v1/models", server.base_url()))
        .send()
        .await
        .expect("GET /v1/models");
    let status = response.status();
    let body = response.text().await.expect("read refusal body");
    assert_eq!(status, reqwest::StatusCode::UNAUTHORIZED, "body: {body}");
    assert!(body.contains("invalid_api_key"), "body: {body}");
    server.stop();
}
