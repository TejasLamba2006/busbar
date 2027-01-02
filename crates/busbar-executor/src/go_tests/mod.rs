//! Ports of the provider-independent Go tests of `internal/proxy` and `internal/proxy/executor`.
//! Each test carries a `// go: <file>::<Test>` marker for `scripts/go_test_inventory.py`.

mod claude_decloak;
mod claude_messages;
mod claude_stream;
mod unwired_parity;
mod empty_success;
pub(crate) mod exec;
mod exec1_autoclaw;
mod exec1_egress;
pub(crate) mod exec1_kiro;
mod exec1_wire;
mod exec1b_acp_bridge;
mod exec1b_acp_client;
mod exec1b_sse_boundary;
mod exec1b_stream;
mod exec1b_stream_peeker;
mod exec2_codex;
mod gemini_lane;
mod lpexecb;
mod opencode_lane;
mod parity_forced_sse;
mod pool;
mod qoder_forward;
mod relay_lanes;
mod qoder_support;
mod qoder_units;
mod sexecb;
mod small_stream_recovery;
mod sse;
mod sse_inband;
mod sse_misc;
mod stream_contract;
mod stream_defects;
mod stream_live;
pub(crate) mod support;
