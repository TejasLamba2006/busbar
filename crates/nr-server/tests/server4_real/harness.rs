//! Drives the shipped `rs-router` binary as a child process: a temp data dir seeded the way the
//! Go gateway would write it, real HTTP on 127.0.0.1, and in-process mock upstreams. Nothing here
//! builds an `AppState`; whatever the binary wires is what the tests see.
#![allow(dead_code, unused_imports)] // Shared harness is included by test binaries with different consumers.

use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use nr_db::{Db, repo::Repo};
use serde_json::{Value, json};

#[path = "../it/common.rs"]
pub mod common;

#[allow(unused_imports, reason = "Some real-binary test targets do not use every shared helper")]
pub use common::{Reply, UpReq, Upstream};

pub const DASHBOARD_PASSWORD: &str = "server4-dashboard-password";

/// Opens the database exactly as a first boot would, runs `seed`, and closes it again before the
/// binary starts, so no test row exists that the gateway did not read from disk.
pub fn seed(data_dir: &Path, seed: impl FnOnce(&Repo)) {
    fs::create_dir_all(data_dir.join("db")).expect("create db dir");
    let db = Db::open(data_dir.join("db/data.sqlite")).expect("open seed db");
    nr_db::schema::ensure_core_schema(&db).expect("seed schema");
    let repo = Repo::new(db);
    seed(&repo);
}

/// One running gateway process.
pub struct Proc {
    child: Option<Child>,
    pub port: u16,
    stderr_path: PathBuf,
    pub client: reqwest::Client,
}

pub struct Boot<'a> {
    pub data_dir: &'a Path,
    pub env: Vec<(String, String)>,
    /// Working directory of the child; its `.env` is the one the binary reads.
    pub cwd: Option<PathBuf>,
}

impl<'a> Boot<'a> {
    pub fn new(data_dir: &'a Path) -> Self {
        Boot {
            data_dir,
            env: Vec::new(),
            cwd: None,
        }
    }

    pub fn cwd(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }

    pub fn env(mut self, key: &str, value: impl Into<String>) -> Self {
        self.env.push((key.to_owned(), value.into()));
        self
    }

    pub async fn start(self) -> Proc {
        let listener = TcpListener::bind("127.0.0.1:0").expect("reserve port");
        let port = listener.local_addr().expect("port").port();
        drop(listener);
        let home = self.data_dir.join("home");
        fs::create_dir_all(&home).expect("create home");
        let log_dir = self.data_dir.join("stderr-logs");
        fs::create_dir_all(&log_dir).expect("log dir");
        let stderr_path = log_dir.join(format!("{port}.log"));
        let stderr = fs::File::create(&stderr_path).expect("stderr file");
        let mut command = Command::new(env!("CARGO_BIN_EXE_rs-router"));
        command
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("HOST", "127.0.0.1")
            .env("PORT", port.to_string())
            .env("DATA_DIR", self.data_dir)
            .env("JWT_SECRET", "server4-jwt-secret")
            .env("INITIAL_PASSWORD", DASHBOARD_PASSWORD)
            .env("AUTO_UPDATE", "false")
            .env("ALLOW_PRIVATE_NETWORKING", "true");
        for (key, value) in &self.env {
            command.env(key, value);
        }
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        let child = command
            .arg("serve")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr))
            .spawn()
            .expect("start rs-router");
        let mut proc = Proc {
            child: Some(child),
            port,
            stderr_path,
            client: reqwest::Client::builder()
                .cookie_store(true)
                .build()
                .expect("http client"),
        };
        proc.wait_ready().await;
        proc
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child
            && child.try_wait().ok().flatten().is_none()
        {
            unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGKILL) };
            let _ = child.wait();
        }
    }
}

impl Proc {
    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    async fn wait_ready(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Ok(response) = self.client.get(self.url("/health")).send().await
                && response.status().is_success()
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "server did not become healthy; {}",
                self.diagnostics()
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    pub fn diagnostics(&mut self) -> String {
        let status = self.child.as_mut().and_then(|c| c.try_wait().ok().flatten());
        let stderr = fs::read_to_string(&self.stderr_path).unwrap_or_default();
        let tail = stderr.lines().rev().take(60).collect::<Vec<_>>();
        format!(
            "child status={status:?}; stderr tail:\n{}",
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        )
    }

    pub fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr_path).unwrap_or_default()
    }

    pub fn pid(&self) -> u32 {
        self.child.as_ref().expect("running").id()
    }

    /// SIGTERM without waiting; pair with [`Proc::wait_exit`].
    pub fn sigterm(&self) {
        unsafe { libc::kill(self.pid() as libc::pid_t, libc::SIGTERM) };
    }

    pub async fn wait_exit(&mut self, within: Duration) -> ExitStatus {
        let deadline = Instant::now() + within;
        loop {
            let child = self.child.as_mut().expect("running");
            if let Some(status) = child.try_wait().expect("poll child") {
                self.child = None;
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "process still running {within:?} after SIGTERM; {}",
                self.diagnostics()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Clean stop: SIGTERM, wait for exit 0, and assert the listener is released.
    pub async fn stop(&mut self) {
        self.sigterm();
        let status = self.wait_exit(Duration::from_secs(15)).await;
        assert!(status.success(), "unclean exit {status:?}");
        TcpListener::bind(("127.0.0.1", self.port)).expect("listener released after SIGTERM");
    }

    pub async fn login(&self) {
        let response = self
            .client
            .post(self.url("/api/auth/login"))
            .json(&json!({"password": DASHBOARD_PASSWORD}))
            .send()
            .await
            .expect("login request");
        assert_eq!(response.status(), 200, "login: {:?}", response.text().await);
    }

    pub async fn get_json(&self, path: &str) -> (u16, Value) {
        let response = self.client.get(self.url(path)).send().await.expect(path);
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    pub async fn send_json(&self, method: reqwest::Method, path: &str, body: &Value) -> (u16, Value) {
        let response = self
            .client
            .request(method, self.url(path))
            .json(body)
            .send()
            .await
            .expect(path);
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    pub async fn post_json(&self, path: &str, body: &Value) -> (u16, Value) {
        self.send_json(reqwest::Method::POST, path, body).await
    }

    /// Mints a client key through the dashboard API; `(id, plaintext)`.
    pub async fn create_key(&self, name: &str) -> (String, String) {
        let (status, body) = self.post_json("/api/keys", &json!({"name": name})).await;
        assert_eq!(status, 200, "create key: {body}");
        (
            body["id"].as_str().expect("key id").to_owned(),
            body["key"].as_str().expect("plaintext key").to_owned(),
        )
    }

    /// Adds an API-key connection to `provider` through the dashboard API.
    pub async fn create_connection(
        &self,
        provider: &str,
        name: &str,
        api_key: &str,
        base_url: &str,
        priority: i64,
    ) -> String {
        let (status, body) = self
            .post_json(
                "/api/connections",
                &json!({
                    "provider": provider,
                    "name": name,
                    "apiKey": api_key,
                    "priority": priority,
                    "data": {"baseUrl": base_url},
                }),
            )
            .await;
        assert!(
            status == 200 || status == 201,
            "create connection {status}: {body}"
        );
        body["connection"]["id"]
            .as_str()
            .or_else(|| body["id"].as_str())
            .unwrap_or_else(|| panic!("no connection id in {body}"))
            .to_owned()
    }

    pub async fn chat(&self, key: &str, model: &str, stream: bool) -> reqwest::Response {
        self.client
            .post(self.url("/v1/chat/completions"))
            .bearer_auth(key)
            .json(&common::chat_body(model, stream))
            .send()
            .await
            .expect("chat request")
    }

    /// Polls `check` until it returns `Some`, failing with `what` after `within`.
    pub async fn eventually<T>(
        &self,
        what: &str,
        within: Duration,
        mut check: impl AsyncFnMut() -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + within;
        loop {
            if let Some(value) = check().await {
                return value;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// The data dir's database opened read-side, for assertions the API does not expose.
pub fn open_db(data_dir: &Path) -> Db {
    Db::open(data_dir.join("db/data.sqlite")).expect("open gateway db")
}
