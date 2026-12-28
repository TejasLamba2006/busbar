//! Ports of the Go `internal/integration` suite (SServerA slice): the real router over a private
//! database, loopback fake upstreams.
#[path = "../it/common.rs"]
mod common;

mod admin;
mod combo_presets;
mod console;
mod free_pi;
mod guardrails;
mod media;
mod metrics;
mod provider;
mod proxy;
mod retry;
mod savers;
mod smart_combo;
mod thinking;
mod util;
mod wire;
mod wire_providers;
