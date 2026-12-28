use async_trait::async_trait;
use busbar_core::Result;

use crate::{ExecRequest, ExecResponse, Executor, OpenAiExecutor};

pub struct ZaiExecutor;

#[async_trait]
impl Executor for ZaiExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        OpenAiExecutor.execute(req).await
    }
}
