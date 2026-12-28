//! Refresh de-duplication (Go `proxy/oauth/dedup.go`). Refresh tokens are single use, so two
//! callers holding the same spent token share one exchange, and a finished exchange answers later
//! callers for a few seconds instead of posting the spent token again.

use busbar_auth::token_refresh::RefreshedToken;
use busbar_core::Error;
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::OnceCell;

/// How long a finished exchange answers later callers (upstream `REFRESH_RESULT_TTL_MS`).
const RESULT_TTL: Duration = Duration::from_secs(10);
const CACHE_MAX_ENTRIES: usize = 512;

type Outcome = Result<RefreshedToken, Error>;

#[derive(Default)]
struct State {
    cache: HashMap<String, (RefreshedToken, Instant)>,
    flights: HashMap<String, Arc<OnceCell<Outcome>>>,
}

#[derive(Default)]
pub(crate) struct Dedup {
    state: Mutex<State>,
}

/// The process-wide instance every [`crate::OauthRefresher`] shares, as in Go.
pub(crate) static REFRESHES: LazyLock<Dedup> = LazyLock::new(Dedup::default);

impl Dedup {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn cached(&self, key: &str) -> Option<RefreshedToken> {
        let mut state = self.state();
        let (token, expires) = state.cache.get(key)?;
        if Instant::now() > *expires {
            state.cache.remove(key);
            return None;
        }
        Some(token.clone())
    }

    fn store(&self, key: &str, token: &RefreshedToken) {
        let mut state = self.state();
        if state.cache.len() >= CACHE_MAX_ENTRIES {
            let now = Instant::now();
            state.cache.retain(|_, (_, expires)| now <= *expires);
            if state.cache.len() >= CACHE_MAX_ENTRIES
                && let Some(victim) = state.cache.keys().next().cloned()
            {
                state.cache.remove(&victim);
            }
        }
        state
            .cache
            .insert(key.to_owned(), (token.clone(), Instant::now() + RESULT_TTL));
    }

    /// Runs `exchange` for `(provider, old_token)` unless a recent or in-flight exchange of the same
    /// key already answers it. Aliases of one provider share a key. A failure is shared by the
    /// callers that were waiting on it and is never cached. `force` skips the cache (not an
    /// exchange already in the air).
    pub(crate) async fn run<F>(
        &self,
        provider: &str,
        old_token: &str,
        force: bool,
        exchange: F,
    ) -> Outcome
    where
        F: Future<Output = Outcome>,
    {
        if old_token.is_empty() || provider.is_empty() {
            return exchange.await;
        }
        let key = format!("{}:{old_token}", busbar_providers::registry::resolve_alias(provider));
        if !force && let Some(hit) = self.cached(&key) {
            return Ok(hit);
        }
        let flight = self.state().flights.entry(key.clone()).or_default().clone();
        let shared = flight.clone();
        let outcome = flight
            .get_or_init(|| async {
                let outcome = match self.cached(&key).filter(|_| !force) {
                    Some(hit) => Ok(hit),
                    None => {
                        let outcome = exchange.await;
                        if let Ok(token) = &outcome {
                            self.store(&key, token);
                        }
                        outcome
                    }
                };
                let mut state = self.state();
                if state.flights.get(&key).is_some_and(|live| Arc::ptr_eq(live, &shared)) {
                    state.flights.remove(&key);
                }
                outcome
            })
            .await;
        match outcome {
            Ok(token) => Ok(token.clone()),
            Err(error) => Err(error.replicate()),
        }
    }
}
