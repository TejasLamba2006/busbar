use async_trait::async_trait;
use busbar_core::Result;

use crate::{ExecRequest, ExecResponse, Executor, OpenAiExecutor};

pub struct GlmCnExecutor;

#[async_trait]
impl Executor for GlmCnExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        OpenAiExecutor.execute(req).await
    }
}
