//! Go `internal/handlers/chat` `proxy_*_test.go`, `noproxy_dial_test.go` and
//! `noauth_proxy_test.go`, ported (marker comments name each Go test).

#[path = "../common/mod.rs"]
mod common;

mod cooldown;
mod egress;
mod rotation;
mod walk;

use common::Fixture;
use busbar_db::SqlExt;
use tokio::sync::{Mutex, MutexGuard};

static SERIAL: Mutex<()> = Mutex::const_new(());

/// Cooldowns and rotation cursors are process-global, as in Go; the tests that touch them run one
/// at a time and start from a clean slate.
pub fn serial() -> MutexGuard<'static, ()> {
    let guard = SERIAL.blocking_lock();
    busbar_chat::proxy_pool::reset_proxy_cooldowns();
    guard
}

/// [`serial`] for `#[tokio::test]` bodies, where a blocking lock would panic.
pub async fn serial_async() -> MutexGuard<'static, ()> {
    let guard = SERIAL.lock().await;
    busbar_chat::proxy_pool::reset_proxy_cooldowns();
    guard
}

/// Inserts one pool row the way the dashboard stores it (`data` is the blob verbatim).
pub fn insert_pool(f: &Fixture, id: &str, data: &str, active: bool, created: &str) {
    let (id, data, created) = (id.to_owned(), data.to_owned(), created.to_owned());
    f.db
        .with(move |c| {
            c.execute(
                "INSERT INTO proxyPools (id, isActive, testStatus, data, createdAt, updatedAt) VALUES (?, ?, 'unknown', ?, ?, ?)",
                rusqlite::params![id, i64::from(active), data, created, created],
            )
            .db()
        })
        .expect("insert pool");
}

/// One active pool of `urls`, typed `pool_type`.
pub fn insert_pool_urls(f: &Fixture, id: &str, name: &str, pool_type: &str, urls: &[&str]) {
    let data = serde_json::json!({
        "name": name, "urls": urls, "type": pool_type, "strategy": "round-robin"
    });
    insert_pool(f, id, &data.to_string(), true, "2026-07-18T00:00:00Z");
}

/// A fresh active pool through the repo, `n` of them with distinct names.
pub fn insert_pools(f: &Fixture, n: usize) -> Vec<String> {
    (0..n)
        .map(|index| {
            let created = f
                .repo
                .insert_proxy_pool_data(&busbar_db::repo::ProxyPoolData {
                    name: format!("pool-{}", (b'a' + index as u8) as char),
                    proxy_url: "http://172.17.0.1:8001".into(),
                    no_proxy: String::new(),
                    r#type: "http".into(),
                    strict_proxy: false,
                    last_tested_at: None,
                    last_error: None,
                    is_active: None,
                })
                .expect("insert pool");
            created["id"].as_str().expect("pool id").to_owned()
        })
        .collect()
}
