//! Uptime monitor push protocol and injectable heartbeat schedule.

use crate::clock::{Clock, SystemClock};
use std::{sync::Arc, time::Duration};
use tokio::{sync::watch, time::sleep};

/// Default heartbeat interval.
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(60);

/// Uptime monitor settings.
#[derive(Debug, Clone, Default)]
pub struct Config {
    pub enabled: bool,
    pub push_url: String,
    pub interval_seconds: u64,
}
impl Config {
    /// Resolved heartbeat interval.
    pub fn interval(&self) -> Duration {
        if self.interval_seconds == 0 {
            DEFAULT_INTERVAL
        } else {
            Duration::from_secs(self.interval_seconds)
        }
    }
    /// Whether enabled monitor has a nonempty push URL.
    pub fn configured(&self) -> bool {
        self.enabled && !self.push_url.trim().is_empty()
    }
}

/// Pushes heartbeat state to a monitor.
#[async_trait::async_trait]
pub trait Pusher: Send + Sync {
    /// Sends status and optional note.
    async fn push(&self, status: &str, msg: &str) -> Result<(), String>;
}

/// HTTP pusher for Uptime Kuma-compatible endpoints.
pub struct HttpPusher {
    pub url: String,
    pub client: reqwest::Client,
}
#[async_trait::async_trait]
impl Pusher for HttpPusher {
    async fn push(&self, status: &str, msg: &str) -> Result<(), String> {
        let mut base = self.url.trim().trim_end_matches('/').to_owned();
        if let Some((head, tail)) = base.rsplit_once('/')
            && (tail == "up" || tail == "down")
        {
            base = head.to_owned();
        }
        if base.is_empty() {
            return Err("uptime: empty push URL".into());
        }
        let mut url = format!("{}/{}", base, status.trim());
        if !msg.is_empty() {
            url.push_str("?msg=");
            url.push_str(&urlencoding::encode(msg));
        }
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!("uptime: push status {}", response.status()));
        }
        Ok(())
    }
}

/// Heartbeat loop. Config is sampled each tick, with one interval before first push.
pub struct Loop {
    pub clock: Arc<dyn Clock>,
    pub config: Arc<dyn Fn() -> Config + Send + Sync>,
    pub pusher: Arc<dyn Fn() -> Option<Arc<dyn Pusher>> + Send + Sync>,
}
impl Default for Loop {
    fn default() -> Self {
        Self {
            clock: Arc::new(SystemClock),
            config: Arc::new(Config::default),
            pusher: Arc::new(|| None),
        }
    }
}
impl Loop {
    /// Creates loop with refreshed configuration and lazy pusher factory.
    pub fn new(
        config: Arc<dyn Fn() -> Config + Send + Sync>,
        pusher: Arc<dyn Fn() -> Option<Arc<dyn Pusher>> + Send + Sync>,
    ) -> Self {
        Self {
            clock: Arc::new(SystemClock),
            config,
            pusher,
        }
    }
    /// Runs until shutdown, reading settings at each heartbeat tick.
    pub async fn run(&self, mut shutdown: watch::Receiver<bool>) {
        while !*shutdown.borrow() {
            let config = (self.config)();
            tokio::select! { _ = sleep(config.interval()) => {}, changed = shutdown.changed() => if changed.is_err() || *shutdown.borrow() { return; } }
            let config = (self.config)();
            if config.configured()
                && let Some(pusher) = (self.pusher)()
            {
                let _ = pusher.push("up", "").await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    struct TestPusher(AtomicUsize, bool);
    #[async_trait::async_trait]
    impl Pusher for TestPusher {
        async fn push(&self, status: &str, _: &str) -> Result<(), String> {
            assert_eq!(status, "up");
            self.0.fetch_add(1, Ordering::SeqCst);
            if self.1 {
                Err("failure".into())
            } else {
                Ok(())
            }
        }
    }
    #[test]
    fn config_defaults_and_configured_values() {
        assert_eq!(Config::default().interval(), DEFAULT_INTERVAL);
        assert!(
            !Config {
                enabled: true,
                push_url: " ".into(),
                ..Config::default()
            }
            .configured()
        );
        assert!(
            Config {
                enabled: true,
                push_url: "https://monitor/token".into(),
                ..Config::default()
            }
            .configured()
        );
    }
    #[tokio::test]
    async fn loop_reads_config_and_survives_push_errors() {
        let enabled = Arc::new(AtomicBool::new(false));
        let p = Arc::new(TestPusher(AtomicUsize::new(0), true));
        let e = enabled.clone();
        let pp = p.clone();
        let loop_ = Loop::new(
            Arc::new(move || Config {
                enabled: e.load(Ordering::SeqCst),
                push_url: "https://monitor/token".into(),
                interval_seconds: 1,
            }),
            Arc::new(move || Some(pp.clone() as Arc<dyn Pusher>)),
        );
        let (tx, rx) = watch::channel(false);
        let task = tokio::spawn(async move { loop_.run(rx).await });
        enabled.store(true, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(3), async {
            while p.0.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(20)).await
            }
        })
        .await
        .unwrap();
        tx.send(true).unwrap();
        task.await.unwrap();
    }
    #[tokio::test]
    async fn http_pusher_appends_path_and_escapes_message() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut b = [0u8; 1024];
            let n = stream.read(&mut b).await.unwrap();
            let request = String::from_utf8_lossy(&b[..n]);
            let path = request.lines().next().unwrap().to_owned();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .await
                .unwrap();
            path
        });
        let p = HttpPusher {
            url: format!("http://{address}/token/up/"),
            client: reqwest::Client::new(),
        };
        p.push("up", "disk full\nretry").await.unwrap();
        let path = server.await.unwrap();
        assert!(path.contains("/token/up?msg=disk%20full%0Aretry"), "{path}");
    }
}
