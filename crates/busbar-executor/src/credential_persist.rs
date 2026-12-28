//! Write-back of credentials an executor rotated during a request (Go `Request.PersistCredentials`).
//! AutoClaw's identity gateway rotates the refresh token on every refresh; the consumed token left
//! on the connection row would break the next request. The server installs the connection-store
//! backend with [`set_credential_persister`]; without one nothing is written back, like a Go
//! `Request` with a nil `PersistCredentials`.

use std::sync::Arc;

use async_trait::async_trait;
use busbar_core::Result;
use parking_lot::RwLock;

#[async_trait]
pub trait CredentialPersister: Send + Sync {
    /// Stores the access and refresh token an upstream just issued for `connection_id`.
    async fn persist(&self, connection_id: &str, access_token: &str, refresh_token: &str) -> Result<()>;
}

static GLOBAL: RwLock<Option<Arc<dyn CredentialPersister>>> = RwLock::new(None);

/// Installs (or with `None` removes) the process-wide persister.
pub fn set_credential_persister(persister: Option<Arc<dyn CredentialPersister>>) {
    *GLOBAL.write() = persister;
}

pub(crate) fn credential_persister() -> Option<Arc<dyn CredentialPersister>> {
    GLOBAL.read().clone()
}
