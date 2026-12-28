use async_trait::async_trait;
use busbar_core::Error;
use serde_json::{Map, Value};

#[derive(Clone, Debug, Default)]
pub struct RefreshedToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Option<i64>,
    pub extra: Map<String, Value>,
}

#[async_trait]
pub trait TokenRefresher: Send + Sync {
    async fn refresh(
        &self,
        provider: &str,
        connection: &Map<String, Value>,
    ) -> Result<RefreshedToken, Error>;

    /// A refresh after the upstream rejected the current token (Go `Params.Force`): never answered
    /// from a refresh that finished moments ago.
    async fn refresh_forced(
        &self,
        provider: &str,
        connection: &Map<String, Value>,
    ) -> Result<RefreshedToken, Error> {
        self.refresh(provider, connection).await
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NoRefresher;

#[async_trait]
impl TokenRefresher for NoRefresher {
    async fn refresh(
        &self,
        _provider: &str,
        _connection: &Map<String, Value>,
    ) -> Result<RefreshedToken, Error> {
        Err(Error::Internal("oauth refresh not configured".into()))
    }
}
