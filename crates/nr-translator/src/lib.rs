//! Wire-format translation between OpenAI Chat, OpenAI Responses, Anthropic
//! Messages and the Gemini family. Port of `internal/translator` (9router-go).
//!
//! Conventions (all submodules MUST follow them):
//! * Requests/non-stream responses are pure functions over `serde_json::Value`.
//! * Stream translation is a stateful [`StreamTranslator`] fed one upstream SSE
//!   event at a time; it returns the downstream events to emit.
//! * No I/O, no async, no global mutable state except explicit, documented stores.

pub mod claude; // OpenAI Chat <-> Anthropic Messages (+ shared helpers in `shared`)
pub mod gemini; // Gemini / gemini-cli / antigravity / kiro request+response+stream
pub mod responses; // OpenAI Responses <-> Chat
pub mod shared; // tool schema, sanitize, json repair, tool-call helpers
pub mod stream;
pub mod thinking; // reasoning/thinking level mapping across providers (internal/thinking, jsonfence)

pub use stream::StreamTranslator;
