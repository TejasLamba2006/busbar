//! The semantic and exact-prompt response caches in front of `/v1/chat/completions` (Go
//! `handlers/chat/chat.go`: both layers answer before model resolution, and both store the
//! non-streaming 200 on the way out).

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
};
use busbar_policy::semanticcache::{CacheControl, LookupCtx};
use serde_json::Value;
use std::sync::atomic::Ordering;

use crate::ChatState;

struct PromptSlot {
    key: String,
    model: String,
}

/// What an armed request still owes the caches once its answer is known.
pub struct ResponseCache {
    state: ChatState,
    semantic: Option<(LookupCtx, Value)>,
    prompt: Option<PromptSlot>,
    no_store: bool,
}

fn cache_control(headers: &HeaderMap) -> CacheControl {
    let control = crate::lanes::cache::parse_cache_control(headers);
    CacheControl {
        bypass: control.bypass,
        force_refresh: control.force_refresh,
        no_store: control.no_store,
        ttl: control.ttl.unwrap_or_default(),
        namespace: control.namespace.unwrap_or_default(),
    }
}

fn hit(status: u16, content_type: &str, body: Vec<u8>, extra: &[(&'static str, String)]) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(content_type) {
        headers.insert(header::CONTENT_TYPE, value);
    }
    headers.insert("x-cache", HeaderValue::from_static("HIT"));
    for (name, value) in extra {
        if let Ok(value) = HeaderValue::from_str(value) {
            headers.insert(*name, value);
        }
    }
    response
}

impl ResponseCache {
    /// Looks the request up in both layers. `Err` carries the cached answer; `Ok` is what must
    /// be stored once the turn succeeds (empty when both layers are off).
    ///
    /// `steer` is the canonical provider-preference bytes plus the calling key's id, both part of
    /// both keys: requests that differ in either never share an answer.
    #[allow(clippy::too_many_arguments)]
    pub fn arm(
        state: &ChatState,
        headers: &HeaderMap,
        body: &Value,
        raw_body: &[u8],
        model: &str,
        session_id: &str,
        steer: Vec<u8>,
        memo: &busbar_db::repo::RequestMemo,
    ) -> Result<Self, Box<Response>> {
        if let Some(settings) = state.repo.settings_for_request(memo) {
            state
                .semantic_cache_enabled
                .store(settings.semantic_cache_enabled, Ordering::Relaxed);
            state
                .prompt_cache_enabled
                .store(settings.prompt_cache_enabled, Ordering::Relaxed);
        }
        let control = cache_control(headers);
        let mut armed = Self {
            state: state.clone(),
            semantic: None,
            prompt: None,
            no_store: control.no_store,
        };
        if state.semantic_cache.enabled() {
            state.semantic_cache.start_janitor();
            let ctx = LookupCtx {
                cache_control: control.clone(),
                session_id: session_id.to_owned(),
                steer: steer.clone(),
            };
            if let Some((entry, score)) = state.semantic_cache.lookup(&ctx, body) {
                return Err(Box::new(hit(
                    200,
                    &entry.content_type,
                    entry.response_body,
                    &[("x-semantic-similarity", format!("{score:.4}"))],
                )));
            }
            armed.semantic = Some((ctx, body.clone()));
        }
        if state.prompt_cache_enabled.load(Ordering::Relaxed)
            && let Some(key) = busbar_policy::promptcache::hash_request(model, raw_body, &steer)
        {
            // A bypass or force-refresh request skips the lookup but still stores the fresh answer.
            if !control.bypass && !control.force_refresh {
                let cached = state.prompt_cache.lock().get(&key).map(|entry| {
                    (
                        entry.status_code,
                        entry.content_type.clone(),
                        entry.body.clone(),
                    )
                });
                if let Some((status, content_type, body)) = cached {
                    return Err(Box::new(hit(
                        status,
                        &content_type,
                        body,
                        &[("x-prompt-cache", "exact".to_owned())],
                    )));
                }
            }
            armed.prompt = Some(PromptSlot {
                key,
                model: model.to_owned(),
            });
        }
        Ok(armed)
    }

    /// Stores a successful buffered answer, then hands it back unchanged.
    pub async fn capture(self, response: Response) -> Response {
        if self.semantic.is_none() && self.prompt.is_none() {
            return response;
        }
        let is_sse = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("text/event-stream"));
        if response.status() != StatusCode::OK || is_sse {
            return response;
        }
        let (parts, body) = response.into_parts();
        let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
            return crate::service::error_response(
                StatusCode::BAD_GATEWAY,
                "upstream response body failed",
            );
        };
        if !bytes.is_empty() {
            if let Some((ctx, request)) = &self.semantic {
                let _ = self
                    .state
                    .semantic_cache
                    .store(ctx, request, &bytes, "application/json");
            }
            if let Some(slot) = self.prompt
                && !self.no_store
            {
                let mut cache = self.state.prompt_cache.lock();
                if bytes.len() as i64 <= cache.max_entry_bytes() {
                    cache.set(
                        slot.key,
                        slot.model,
                        "application/json".to_owned(),
                        200,
                        bytes.to_vec(),
                        false,
                    );
                }
            }
        }
        Response::from_parts(parts, Body::from(bytes))
    }
}
