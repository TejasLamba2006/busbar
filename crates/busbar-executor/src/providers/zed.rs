//! Zed Cloud executor (Go `zed*.go`): two-stage auth, the Zed envelope around the provider-native
//! body, and the JSONL reply translated to the client's wire format as it streams.

use async_trait::async_trait;
use busbar_core::Result;

use crate::{ExecRequest, ExecResponse, Executor};

mod auth;
mod exec;
mod model;
mod net;
mod relay;
mod request;
mod response;
mod stream;
#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod test_server;
#[cfg(test)]
mod tests;

pub use model::ZedModel;

pub struct ZedExecutor;

/// Go `ZedFetchModels`: the models one account may use, behind a freshly minted (or cached) LLM
/// token. `base_url` is the connection's Zed base URL (its host is the account/model API origin).
pub async fn fetch_zed_models(
    base_url: &str,
    access_token: &str,
    user_id: &str,
    organization_id: &str,
    system_id: &str,
    proxy_url: Option<String>,
    allow_private: bool,
) -> Result<Vec<ZedModel>> {
    let origin = if base_url.trim().is_empty() {
        auth::DEFAULT_ORIGIN.to_owned()
    } else {
        exec::origin_of(base_url)
    };
    let net = net::Net::with(origin, proxy_url, allow_private);
    let creds = auth::Creds {
        access_token: access_token.to_owned(),
        user_id: user_id.to_owned(),
        organization_id: organization_id.to_owned(),
        system_id: system_id.to_owned(),
    };
    model::fetch_models(&net, &creds).await
}

#[async_trait]
impl Executor for ZedExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        exec::run(req).await
    }
}
