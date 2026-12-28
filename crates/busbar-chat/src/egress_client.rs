//! The chat state's way to a connection's client; the client and the relay wire shape live in
//! [`busbar_executor::relay`] so executors below this crate share them.

pub use busbar_executor::relay::{Dial, EgressClient, relay_hop};

use crate::{ChatState, egress::Route};

impl ChatState {
    /// The client a call to `target_url` made for a connection leaves by, from the route its
    /// egress resolved to. A relay is dialled in place of the target, so the SSRF pin is taken
    /// on the relay's own address.
    pub async fn egress_client(
        &self,
        route: &Route,
        target_url: &str,
        allow_private: bool,
    ) -> busbar_core::Result<EgressClient> {
        let (proxy, relay, dialled) = match route {
            Route::Direct => (None, None, target_url),
            Route::Proxy { url, .. } => (Some(url.as_str()), None, target_url),
            Route::Relay { url } => (None, Some(url.clone()), url.as_str()),
        };
        let client = self
            .http_pool
            .client(proxy, "rustls", dialled, allow_private)
            .await?;
        Ok(EgressClient::new((*client).clone(), relay))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use busbar_db::{Db, repo::Repo, schema::ensure_core_schema};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    /// A loopback HTTP server that records the head of the last request and answers 200.
    async fn recording_server() -> (String, Arc<Mutex<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(String::new()));
        let record = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buffer = vec![0; 8192];
                let read = stream.read(&mut buffer).await.unwrap_or(0);
                *record.lock().unwrap() = String::from_utf8_lossy(&buffer[..read]).to_lowercase();
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")
                    .await;
            }
        });
        (url, seen)
    }

    fn state() -> (tempfile::TempDir, ChatState) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path().join("egress.sqlite")).unwrap();
        ensure_core_schema(&db).unwrap();
        let repo = Arc::new(Repo::new(db.clone()));
        (dir, ChatState::new(db, repo))
    }

    #[tokio::test]
    async fn proxy_route_sends_the_request_through_the_proxy() {
        let (_dir, state) = state();
        let (proxy, seen) = recording_server().await;
        let route = Route::Proxy { url: proxy, strict: false };
        let client = state
            .egress_client(&route, "http://provider.invalid/ping", false)
            .await
            .unwrap();
        client.get("http://provider.invalid/ping").send().await.unwrap();
        let head = seen.lock().unwrap().clone();
        assert!(head.starts_with("get http://provider.invalid/ping http/1.1"), "{head}");
    }

    #[tokio::test]
    async fn relay_route_sends_the_request_to_the_relay_naming_the_target() {
        let (_dir, state) = state();
        let (relay, seen) = recording_server().await;
        let route = Route::Relay { url: relay };
        let client = state
            .egress_client(&route, "http://provider.invalid/v1/ping?a=1", true)
            .await
            .unwrap();
        client.get("http://provider.invalid/v1/ping?a=1").send().await.unwrap();
        let head = seen.lock().unwrap().clone();
        assert!(head.starts_with("get / http/1.1"), "{head}");
        assert!(head.contains("x-relay-target: http://provider.invalid"), "{head}");
        assert!(head.contains("x-relay-path: /v1/ping?a=1"), "{head}");
    }

    #[tokio::test]
    async fn direct_route_leaves_the_request_untouched() {
        let (_dir, state) = state();
        let (origin, seen) = recording_server().await;
        let client = state
            .egress_client(&Route::Direct, &origin, true)
            .await
            .unwrap();
        client.get(format!("{origin}/ping")).send().await.unwrap();
        let head = seen.lock().unwrap().clone();
        assert!(head.starts_with("get /ping http/1.1"), "{head}");
        assert!(!head.contains("x-relay-target"), "{head}");
    }
}
