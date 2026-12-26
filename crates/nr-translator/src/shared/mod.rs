//! Helpers shared by wire-format translators.

pub mod cache_write;
pub mod content_strip;
pub mod fingerprint;
pub mod image_prefetch;
pub mod openai_filter;
mod stores;
pub mod tool_dedupe;
pub mod tool_fit;
pub mod tool_schema;
pub mod tools;

pub mod dsml;
pub mod json_repair;
pub mod lenient_json;
pub mod response_content;
pub mod response_usage;
pub mod sanitize;
pub mod schema;
pub mod signature_store;
pub mod tool_arg_buffer;
pub mod tool_name_store;

pub use stores::{ClaudeToolNameStore, ThoughtSignatureStore};
pub use tool_dedupe::dedupe_claude_mcp_tools;
pub use tool_dedupe::dedupe_tools_deepseek;
pub use tool_fit::{fit_names_in_map, fit_tool_names_for_provider};
pub use tools::{add_missing_tool_responses, dedupe_tool_calls, ensure_tool_call_ids, tool_fits};
