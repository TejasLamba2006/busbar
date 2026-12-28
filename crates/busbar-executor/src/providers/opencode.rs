use async_trait::async_trait;
use busbar_core::Result;

use crate::{ExecRequest, ExecResponse, Executor};

#[path = "opencode_identity.rs"]
pub mod identity;
#[cfg(test)]
#[path = "opencode_identity_go_test.rs"]
mod opencode_identity_go_test;

pub struct OpenCodeExecutor;

#[async_trait]
impl Executor for OpenCodeExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        super::opencode_forward::execute(req).await
    }
}
