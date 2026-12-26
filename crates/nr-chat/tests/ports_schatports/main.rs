//! Ports of Go `internal/handlers/chat` tests whose file names start with a, b or c.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

#[path = "../common/mod.rs"]
mod common;
mod util;

mod chat_basic;
mod codex_quota;
mod antigravity_quota;
mod context_headers;
