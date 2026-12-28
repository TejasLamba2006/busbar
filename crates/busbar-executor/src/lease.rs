//! Cross-process lease backend used by executors that coordinate upstream sessions
//! (free-pi, freebuff). Port of Go `executor.LeaseStore`; the server wires an
//! `upstream_leases`-backed implementation with [`set_lease_store`]. No store means
//! single-process mode, exactly like Go's nil `Request.Leases`.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use busbar_core::Result;
use parking_lot::RwLock;
use sha2::{Digest, Sha256};

pub const LEASE_SCOPE_FREEBUFF_SESSION: &str = "freebuff-session";
pub const LEASE_SCOPE_FREE_PI_SESSION: &str = "free-pi-session";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub scope: String,
    pub key: String,
    pub value: String,
    pub expires_at: SystemTime,
}

#[async_trait]
pub trait LeaseStore: Send + Sync {
    /// A live (unexpired) lease, or `None`.
    async fn read_lease(&self, scope: &str, key: &str) -> Result<Option<Lease>>;
    /// Claim `(scope, key)` for `ttl` when absent or expired; `false` when a live holder owns it.
    async fn acquire_lease(
        &self,
        scope: &str,
        key: &str,
        value: &str,
        ttl: Duration,
    ) -> Result<bool>;
    /// Release only when the stored holder value matches.
    async fn release_lease(&self, scope: &str, key: &str, value: &str) -> Result<()>;
}

static GLOBAL_STORE: RwLock<Option<Arc<dyn LeaseStore>>> = RwLock::new(None);

/// Install the process-wide backend consulted by executors built through the registry.
pub fn set_lease_store(store: Option<Arc<dyn LeaseStore>>) {
    *GLOBAL_STORE.write() = store;
}

pub fn lease_store() -> Option<Arc<dyn LeaseStore>> {
    GLOBAL_STORE.read().clone()
}

/// `sha256(parts joined with "::")` in lowercase hex; matches Go `db.LeaseKey`.
pub fn lease_key(parts: &[&str]) -> String {
    hex::encode(Sha256::digest(parts.join("::").as_bytes()))
}

/// Holds a claimed lease and releases it exactly once. Dropping an unreleased guard
/// (an abandoned stream) releases in the background.
pub struct LeaseGuard {
    store: Arc<dyn LeaseStore>,
    scope: &'static str,
    key: String,
    value: String,
    released: bool,
}

impl LeaseGuard {
    pub fn new(
        store: Arc<dyn LeaseStore>,
        scope: &'static str,
        key: String,
        value: String,
    ) -> Self {
        Self {
            store,
            scope,
            key,
            value,
            released: false,
        }
    }

    pub async fn release(mut self) {
        self.released = true;
        let _ = self
            .store
            .release_lease(self.scope, &self.key, &self.value)
            .await;
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (store, scope, key, value) = (
            self.store.clone(),
            self.scope,
            std::mem::take(&mut self.key),
            std::mem::take(&mut self.value),
        );
        handle.spawn(async move {
            let _ = store.release_lease(scope, &key, &value).await;
        });
    }
}

#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use parking_lot::Mutex;

    /// In-memory store: `holder` is what `read_lease` reports; counters prove
    /// whether a path touched the coordination layer.
    #[derive(Default)]
    pub struct FakeLeaseStore {
        inner: Mutex<Inner>,
    }

    #[derive(Default)]
    struct Inner {
        holder: String,
        expires: Option<SystemTime>,
        acquire_calls: usize,
        release_calls: usize,
        acquired_by: Vec<String>,
        acquire_ttls: Vec<Duration>,
    }

    impl FakeLeaseStore {
        pub fn with_holder(holder: &str) -> Self {
            let store = Self::default();
            store.inner.lock().holder = holder.into();
            store
        }
        pub fn snapshot(&self) -> (String, usize, usize) {
            let inner = self.inner.lock();
            (
                inner.holder.clone(),
                inner.acquire_calls,
                inner.release_calls,
            )
        }
        pub fn acquired_by(&self) -> Vec<String> {
            self.inner.lock().acquired_by.clone()
        }
        pub fn acquire_ttls(&self) -> Vec<Duration> {
            self.inner.lock().acquire_ttls.clone()
        }
    }

    #[async_trait]
    impl LeaseStore for FakeLeaseStore {
        async fn read_lease(&self, scope: &str, key: &str) -> Result<Option<Lease>> {
            let inner = self.inner.lock();
            if inner.holder.is_empty() {
                return Ok(None);
            }
            Ok(Some(Lease {
                scope: scope.into(),
                key: key.into(),
                value: inner.holder.clone(),
                expires_at: inner
                    .expires
                    .unwrap_or_else(|| SystemTime::now() + Duration::from_secs(60)),
            }))
        }
        async fn acquire_lease(
            &self,
            _scope: &str,
            _key: &str,
            value: &str,
            ttl: Duration,
        ) -> Result<bool> {
            let mut inner = self.inner.lock();
            inner.acquire_calls += 1;
            inner.acquired_by.push(value.into());
            inner.acquire_ttls.push(ttl);
            if !inner.holder.is_empty() && inner.holder != value {
                return Ok(false);
            }
            inner.holder = value.into();
            inner.expires = Some(SystemTime::now() + ttl);
            Ok(true)
        }
        async fn release_lease(&self, _scope: &str, _key: &str, value: &str) -> Result<()> {
            let mut inner = self.inner.lock();
            inner.release_calls += 1;
            if inner.holder == value {
                inner.holder.clear();
            }
            Ok(())
        }
    }
}
