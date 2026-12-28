//! Walking a connection's proxy pool when one egress fails (Go `proxy_pool_walk.go`
//! `walkPoolOnFreeTierRefusal`).
//!
//! A pool is many egresses behind one connection, but the account loop advances over
//! connections, so without this a provider with one connection and a hundred proxies would get one
//! attempt per request. Each pass re-dials the same connection, and the resolver hands back a
//! proxy the turn has not spent.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use busbar_db::repo::ProxyPool;
use busbar_executor::ExecResponse;

use crate::connections::Selected;
use crate::fallback::AttemptError;
use crate::proxy_pool::{
    MAX_PROXY_WALK_STEPS, PROXY_WALK_BUDGET, ProxyWalk, WalkTarget, advance_walk_target,
    is_proxy_transport_error, park_dead_proxy_with_pool, park_refused_proxy_with_pool,
    proxy_egress_is_dead, redact_proxy_url,
};
use crate::{ChatRequest, ChatState};

impl ChatState {
    /// Dials one selected connection, and when its proxy fails retries it across the remaining
    /// proxies of its pool and the other active pools that provider-level rotation names.
    pub(crate) async fn dial_walking_pools(
        &self,
        request: &ChatRequest,
        provider: &str,
        model: &str,
        selected: &Selected,
        walk: &Arc<ProxyWalk>,
    ) -> Result<ExecResponse, AttemptError> {
        walk.begin_connection(&selected.conn.id, &selected.data.proxy_pool_id);
        let mut outcome = walk
            .scope(Box::pin(self.dial_connection(request, provider, model, selected)))
            .await;
        let (pool_id, _) = walk.resolved();
        let Err(first) = &outcome else {
            return outcome;
        };
        if pool_id.is_empty() {
            return outcome;
        }
        let Some(mut pool) = self
            .repo
            .get_proxy_pool(&pool_id)
            .ok()
            .flatten()
            .filter(|pool| pool.is_active && !pool.urls.is_empty())
            .map(Arc::new)
        else {
            return outcome;
        };
        if !park_walkable(provider, walk, &pool, first).await {
            return outcome;
        }
        // One settings read and one row per pool for the whole walk: a bulk import is a row per
        // proxy, so reading either per step is 1+N statements.
        let settings = self.repo.settings_for_request(&request.request_memo);
        let mut pools: HashMap<String, Option<Arc<ProxyPool>>> = HashMap::new();
        let deadline = Instant::now() + PROXY_WALK_BUDGET;
        let mut walked = 0;
        while walked < MAX_PROXY_WALK_STEPS && Instant::now() < deadline {
            let (previous_pool, previous_url) = walk.resolved();
            let Some(target) = advance_walk_target(
                &self.repo,
                walk,
                provider,
                &pool,
                selected.data.proxy_rotate,
                settings.as_deref(),
                &mut pools,
            ) else {
                break;
            };
            if let WalkTarget::Pool(next) = target {
                pool = next;
            }
            walked += 1;
            tracing::warn!(
                provider,
                model,
                pool = %previous_pool,
                proxy = %redact_proxy_url(&previous_url),
                step = walked,
                "proxy failed this attempt, trying the next"
            );
            outcome = walk
                .scope(Box::pin(self.dial_connection(request, provider, model, selected)))
                .await;
            let Err(error) = &outcome else {
                return outcome;
            };
            if !park_walkable(provider, walk, &pool, error).await {
                return outcome;
            }
        }
        outcome
    }
}

/// Parks the failed proxy in per-provider cooldown when appropriate and reports whether the
/// failure belongs to the egress, so that walking to the next proxy or pool can recover it.
async fn park_walkable(
    provider: &str,
    walk: &ProxyWalk,
    pool: &ProxyPool,
    error: &AttemptError,
) -> bool {
    let (_, proxy_url) = walk.resolved();
    if let Some(failure) = &error.failure {
        if crate::opencode_closure::is_free_tier_refusal(provider, failure) {
            park_refused_proxy_with_pool(provider, &proxy_url, pool, failure);
            return true;
        }
        return false;
    }
    let Some(message) = &error.error else {
        return false;
    };
    if proxy_url.is_empty() {
        return false;
    }
    if is_proxy_transport_error(message) || proxy_egress_is_dead(&proxy_url).await {
        park_dead_proxy_with_pool(provider, &proxy_url, pool);
        return true;
    }
    false
}
