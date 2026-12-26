//! Go `internal/handlers/chat` tests `m*`..`p*`, ported (see the `// go:` markers).

#[path = "../common/mod.rs"]
mod common;

mod cancel;
mod model_breaker;
mod model_budget;
mod model_groups;
mod model_header;
mod normalize_tokens;
mod nvidia;
mod opencode_closure;
mod ping_pinned;
mod quota_402_holdout;
mod session_affinity;
mod quota_isolation;
mod support;
mod trailing_sse;
