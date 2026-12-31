//! OpenAI Chat and Anthropic Messages translation.

mod blocks;
mod cache_control;
pub mod cost;
mod request;
mod request_system_turns;
mod request_toolcalls;
mod request_utils;
mod response;
mod response_usage;
mod sanitize;
mod signature;
mod stream;
mod structured;
pub mod thinking_store;
mod trailing;
mod types;
pub mod usage;

pub use blocks::{is_contentful_block, is_contentful_content, tool_result_is_error};
pub use cache_control::{anchor_claude_cache, anchor_converted_cache, last_cacheable_tool_index};
pub use cost::{CostBreakdown, CostEstimator, PricingSeed, PricingTokens};
pub use request::{
    preserves_claude_cache_control, preserves_openrouter_anthropic_cache_control,
    translate_claude_to_openai_request, translate_claude_to_openai_request_for,
    translate_openai_to_claude_request,
};
pub use request_system_turns::{lift_mid_array_system_turns, should_use_mid_conversation_system};
pub use request_toolcalls::prepare_request as prepare_claude_request;
pub use request_utils::{cap_cache_control, default_tool_types, drop_claude_code_identity};
pub use response::{
    translate_claude_response_to_openai, translate_openai_response_to_claude,
    translate_openai_response_to_claude_for, translate_openai_response_to_claude_priced,
};
pub use response_usage::accumulate_claude_stream_usage;
pub use sanitize::{
    ensure_trailing_user_turn as ensure_sanitized_trailing_user_turn,
    is_adaptive_thinking_unsupported, sanitize_request, sanitize_request_for_model,
    sanitize_tool_id,
};
pub use signature::{has_claude_signature_prefix, is_valid_claude_signature};
pub use stream::{ClaudeToOpenAiStream, OpenAiToClaudeStream};
pub use structured::carry_structured_output;
pub use thinking_store::{ClaudeThinkingSegment, ClaudeThinkingStore};
pub use trailing::ensure_trailing_user_turn;
pub use trailing::{drop_non_contentful_messages, intentional_prefill};
pub use usage::{claude_usage_to_openai, parse_claude_usage, parse_openai_usage};
