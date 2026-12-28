//! Upstream provider executors. Port of `internal/proxy/executor` and `internal/proxy`
//! (9router-go). An executor takes a fully resolved [`ExecRequest`] (connection already
//! chosen, body already in the provider's wire format), talks to the upstream and returns
//! an [`ExecResponse`] whose stream body is already in the *client's* wire format.
//!
//! Contract (stable; other crates code against it):
//! * Any upstream HTTP status yields `Ok(ExecResponse)`; only transport-level failure
//!   (connect/TLS/timeout/stall/protocol) is `Err`. The chat layer classifies statuses.
//! * Non-2xx bodies are fully buffered into [`ExecBody::Buffered`] (bounded).
//! * Streaming bodies never buffer the whole stream; every yielded chunk is one or more
//!   complete SSE frames, flushed as soon as it is available.
//! * Usage and time-to-first-token are reported through [`ExecMetrics`] (shared, lock-free reads).
//!   Executors translate the request from `client_format` to the selected upstream format; upstream
//!   HTTP status codes remain visible in `ExecResponse` for the chat layer to classify.

pub mod acp;
mod anti_flaky;
mod antigravity429;
pub mod aws;
mod aws_profile;
mod cache_hit_aliases;
mod claude_decloak;
pub mod claude_messages;
mod claude_wire;
mod client_wire;
mod codex_bootstrap;
mod completion;
mod connect_budget;
mod credential_persist;
mod deterministic_body;
pub mod egress;
mod error_banner;
mod executors;
mod forced_sse;
mod gemini_lane;
mod gemini_stores;
#[cfg(test)]
mod busbar_tests;
#[cfg(test)]
mod go_tests;
#[cfg(test)]
mod ports_execc;
mod gzip;
mod gzip_request;
mod header_quota_capture;
mod json_number;
mod lease;
mod length_continuation;
mod lenient_json;
mod marshal_stable;
pub mod mcodelease;
mod model_path;
mod openai_normalize;
mod openai_response;
mod outbound_filter;
mod output_budget;
mod peek;
mod pool;
mod providers;
mod proxy;
pub mod proxy_log;
mod recovery;
mod registry;
pub mod relay;
mod responses_body;
mod responses_bridge;
mod retry;
pub mod sse_copy;
pub mod sse_error;
pub mod sse_frame_boundary;
pub mod sse_heartbeat;
pub mod sse_inband;
pub mod sse_responses_keepalive;
pub mod sse_terminal;
pub mod sse_toolcall;
mod ssrf;
mod stall;
mod stream_peeker;
#[cfg(test)]
mod tests;
mod transform_reasoning;
mod types;
mod usage_estimate;
mod zero_content;

pub use anti_flaky::{
    FlakyReason, flaky_failure_body, flaky_response_reason, is_degenerate_response,
    is_flaky_failure, is_flaky_response, with_zero_content_probe, zero_content_probe,
};
pub use claude_decloak::{
    CC_DECOY_TOOLS, ClaudeStreamDecloaker, DecloakedEvent, decloak_claude_response_body,
    decloak_claude_response_value,
};
pub use claude_wire::{ClaudeFinalizer, ClaudeFinish, with_claude_finalizer};
pub use completion::empty_success_error;
pub use gemini_lane::GEMINI_SAFETY_KEY;
pub use outbound_filter::{filter_chat_body, flatten_tool_history, strip_tools_for_non_tool_model};
pub use executors::{ClaudeExecutor, GeminiExecutor, OpenAiExecutor, ResponsesExecutor, Unported};
pub use providers::qoder_catalog::refresh_qoder_catalog;
pub use providers::opencode::identity::stable_session_id as stable_opencode_session_id;
pub use providers::opencode_hosted_web::{WebTools, set_web_tools, web_tools};
pub use providers::deepseek::downgrade_forced_tool_choice;
pub use transform_reasoning::inject_reasoning_content_into;
pub use zero_content::is_zero_content_response;
/// Sends one un-translated Gemini stream hop for the chat-layer continuation follower.
pub async fn gemini_stream_hop(
    req: ExecRequest,
    continuation_token: Option<String>,
) -> busbar_core::Result<ExecResponse> {
    use futures::StreamExt;
    use busbar_providers::registry::ProviderFormat;
    use std::sync::Arc;

    let project = crate::gemini_lane::project_id(&req).unwrap_or_default();
    let client = shared_http_pool()
        .egress_client(
            req.proxy_url.as_deref(),
            "rustls",
            &req.upstream.url,
            &req.conn_data,
        )
        .await?;
    let call = crate::gemini_lane::GeminiCall {
        base_url: &req.upstream.url,
        cli: req.upstream.format == ProviderFormat::GeminiCli,
        api_key: &req.credential,
        stream: true,
        project_id: &project,
        model: &req.model,
        api_key_id: &req.api_key_id,
        session_id: if req.session_id.is_empty() {
            &req.connection_id
        } else {
            &req.session_id
        },
        connection_id: &req.connection_id,
        header_overrides: &req.upstream.headers,
        max_429_attempts: crate::antigravity429::attempt_budget(),
        header_timeout: crate::pool::response_header_timeout(),
        safety: crate::gemini_lane::safety_requested(&req.conn_data),
    };
    let body = req.body.clone();
    let outcome = match continuation_token {
        Some(token) => {
            crate::gemini_lane::forward_gemini_continuation(&client, &call, &body, &token).await
        }
        None => crate::gemini_lane::forward_gemini(&client, &call, &body).await,
    };
    let (response, _) = match outcome {
        Ok(response) => response,
        Err(crate::gemini_lane::LaneError::Upstream(failure)) => {
            return Ok(ExecResponse {
                status: failure.status,
                headers: failure.headers,
                body: ExecBody::Buffered(failure.body),
                metrics: Arc::new(ExecMetrics::default()),
            });
        }
        Err(crate::gemini_lane::LaneError::Transient(message)) => {
            return Err(busbar_core::Error::Upstream {
                status: 502,
                body: message,
            });
        }
        Err(crate::gemini_lane::LaneError::Failed(error)) => return Err(error),
    };
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let body =
        ExecBody::Stream(Box::pin(response.bytes_stream().map(|chunk| {
            chunk.map_err(|error| busbar_core::Error::Transport(error.to_string()))
        })));
    Ok(ExecResponse {
        status,
        headers,
        body,
        metrics: Arc::new(ExecMetrics::default()),
    })
}
/// Go `SetThoughtSignaturePersistence`: attaches (or with `None` detaches) the disk tier of the
/// Gemini thought-signature store the request and response translators share.
pub fn set_thought_signature_persistence(
    persister: Option<std::sync::Arc<dyn busbar_translator::shared::signature_store::SignaturePersister>>,
) {
    gemini_stores::GEMINI_STORES.set_persistence(persister);
}
/// The thought-signature and tool-name memory the envelope lane's translators share.
pub fn gemini_stores() -> &'static dyn busbar_translator::gemini::stores::GeminiStores {
    &gemini_stores::GEMINI_STORES
}
/// The conversation namespace the envelope lane reads and writes signatures under.
pub fn lane_session(req: &ExecRequest) -> &str {
    gemini_lane::lane_session(req)
}
/// Lands every thought-signature write still queued; call before the process exits.
pub fn flush_thought_signature_writes() {
    gemini_stores::GEMINI_STORES.flush();
}
pub use credential_persist::{CredentialPersister, set_credential_persister};
pub use lease::{Lease, LeaseGuard, LeaseStore, lease_key, lease_store, set_lease_store};
pub use peek::peek_first_stream_event;
pub use pool::{HttpPool, shared_http_pool};
pub use providers::codex::CodexExecutor;
pub use providers::free_pi::free_pi_session_id;
pub use providers::free_pi::is_ads_required as is_free_pi_ads_required;
pub use providers::free_pi::is_conversation_ownership_refusal as is_free_pi_ownership_refusal;
pub use providers::custom_json::CustomJsonExecutor;
pub use providers::deepseek_web::client::flush_session_deletes as flush_deepseek_web_session_deletes;
pub use providers::deepseek_web::stealth::probe_headers as deepseek_web_probe_headers;
pub use providers::gemini_web::rotation as gemini_web_rotation;
pub use providers::freebuff::{ModelSwitch as FreebuffModelSwitch, switch_model as switch_freebuff_model};
pub use providers::{
    deepseek::DeepseekExecutor, deepseek_web::DeepseekWebExecutor, gemini_web::GeminiWebExecutor,
    grok_cli::GrokCliExecutor, grok_web::GrokWebExecutor, kimi::KimiExecutor, kiro::KiroExecutor,
    minimax_code::MinimaxCodeExecutor, mistral::MistralExecutor, muse::MuseExecutor,
    nvidia::NvidiaExecutor, opendesign::OpenDesignExecutor, perplexity_web::PerplexityWebExecutor,
    zai::ZaiExecutor, zcode::ZcodeExecutor,
};
pub use providers::bedrock::{BedrockAccess, bedrock_access, list_inference_profiles};
pub use providers::grok_web::{GrokMediaResult, MediaJob};
pub use providers::{qoder_cosy, qoder_endpoints};
pub use providers::kiro::{kiro_identity_headers, kiro_machine_id};
pub use providers::qoder_catalog::{fetch_qoder_account_models, qoder_model_list_url};
pub use providers::zed::{ZedModel, fetch_zed_models};
pub use providers::qoder_aliases::advertised_id as qoder_advertised_id;
pub use proxy::{STRICT_PROXY_REQUIRED, upstream_error_text};
pub use recovery::HoldbackBuffer;
pub use registry::executor_for;
pub use client_wire::fit_client_wire;
pub use responses_bridge::{chat_request_to_responses, responses_to_chat};
pub use retry::{RetryPolicyOverride, with_retry_policy, with_seat_budget};
pub use types::*;
