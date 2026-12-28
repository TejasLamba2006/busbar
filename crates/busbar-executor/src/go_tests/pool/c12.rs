//! Batch of ported Go tests: `internal/proxy/oauth` autoclaw, background (kiro), chatgpt, cline,
//! cursor, dedup and dpop tests. They check the OAuth refresher, which lives in `busbar-oauth` (a crate
//! that depends on this one), so they are ported there: `busbar-oauth/src/go_tests/c12.rs`,
//! `background_go_tests.rs` and `dpop_go_tests.rs`.
