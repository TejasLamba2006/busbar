//! Go `internal/handlers/chat` tests `d*` to `l*`, ported (marker comments name each Go test).

#[path = "../common/mod.rs"]
mod common;

mod support;

mod account_flow;
mod deprecation;
mod direct_routes;
mod egress;
