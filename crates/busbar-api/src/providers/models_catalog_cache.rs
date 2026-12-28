//! Go `dashboard/models_catalog_cache.go`: a short per-connection cache of a connection's live
//! `/models` catalogue plus a singleflight, so a reopened panel, a double click and the
//! "free only" press right after a plain import cost one upstream call.
//!
//! Only successful bodies are cached. Editing or deleting the connection and model sync call
//! [`ModelsCatalog::invalidate`]; its generation bump stops a fetch already in flight from storing
//! the pre-invalidate body, and forgetting the flight stops later callers from joining it.

use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use bytes::Bytes;
use tokio::sync::OnceCell;

/// Short on purpose: it absorbs a reopen, not a stale catalogue.
pub(crate) const TTL: Duration = Duration::from_secs(60);
/// One entry per connection; the cap keeps entries for deleted connections from piling up.
pub(crate) const MAX_ENTRIES: usize = 64;

/// What a catalogue handler answered: replayed from the cache or to every joined caller.
#[derive(Clone)]
pub(crate) struct Captured {
    pub status: StatusCode,
    pub body: Bytes,
}

impl Captured {
    /// Go `captureWriter`: the status and body a handler wrote (an empty write is a 200).
    pub(crate) async fn from_response(response: Response) -> Self {
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 64 << 20)
            .await
            .unwrap_or_default();
        Self { status, body }
    }
}

struct Entry {
    body: Bytes,
    expires_at: Instant,
}

type Flight = Arc<OnceCell<Captured>>;

#[derive(Default)]
struct Inner {
    entries: HashMap<String, Entry>,
    gens: HashMap<String, u64>,
    flights: HashMap<String, Flight>,
}

#[derive(Default)]
pub(crate) struct ModelsCatalog {
    inner: Mutex<Inner>,
}

/// The process-wide cache, like the Go package-level instance.
pub(crate) static LIVE: LazyLock<ModelsCatalog> = LazyLock::new(ModelsCatalog::default);

fn body_response(status: StatusCode, body: Bytes, cache: Option<&'static str>) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Some(cache) = cache {
        response
            .headers_mut()
            .insert("x-models-cache", HeaderValue::from_static(cache));
    }
    response
}

impl ModelsCatalog {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Answers from the cache, or runs `produce` once for every concurrent caller.
    pub(crate) async fn serve<F>(&self, conn_id: &str, produce: F) -> Response
    where
        F: Future<Output = Captured>,
    {
        let flight = {
            let mut inner = self.lock();
            if let Some(entry) = inner.entries.get(conn_id)
                && Instant::now() < entry.expires_at
            {
                return body_response(StatusCode::OK, entry.body.clone(), Some("hit"));
            }
            inner.flights.entry(conn_id.to_owned()).or_default().clone()
        };
        let answer = flight
            .get_or_init(|| async {
                // A caller that queued behind a completing fetch gets its body from the cache.
                let generation = {
                    let inner = self.lock();
                    if let Some(entry) = inner.entries.get(conn_id)
                        && Instant::now() < entry.expires_at
                    {
                        return Captured {
                            status: StatusCode::OK,
                            body: entry.body.clone(),
                        };
                    }
                    inner.gens.get(conn_id).copied().unwrap_or(0)
                };
                let captured = produce.await;
                if captured.status == StatusCode::OK {
                    self.store_if_current(conn_id, generation, captured.body.clone());
                }
                captured
            })
            .await
            .clone();
        {
            let mut inner = self.lock();
            if inner
                .flights
                .get(conn_id)
                .is_some_and(|current| Arc::ptr_eq(current, &flight))
            {
                inner.flights.remove(conn_id);
            }
        }
        if answer.status == StatusCode::OK {
            body_response(StatusCode::OK, answer.body, Some("miss"))
        } else {
            body_response(answer.status, answer.body, None)
        }
    }

    /// Records a body, evicting expired entries and, when still full, the one nearest expiry.
    #[cfg(test)]
    pub(crate) fn store(&self, conn_id: &str, body: Bytes) {
        Self::store_locked(&mut self.lock(), conn_id, body);
    }

    fn store_if_current(&self, conn_id: &str, generation: u64, body: Bytes) {
        let mut inner = self.lock();
        if inner.gens.get(conn_id).copied().unwrap_or(0) == generation {
            Self::store_locked(&mut inner, conn_id, body);
        }
    }

    fn store_locked(inner: &mut Inner, conn_id: &str, body: Bytes) {
        let now = Instant::now();
        if inner.entries.len() >= MAX_ENTRIES {
            inner.entries.retain(|_, entry| now <= entry.expires_at);
            if inner.entries.len() >= MAX_ENTRIES
                && let Some(oldest) = inner
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.expires_at)
                    .map(|(key, _)| key.clone())
            {
                inner.entries.remove(&oldest);
            }
        }
        inner.entries.insert(
            conn_id.to_owned(),
            Entry {
                body,
                expires_at: now + TTL,
            },
        );
    }

    /// Drops one connection's cached body and detaches any fetch in flight.
    pub(crate) fn invalidate(&self, conn_id: &str) {
        let mut inner = self.lock();
        inner.entries.remove(conn_id);
        *inner.gens.entry(conn_id.to_owned()).or_default() += 1;
        inner.flights.remove(conn_id);
    }

    #[cfg(test)]
    pub(crate) fn has(&self, conn_id: &str) -> bool {
        self.lock().entries.contains_key(conn_id)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.lock().entries.len()
    }

    #[cfg(test)]
    pub(crate) fn expire(&self, conn_id: &str) {
        if let Some(entry) = self.lock().entries.get_mut(conn_id) {
            entry.expires_at = Instant::now() - Duration::from_secs(1);
        }
    }
}

#[cfg(test)]
#[path = "ports_sdashb_catalog_cache.rs"]
mod ports_sdashb_catalog_cache;
