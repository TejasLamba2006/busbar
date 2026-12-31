//! Media, audio, video, web tools, and OpenAI batch-compatible file routes.

mod audio;
/// Speech models with no request and answer form, only a live stream.
pub(crate) fn is_live_only(model: &str) -> bool {
    matches!(model, "stt-rt-v6" | "saaras:v3-realtime" | "dictate-v1" | "scribe_v2_realtime" | "scribe_v3_live")
}
/// The server waits for this before it flushes usage rows on the way down.
pub async fn live_streams_closed() {
    audio::live_streams_closed().await;
}
mod batches;
pub mod clientconfig;
#[path = "embeddings.rs"]
pub(crate) mod embeddings;
pub(crate) mod error_json;
mod forward;
pub(crate) use forward::{ServedConnection, model_access_denied, video_poll};
pub(crate) mod forward_conn;
mod gemini_native;
pub(crate) mod guard;
pub(crate) mod images;
mod media_caps;
pub mod meter;
mod ollama_tags;
#[cfg(test)]
mod ports_c19;
#[cfg(test)]
mod ports_pool_c17;
#[cfg(test)]
mod ports_smediab;
pub(crate) mod search;
#[path = "search_native.rs"]
mod search_native;
#[path = "search_providers.rs"]
pub(crate) mod search_providers;
#[path = "search_shared.rs"]
pub(crate) mod search_shared;
pub(crate) mod speech_vendors;
mod stt;
mod stt_antigravity;
mod stt_claude;
mod stt_codex;
mod stt_gemini;
#[cfg(test)]
pub(crate) mod test_support;
mod tools;
pub(crate) use tools::probe_for_health;
pub use tools::start_headroom_on_boot;
mod tts;
mod web_response;
pub(crate) mod web_tool;
pub use web_tool::install_web_tools;
pub use images::set_hf_router_base;

use axum::Router;

tokio::task_local! {
    /// Set around a model-test probe: probe traffic reads production state and
    /// never writes it (no cooldown locks, no clearing of a real failure's backoff).
    pub(crate) static PROBE: bool;
}

pub(crate) fn is_probe() -> bool {
    PROBE.try_with(|probe| *probe).unwrap_or(false)
}

use crate::ApiState;

pub fn dashboard_routes() -> Router<ApiState> {
    images::dashboard_routes()
        .merge(audio::dashboard_routes())
        .merge(search::dashboard_routes())
        .merge(tools::dashboard_routes())
}

pub fn engine_routes() -> Router<ApiState> {
    batches::routes()
        .merge(ollama_tags::routes())
        .merge(forward::routes())
        .merge(images::routes())
        .merge(audio::routes())
        .merge(search::routes())
        .merge(tools::routes())
}

pub fn public_routes() -> Router<ApiState> {
    Router::new()
}

pub fn admin_routes() -> Router<ApiState> {
    Router::new()
}
