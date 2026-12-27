//! Shared primitives for every `nr-*` crate: error type, wire formats,
//! SSE framing and runtime paths. Keep this crate dependency-light; anything
//! domain specific (DB rows, provider catalog, executors) lives in its own crate.

pub mod atomicfile;
pub mod changelogfrag;
pub mod config;
pub mod error;
pub mod format;
pub mod log;
pub mod outbound_proxy;
pub mod platform;
pub mod sse;
pub mod time;
pub mod traces;
pub mod usage;

pub use error::{Error, Result};
pub use format::ClientFormat;
pub use usage::Usage;
