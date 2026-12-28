//! Go `internal/handlers/chat` tests `l*` and `p*`, ported (see the `// go:` markers).

#[path = "../common/mod.rs"]
mod common;

mod prompt_templates;
mod logs;
mod provider_limits;
mod rotation;
mod provider_prefs;
mod provider_sort;
mod provider_timeout;
