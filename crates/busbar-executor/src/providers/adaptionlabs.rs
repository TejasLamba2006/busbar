//! Adaption Labs responses executor: forwards the Responses body to `/api/v1/responses`.
use async_trait::async_trait;
use busbar_core::Result;
use crate::{ExecRequest, ExecResponse, Executor, OpenAiExecutor};
/// The upstream speaks OpenAI Responses only, so a Chat or Messages client body is
/// translated before `OpenAiExecutor` sends it; a Responses client passes through.
pub struct AdaptionLabsExecutor;
#[async_trait]
impl Executor for AdaptionLabsExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        if req.body.get("input").is_none() {
            let chat = if req.client_format == busbar_core::ClientFormat::Claude {
                busbar_translator::claude::translate_claude_to_openai_request_for(
                    &req.body,
                    &req.provider,
                    &req.model,
                )
            } else {
                req.body.clone()
            };
            req.body = crate::chat_request_to_responses(
                &crate::openai_response::normalize_responses_tool_history(&chat),
            );
        }
        OpenAiExecutor.execute(req).await
    }
}
