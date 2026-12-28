//! Connection selection for a provider: pinned connection, eligibility filters, rotation
//! strategy, cooldown/park handling and force-fallback (Go `connections.go`,
//! `connections_filters.go`, `connections_strategy.go`, `rate_limit_bypass.go`,
//! `force_fallback.go`).

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use busbar_db::repo::{
    ProviderConnection, connection_account_lock_until, connection_blocked_until,
    connection_cooldown_until, connection_ignores_rate_limit, connection_oauth_lock_until,
    connection_requires_reauth, next_rotation_stamp,
};
use busbar_db::settings::{ProviderStrategy, SettingsData};
use serde_json::Value;

use crate::ChatState;
use crate::conn_data::{ConnectionData, parse_connection_data};
use crate::routing_tags::{
    RequestRoutingTags, connection_routing_tags, filter_connections_by_routing_tags,
    matches_routing_tags,
};

pub const FORCE_FALLBACK_ENV: &str = "FORCE_FALLBACK_ON_ALL_UNAVAILABLE";

/// Search/tool providers that reuse the primary chat provider's credentials.
pub fn credential_fallback(provider: &str) -> Option<&'static str> {
    match provider {
        "ollama-search" => Some("ollama"),
        "zai-search" => Some("glm"),
        "cline" => Some("clinepass"),
        "clinepass" => Some("cline"),
        _ => None,
    }
}

/// A selection verdict: why no connection could be handed out.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectError(pub String);

impl std::fmt::Display for SelectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SelectError {}

impl From<SelectError> for busbar_core::Error {
    fn from(error: SelectError) -> Self {
        busbar_core::Error::Transport(error.0)
    }
}

/// Per-request selection inputs that ride beside the provider/model.
#[derive(Clone, Debug, Default)]
pub struct SelectCtx {
    pub routing_tags: RequestRoutingTags,
    pub is_probe: bool,
    pub service_kind: String,
    pub session_id: String,
    /// Value of `FORCE_FALLBACK_ON_ALL_UNAVAILABLE`; `None` reads the process environment.
    pub force_fallback_env: Option<String>,
    /// Proxy pools that already refused this turn; a rotated selection never lands on them.
    pub excluded_pools: std::collections::HashSet<String>,
    /// The settings row this request already read; `None` reads the row.
    pub settings: Option<std::sync::Arc<SettingsData>>,
    /// The request's read memo: the pool's connection list comes from the read the resolution
    /// walk already paid (Go `ProviderConnectionsForRequest`). `None` reads the table.
    pub memo: Option<busbar_db::repo::RequestMemo>,
    /// The client account the request is made under; `None` selects among the operator's
    /// connections only. A memo that carries a client account sets it too.
    pub client: Option<busbar_db::repo::ClientScope>,
}

/// Whether a client account may use the shared no-auth provider `provider`: always, unless its
/// model list is restricted and names no model of that provider.
pub(crate) fn scope_allows_no_auth(
    scope: Option<&busbar_db::repo::ClientScope>,
    provider: &str,
) -> bool {
    scope.is_none_or(|client| {
        client.listed_providers.as_ref().is_none_or(|providers| {
            providers.iter().any(|name| {
                busbar_providers::models::resolve_provider_alias(name.trim()) == provider
            })
        })
    })
}

/// A selected connection with its decoded, hydrated data blob.
#[derive(Clone, Debug)]
pub struct Selected {
    pub conn: ProviderConnection,
    pub data: ConnectionData,
}

fn data_value(conn: &ProviderConnection) -> Value {
    serde_json::from_str(&conn.data).unwrap_or(Value::Null)
}

fn psd_enabled_models(conn: &ProviderConnection) -> Vec<String> {
    let data = data_value(conn);
    data.get("providerSpecificData")
        .and_then(|psd| psd.get("enabledModels"))
        .or_else(|| data.get("enabledModels"))
        .and_then(Value::as_array)
        .map(|models| {
            models
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// A codex account serves only the models it was granted; every other provider is unrestricted.
pub fn codex_account_serves_model(conn: &ProviderConnection, model: &str) -> bool {
    if conn.provider != "codex" || model.is_empty() {
        return true;
    }
    let enabled = psd_enabled_models(conn);
    if enabled.is_empty() {
        return true;
    }
    // A `(fast)`-style suffix picks a tier or effort, not another model.
    let base = busbar_translator::thinking::strip_suffix(model);
    enabled.iter().any(|m| m == model || *m == base)
}

/// Busbar `maxConcurrent`: the connection's cap on requests in flight, when it has one.
fn max_concurrent(data: &str) -> Option<usize> {
    if !data.contains("maxConcurrent") {
        return None;
    }
    let value: Value = serde_json::from_str(data).ok()?;
    let cap = value
        .get("maxConcurrent")
        .or_else(|| value.pointer("/providerSpecificData/maxConcurrent"))?;
    let cap = cap.as_f64().or_else(|| cap.as_str()?.parse().ok())?;
    // The count is whole, so `count < 1.5` is `count < 2`.
    (cap > 0.0).then(|| cap.ceil() as usize)
}

/// Requests in flight per capped connection, counted until the answer's body is gone.
static IN_FLIGHT: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashMap<String, usize>>> =
    std::sync::LazyLock::new(Default::default);

/// One request in flight on a capped connection; dropping it (answer finished, failed, or the
/// client gone) frees the place.
pub(crate) struct InFlight(String);

impl InFlight {
    /// `None` for a connection without a cap: nothing needs counting.
    pub(crate) fn enter(connection: &ProviderConnection) -> Option<Self> {
        max_concurrent(&connection.data)?;
        *IN_FLIGHT.lock().entry(connection.id.clone()).or_default() += 1;
        Some(Self(connection.id.clone()))
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let mut counts = IN_FLIGHT.lock();
        if let Some(count) = counts.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.0);
            }
        }
    }
}

/// Busbar `skipFullAccounts`: which connections are passed over because they are at their cap
/// while another one that could serve (`usable`) has room. A full pool passes over none: it still
/// serves, nothing waits.
pub(crate) fn over_cap(
    connections: &[ProviderConnection],
    usable: impl Fn(&ProviderConnection) -> bool,
) -> Vec<String> {
    if connections.len() < 2 || !connections.iter().any(|c| c.data.contains("maxConcurrent")) {
        return Vec::new();
    }
    let mut full = Vec::new();
    let mut room = false;
    for connection in connections.iter().filter(|connection| usable(connection)) {
        let cap = max_concurrent(&connection.data);
        if cap.is_some_and(|cap| IN_FLIGHT.lock().get(&connection.id).copied().unwrap_or(0) >= cap) {
            full.push(connection.id.clone());
        } else {
            room = true;
        }
    }
    if room { full } else { Vec::new() }
}

/// Takes the accounts [`over_cap`] names out of `connections`; the caller appends them behind the
/// others, after any rotation.
pub(crate) fn split_full(
    connections: &mut Vec<ProviderConnection>,
    usable: impl Fn(&ProviderConnection) -> bool,
) -> Vec<ProviderConnection> {
    let full = over_cap(connections, usable);
    if full.is_empty() {
        return Vec::new();
    }
    let (parked, open) = std::mem::take(connections)
        .into_iter()
        .partition(|connection| full.contains(&connection.id));
    *connections = open;
    parked
}

/// Routes a request for a pooled Azure deployment to the connections that own it: a pool is
/// skipped unless it lists the model, and a fixed-deployment connection is skipped unless its
/// deployment is the model. A model no pool declares keeps every connection (Go
/// `filterAzureDeploymentPools`).
pub fn filter_azure_deployment_pools(
    provider: &str,
    conns: Vec<ProviderConnection>,
    model: &str,
) -> Vec<ProviderConnection> {
    if provider != "azure" || model.is_empty() {
        return conns;
    }
    use busbar_providers::azure_deployment::{azure_deployment_owns_model, get_azure_deployment_pool};
    let psds: Vec<Option<Value>> = conns
        .iter()
        .map(|conn| data_value(conn).get("providerSpecificData").cloned())
        .collect();
    if !psds.iter().any(|psd| {
        get_azure_deployment_pool(psd.as_ref()).is_some_and(|pool| pool.iter().any(|n| n == model))
    }) {
        return conns;
    }
    conns
        .into_iter()
        .zip(psds)
        .filter(|(_, psd)| azure_deployment_owns_model(psd.as_ref(), model))
        .map(|(conn, _)| conn)
        .collect()
}

/// The model a connection is assigned under strict model assignment (`assignedModel`, then
/// `freebuffModel`, top level before `providerSpecificData`).
pub fn extract_assigned_model(data: &str) -> String {
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(data) else {
        return String::new();
    };
    let psd = root.get("providerSpecificData").and_then(Value::as_object);
    for scope in [Some(&root), psd] {
        for key in ["assignedModel", "freebuffModel"] {
            if let Some(model) = scope
                .and_then(|scope| scope.get(key))
                .and_then(Value::as_str)
                .filter(|model| !model.is_empty())
            {
                return model.to_owned();
            }
        }
    }
    String::new()
}

/// Strict model assignment: keep only the connections bound to `model`.
pub fn filter_connections_for_model(
    provider: &str,
    conns: Vec<ProviderConnection>,
    model: &str,
    settings: Option<&SettingsData>,
) -> Vec<ProviderConnection> {
    let strict = settings
        .and_then(|s| s.provider_strategies.get(provider))
        .is_some_and(|strategy| strategy.strict_model_assignment);
    if !strict || model.is_empty() {
        return conns;
    }
    conns
        .into_iter()
        .filter(|conn| extract_assigned_model(&conn.data) == model)
        .collect()
}

/// Qoder device tokens carry no refresh grant, so a credential past its expiry is terminal.
pub fn filter_expired_qoder_connections(
    provider: &str,
    conns: Vec<ProviderConnection>,
) -> Vec<ProviderConnection> {
    if !matches!(provider, "qoder" | "qoder-cn" | "qoder-team") {
        return conns;
    }
    let now = Utc::now();
    conns
        .into_iter()
        .filter(|conn| {
            let Ok(Value::Object(data)) = serde_json::from_str::<Value>(&conn.data) else {
                return true; // unreadable blob: keep the row
            };
            let expires = data.get("expiresAt").and_then(Value::as_str).unwrap_or("");
            if expires.is_empty() {
                return true;
            }
            match DateTime::parse_from_rfc3339(expires) {
                Ok(at) => now <= at.with_timezone(&Utc) - chrono::Duration::seconds(60),
                Err(_) => false,
            }
        })
        .collect()
}

/// Normalises model names for providers sharing a backend quota pool.
pub fn canonical_lock_model(provider: &str, model: &str) -> String {
    if model.is_empty() {
        return String::new();
    }
    if provider == "antigravity" {
        return busbar_translator::gemini::antigravity::normalize_antigravity_model(model);
    }
    model.to_owned()
}

fn model_locked_data(data: &str, model: &str) -> bool {
    let value: Value = serde_json::from_str(data).unwrap_or(Value::Null);
    value
        .get(format!("modelLock_{model}"))
        .and_then(Value::as_str)
        .and_then(|until| DateTime::parse_from_rfc3339(until).ok())
        .is_some_and(|until| until.with_timezone(&Utc) > Utc::now())
}

/// Whether a connection is parked for this specific model (an active per-model lock).
/// `ignoreRateLimit` lifts the lock; an empty model means nothing model-scoped applies.
pub fn connection_model_blocked(conn: &ProviderConnection, provider: &str, model: &str) -> bool {
    if model.is_empty() || ignores_rate_limit(conn) {
        return false;
    }
    let lock_key = canonical_lock_model(provider, model);
    model_locked_data(&conn.data, &lock_key)
        || (lock_key != model && model_locked_data(&conn.data, model))
        || quota_cache_blocked(provider, &conn.id, model)
}

/// Go `isCustomJSONConn`: the connection targets a custom JSON node.
pub(crate) fn is_custom_json_connection(conn: &ProviderConnection) -> bool {
    serde_json::from_str::<Value>(&conn.data)
        .ok()
        .and_then(|data| {
            data.get("providerSpecificData")
                .and_then(Value::as_object)
                .map(busbar_policy::customjson::is_connection)
        })
        .unwrap_or(false)
}

/// Go `quotaCacheBlocked`: the in-memory provider quota cache says this account is spent. Codex
/// quota is account-level, so an exhausted 5h or 7d window blocks the whole connection;
/// Antigravity quota is per model.
fn quota_cache_blocked(provider: &str, connection_id: &str, model: &str) -> bool {
    match provider {
        "antigravity" => crate::lanes::antigravity::is_model_blocked(connection_id, model),
        "codex" => crate::codex_quota_block::is_codex_connection_exhausted(connection_id),
        _ => false,
    }
}

/// Whether conversations keep their account on this provider: `None` when they do not, `Some(true)`
/// when the account that opened a conversation owns it for good (Go `BindsConversations`),
/// `Some(false)` when it is only a hint that keeps the upstream prompt cache warm.
pub(crate) fn affinity_kind(strategy: &ProviderStrategy, provider: &str) -> Option<bool> {
    if busbar_providers::registry::get(provider).is_some_and(|cfg| cfg.binds_conversations) {
        return Some(true);
    }
    matches!(
        strategy.rotate_strategy.trim().to_lowercase().as_str(),
        "round-robin" | "roundrobin" | "sticky"
    )
    .then_some(false)
}

/// Go `filterCodexQuotaExhausted` without the live re-probe: parked Codex accounts must not
/// consume the rotation stamp. An all-parked list is kept so the selector refuses it row by row.
pub fn filter_codex_quota_exhausted(
    provider: &str,
    connections: Vec<ProviderConnection>,
) -> Vec<ProviderConnection> {
    if provider != "codex" {
        return connections;
    }
    let live: Vec<_> = connections
        .iter()
        .filter(|conn| !crate::codex_quota_block::is_codex_connection_exhausted(&conn.id))
        .cloned()
        .collect();
    if live.is_empty() { connections } else { live }
}

/// Go `probeCodexQuotaUnblocks`: re-reads wham/usage for parked rows and reports whether any was
/// released. The only other refresh trigger is a fresh 429 on the row, which the filter exists to
/// avoid spending, so an out-of-band reset would stay locked until the stale deadline. Throttled
/// by the refresh's own 30s floor; a probe error leaves the block alone.
pub async fn probe_codex_quota_unblocks(
    state: &ChatState,
    connections: &[ProviderConnection],
) -> bool {
    let mut released = false;
    for conn in connections {
        let mut data = parse_connection_data(&conn.data).unwrap_or_default();
        data.hoist_provider_specific();
        let token = if data.api_key.is_empty() {
            &data.access_token
        } else {
            &data.api_key
        };
        if !token.is_empty() {
            let Ok(egress) = crate::service::resolve_connection_egress(
                state,
                conn,
                "codex",
                None,
                &busbar_db::repo::RequestMemo::new(),
            )
            else {
                continue;
            };
            let Ok(client) = state
                .egress_client(
                    &egress.route,
                    &state.codex_quota_endpoints.usage,
                    data.allow_private_networking,
                )
                .await
            else {
                continue;
            };
            if crate::codex_quota_block::refresh_codex_quota(
                &client,
                &state.codex_quota_endpoints,
                &conn.id,
                token,
            )
            .await
            .is_err()
            {
                continue;
            }
        }
        released = released || !crate::codex_quota_block::is_codex_connection_exhausted(&conn.id);
    }
    released
}

pub fn ignores_rate_limit(conn: &ProviderConnection) -> bool {
    connection_ignores_rate_limit(&conn.data)
}

/// The account-cooldown question with the bypass applied: a flagged connection is never parked
/// by the account-scoped quota cooldown (`rateLimitedUntil`).
pub fn account_park_blocked(conn: &ProviderConnection) -> Option<DateTime<Utc>> {
    if let Some(park) = busbar_db::repo::claude_extra_usage_park(&conn.data) {
        return park;
    }
    if ignores_rate_limit(conn) {
        return None;
    }
    connection_cooldown_until(&conn.data)
}

/// The earliest park the bypass must not lift: a rejected OAuth grant and an account-ban lockout.
pub fn binding_park_blocked(
    conn: &ProviderConnection,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    [
        connection_oauth_lock_until(&conn.data),
        connection_account_lock_until(&conn.data),
    ]
    .into_iter()
    .flatten()
    .filter(|until| *until > now)
    .min()
}

/// The quota park a bypassed connection carries (for logging the window it rides out).
pub fn ignored_account_park(
    conn: &ProviderConnection,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    if !ignores_rate_limit(conn) {
        return None;
    }
    connection_cooldown_until(&conn.data).filter(|until| *until > now)
}

/// Whether the operator asked the gateway to keep serving from accounts still cooling down.
pub fn force_fallback_enabled(settings: Option<&SettingsData>, env_value: Option<&str>) -> bool {
    if settings.is_some_and(|s| s.force_fallback) {
        return true;
    }
    let env = match env_value {
        Some(value) => Some(value.to_owned()),
        None => std::env::var(FORCE_FALLBACK_ENV).ok(),
    };
    env.is_some_and(|value| value.trim().eq_ignore_ascii_case("true"))
}

/// The cooling account whose cooldown expires first among the candidates the selector rejected.
/// Only accounts really in account cooldown qualify: a per-model lock or a parked dead grant is
/// not a cooldown to shorten.
pub fn force_min_cooldown_connection<'a>(
    conns: &'a [ProviderConnection],
    exclude: &HashSet<String>,
    model: &str,
    settings: Option<&SettingsData>,
    env_value: Option<&str>,
) -> Option<(&'a ProviderConnection, DateTime<Utc>)> {
    if !force_fallback_enabled(settings, env_value) {
        return None;
    }
    let now = Utc::now();
    let mut best: Option<(&ProviderConnection, DateTime<Utc>)> = None;
    for conn in conns {
        if exclude.contains(&conn.id)
            || !codex_account_serves_model(conn, model)
            // Forcing a parked account would spend paid credits.
            || busbar_db::repo::claude_extra_usage_park(&conn.data).is_some()
        {
            continue;
        }
        if connection_requires_reauth(&conn.data)
            && connection_oauth_lock_until(&conn.data).is_some_and(|until| until > now)
        {
            continue;
        }
        let Some(until) = connection_blocked_until(&conn.data).filter(|until| *until > now) else {
            continue;
        };
        if best.is_none_or(|(_, best_until)| until < best_until) {
            best = Some((conn, until));
        }
    }
    best
}

/// Which rotation strategy applies to a provider; a no-auth provider's `rotateStrategy` belongs
/// to pool rotation, so only its `connRotateStrategy` counts.
pub fn conn_rotation_strategy(settings: Option<&SettingsData>, provider: &str) -> ProviderStrategy {
    let configured = settings.and_then(|s| s.provider_strategies.get(provider));
    let has_strategy = configured.is_some();
    let mut strategy = configured.cloned().unwrap_or_default();
    if busbar_providers::aliases::is_no_auth_provider(provider) {
        strategy.rotate_strategy = strategy.conn_rotate_strategy.clone();
    }
    if let Some(settings) = settings
        && (!has_strategy || strategy.rotate_strategy.is_empty())
        && !settings.fallback_strategy.is_empty()
        && settings.fallback_strategy != "fill-first"
    {
        strategy.rotate_strategy = settings.fallback_strategy.clone();
        strategy.sticky_limit = settings.sticky_round_robin_limit;
    }
    strategy
}

impl ChatState {
    /// Rotates candidate connections according to the provider's configured strategy.
    pub fn apply_connection_strategy(
        &self,
        conns: &mut [ProviderConnection],
        strategy: &ProviderStrategy,
    ) -> Vec<ProviderConnection> {
        if conns.len() <= 1 {
            return conns.to_vec();
        }
        match strategy.rotate_strategy.trim().to_lowercase().as_str() {
            "round-robin" | "roundrobin" | "sticky" => {
                let sticky = if strategy.sticky_limit <= 0 {
                    1
                } else {
                    strategy.sticky_limit
                };
                self.select_by_recency(conns, sticky)
            }
            "random" => {
                use rand::Rng;
                let offset = rand::rng().random_range(0..conns.len());
                let len = conns.len();
                let mut rotated = conns.to_vec();
                rotated.rotate_left(offset % len);
                rotated
            }
            "least-busy" | "leastbusy" => self.balancer.least_busy.order(conns.to_vec()),
            _ => conns.to_vec(),
        }
    }

    /// Persistent round-robin: hold the most recently used row while its consecutive-use count is
    /// under the sticky limit, otherwise move to the latency-weighted (or least recently used)
    /// row, and write the winner's stamp back.
    fn select_by_recency(
        &self,
        conns: &mut [ProviderConnection],
        sticky_limit: i64,
    ) -> Vec<ProviderConnection> {
        let mut current: Option<usize> = None;
        for (i, conn) in conns.iter().enumerate() {
            let Some(used) = &conn.last_used_at else {
                continue;
            };
            if current.is_none_or(|c| conns[c].last_used_at.as_ref() <= Some(used)) {
                current = Some(i);
            }
        }
        let mut winner: Option<usize> = None;
        let mut consecutive = 1;
        if let Some(current) = current {
            let count = conns[current].consecutive_use_count.unwrap_or(0);
            if count < sticky_limit {
                winner = Some(current);
                consecutive = count + 1;
            }
        }
        if winner.is_none() {
            let refs = conns.iter().map(Some).collect::<Vec<_>>();
            let weighted = self
                .balancer
                .latency
                .pick_weighted(&refs)
                .filter(|w| Some(*w) != current);
            winner = weighted.or_else(|| {
                let mut oldest: Option<(usize, &String)> = None;
                for (i, conn) in conns.iter().enumerate() {
                    match &conn.last_used_at {
                        None => return Some(i),
                        Some(used) if oldest.is_none_or(|(_, o)| used < o) => {
                            oldest = Some((i, used))
                        }
                        Some(_) => {}
                    }
                }
                oldest.map(|(i, _)| i)
            });
            consecutive = 1;
        }
        let winner = winner.unwrap_or(0);
        let highest = conns
            .iter()
            .filter_map(|c| c.last_used_at.clone())
            .max()
            .unwrap_or_default();
        let mut stamp = next_rotation_stamp(&highest, Utc::now());
        if let Ok(persisted) = self
            .repo
            .touch_connection_rotation(&conns[winner].id, consecutive)
        {
            stamp = persisted;
        }
        conns[winner].last_used_at = Some(stamp);
        conns[winner].consecutive_use_count = Some(consecutive);
        let mut rotated = vec![conns[winner].clone()];
        rotated.extend(
            conns
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != winner)
                .map(|(_, c)| c.clone()),
        );
        rotated
    }

    /// The client account whose connections a selection may use: the one the selection names,
    /// else the one its request memo or this state serves.
    fn scope(&self, ctx: &SelectCtx) -> Option<busbar_db::repo::ClientScope> {
        ctx.client
            .clone()
            .or_else(|| ctx.memo.as_ref().and_then(busbar_db::repo::RequestMemo::client))
            .or_else(|| self.client.clone())
    }

    /// The row a request pinned, `None` when the pool serves instead. A connection outside the
    /// key's scope reads as absent, whatever its provider or lease, so no id is confirmed. A
    /// key with a model list gets one answer for an id that is unknown, another account's or
    /// another provider's: the pool serves. Only an operator key, who may know every unowned
    /// id, is told one does not exist.
    pub(crate) fn pinned_row(
        &self,
        connection_id: &str,
        provider: &str,
        ctx: &SelectCtx,
    ) -> Result<Option<ProviderConnection>, SelectError> {
        let client = self.scope(ctx);
        let client = client.as_ref().map(|client| client.key_id.as_str());
        let neutral = client.is_some() || self.model_rule;
        let row = self
            .repo
            .get_provider_connection_by_id(connection_id)
            .map_err(|e| SelectError(format!("failed to fetch connection {connection_id}: {e}")))?;
        match row {
            Some(row) if !row.in_scope(client) => Ok(None),
            Some(row) if neutral && row.provider != provider => Ok(None),
            Some(row) => Ok(Some(row)),
            None if neutral => Ok(None),
            None => Err(SelectError(format!("connection {connection_id} not found"))),
        }
    }

    /// Retrieves the best eligible connection for a provider (or the pinned one).
    pub fn get_best_connection(
        &self,
        provider: &str,
        connection_id: &str,
        exclude_ids: &[String],
        model: &str,
        ctx: &SelectCtx,
    ) -> Result<Selected, SelectError> {
        let settings = ctx
            .settings
            .clone()
            .or_else(|| self.settings().ok().map(std::sync::Arc::new));
        let mut conn: Option<ProviderConnection> = None;
        if !connection_id.is_empty()
            && let Some(pinned) = self.pinned_row(connection_id, provider, ctx)?
        {
            if pinned.provider != provider {
                return Err(SelectError(format!(
                    "connection {connection_id} belongs to provider {}, not {provider}",
                    pinned.provider
                )));
            }
            let (mut ineligible, reason) = self.pinned_connection_ineligible(
                &pinned,
                exclude_ids,
                model,
                ctx,
                settings.as_deref(),
            );
            if ineligible
                && ctx.is_probe
                && pinned.is_active == 1
                && !exclude_ids.contains(&pinned.id)
            {
                let parked = connection_requires_reauth(&pinned.data)
                    && connection_oauth_lock_until(&pinned.data)
                        .is_some_and(|until| until > Utc::now());
                if !parked
                    && (reason.starts_with("account cooldown") || reason.starts_with("model lock"))
                {
                    ineligible = false;
                }
            }
            if ineligible && ctx.is_probe && reason == "disabled" {
                return Err(SelectError(format!(
                    "connection {connection_id} is disabled; a probe is not redirected to another account"
                )));
            }
            if !ineligible {
                conn = Some(pinned);
            }
        }
        let conn = match conn {
            Some(conn) => conn,
            None => self.select_from_pool(provider, exclude_ids, model, ctx, settings.as_deref())?,
        };
        self.hydrate(conn, provider, ctx, settings.as_deref())
    }

    fn hydrate(
        &self,
        conn: ProviderConnection,
        provider: &str,
        ctx: &SelectCtx,
        settings: Option<&SettingsData>,
    ) -> Result<Selected, SelectError> {
        let mut data = if conn.id == "noauth" {
            ConnectionData {
                access_token: "public".into(),
                ..ConnectionData::default()
            }
        } else {
            parse_connection_data(&conn.data).ok_or_else(|| {
                SelectError(format!("failed to parse connection data of connection {}", conn.id))
            })?
        };
        if conn.id != "noauth" {
            data.auth_type = conn.auth_type.clone();
        }
        data.hoist_provider_specific();
        data.provider = provider.to_owned();
        // A provider-level pool binds to a connection that has none of its own (Go
        // `applyProviderProxyPool`, and the virtual no-auth row).
        crate::proxy_pool::apply_provider_proxy_pool(
            &mut data,
            &self.repo,
            settings,
            provider,
            &ctx.excluded_pools,
        );
        Ok(Selected { conn, data })
    }

    /// Mirrors the availability filter applied before a client-pinned connection is honoured:
    /// disabled rows, excluded rows, active parks and locks, model enablement, tag steers and
    /// strict model assignment.
    pub fn pinned_connection_ineligible(
        &self,
        conn: &ProviderConnection,
        exclude_ids: &[String],
        model: &str,
        ctx: &SelectCtx,
        settings: Option<&SettingsData>,
    ) -> (bool, String) {
        let scope = self.scope(ctx);
        if !conn.in_scope(scope.as_ref().map(|client| client.key_id.as_str())) {
            return (true, "not an account of this key".into());
        }
        // The active switch is the operator's; a client's own switch is `clientActive`.
        if scope.is_none() && conn.is_active != 1 {
            return (true, "disabled".into());
        }
        if exclude_ids.contains(&conn.id) {
            return (true, "excluded".into());
        }
        if !ctx.service_kind.is_empty()
            && !busbar_db::repo::is_connection_media_active(&conn.data, Some(&ctx.service_kind))
        {
            return (true, format!("media disabled for {}", ctx.service_kind));
        }
        let now = Utc::now();
        if let Some(until) = binding_park_blocked(conn, now) {
            return (
                true,
                format!(
                    "account cooldown until {}",
                    until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                ),
            );
        }
        if let Some(until) = account_park_blocked(conn).filter(|until| *until > now) {
            return (
                true,
                format!(
                    "account cooldown until {}",
                    until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                ),
            );
        }
        if model.is_empty() {
            return (false, String::new());
        }
        let lock_key = canonical_lock_model(&conn.provider, model);
        if model_locked_data(&conn.data, &lock_key) {
            return (true, format!("model lock {lock_key}"));
        }
        if lock_key != model && model_locked_data(&conn.data, model) {
            return (true, format!("model lock {model}"));
        }
        if quota_cache_blocked(&conn.provider, &conn.id, model) {
            return (true, "quota cache".into());
        }
        if !codex_account_serves_model(conn, model) {
            return (true, "model not enabled on account".into());
        }
        if ctx.routing_tags.armed()
            && !matches_routing_tags(
                &connection_routing_tags(Some(conn)),
                &ctx.routing_tags.tags,
                &ctx.routing_tags.match_mode,
            )
        {
            return (
                true,
                format!("routing tags {}", ctx.routing_tags.tags.join(",")),
            );
        }
        if filter_connections_for_model(&conn.provider, vec![conn.clone()], model, settings)
            .is_empty()
        {
            return (true, "strict model assignment".into());
        }
        (false, String::new())
    }

    /// Go `borrowZenKeyForGo`: the paid go lane shares its backend account with opencode-zen, so
    /// with no go connection configured the key is borrowed from an active zen connection. Only
    /// the key crosses over (the row keeps the zen identity for logging; provider, base URL and
    /// lanes stay go). The zen row is chosen through the standard path, so health, stickiness and
    /// exclusions apply.
    pub fn borrow_zen_key_for_go(
        &self,
        exclude_ids: &[String],
        model: &str,
        ctx: &SelectCtx,
    ) -> Result<ProviderConnection, SelectError> {
        let scope = self.scope(ctx);
        let zen = self
            .repo
            .get_provider_connections_in_scope(
                "opencode-zen",
                true,
                scope.as_ref().map(|client| client.key_id.as_str()),
            )
            .map_err(|e| {
                SelectError(format!("failed to query connections for opencode-zen: {e}"))
            })?;
        for candidate in zen {
            let Ok(picked) =
                self.get_best_connection("opencode-zen", &candidate.id, exclude_ids, model, ctx)
            else {
                continue;
            };
            let key = if picked.data.api_key.is_empty() {
                &picked.data.access_token
            } else {
                &picked.data.api_key
            };
            if key.is_empty() {
                continue;
            }
            let mut borrowed = picked.conn.clone();
            borrowed.provider = "opencode-go".into();
            borrowed.data = serde_json::json!({ "apiKey": key }).to_string();
            return Ok(borrowed);
        }
        Err(SelectError(
            "no active opencode-zen connection with an API key".into(),
        ))
    }

    fn select_from_pool(
        &self,
        provider: &str,
        exclude_ids: &[String],
        model: &str,
        ctx: &SelectCtx,
        settings: Option<&SettingsData>,
    ) -> Result<ProviderConnection, SelectError> {
        let scope = self.scope(ctx);
        let client = scope.as_ref().map(|client| client.key_id.as_str());
        let query = |name: &str| {
            match &ctx.memo {
                Some(memo) => self.repo.provider_connections_for_request(memo, name, true),
                None => self.repo.get_provider_connections_in_scope(name, true, client),
            }
            .map(|mut connections| {
                connections.retain(|connection| connection.in_scope(client));
                connections
            })
            .map_err(|e| SelectError(format!("failed to query connections for {name}: {e}")))
        };
        let mut connections = query(provider)?;
        if connections.is_empty()
            && let Some(fallback) = credential_fallback(provider)
            && let Ok(fallback_conns) = query(fallback)
            && !fallback_conns.is_empty()
        {
            connections = fallback_conns;
        }
        if connections.is_empty() {
            if provider == "opencode-go"
                && let Ok(borrowed) = self.borrow_zen_key_for_go(exclude_ids, model, ctx)
            {
                return Ok(borrowed);
            }
            // A client key with a model list reaches a no-auth provider only if the list names it.
            if scope_allows_no_auth(scope.as_ref(), provider)
                && busbar_providers::registry::get(provider).is_some_and(|cfg| cfg.no_auth)
            {
                let mut virtual_conn: ProviderConnection =
                    serde_json::from_value(serde_json::json!({
                        "id": "noauth", "provider": provider, "authType": "", "name": "Public",
                        "isActive": 1, "createdAt": "", "updatedAt": ""
                    }))
                    .map_err(|e| SelectError(e.to_string()))?;
                // Go's virtual connection carries `AccessToken: "public"`; an empty blob would
                // not decode at the executor.
                virtual_conn.data = r#"{"accessToken":"public"}"#.to_owned();
                return Ok(virtual_conn);
            }
            return Err(SelectError(format!(
                "no active connections for provider: {provider}"
            )));
        }
        connections = filter_connections_for_model(provider, connections, model, settings);
        if connections.is_empty() {
            return Err(SelectError(format!(
                "no connection assigned to model {model} for provider {provider} under strict assignment"
            )));
        }
        if provider == "codex" && !model.is_empty() {
            connections.retain(|conn| codex_account_serves_model(conn, model));
            if connections.is_empty() {
                return Err(SelectError(format!(
                    "no connection for provider {provider} has model {model} enabled"
                )));
            }
        }
        if provider == "azure" && !model.is_empty() {
            connections = filter_azure_deployment_pools(provider, connections, model);
            if connections.is_empty() {
                return Err(SelectError(format!(
                    "no azure connection owns deployment {model}"
                )));
            }
        }
        connections = filter_expired_qoder_connections(provider, connections);
        if connections.is_empty() {
            return Err(SelectError(format!(
                "no active connections for provider: {provider}"
            )));
        }
        if ctx.routing_tags.armed() {
            connections = filter_connections_by_routing_tags(connections, &ctx.routing_tags);
            if connections.is_empty() {
                return Err(SelectError(format!(
                    "no connection for provider {provider} matches routing tags {}",
                    ctx.routing_tags.tags.join(",")
                )));
            }
        }
        if !ctx.service_kind.is_empty() {
            connections.retain(|conn| {
                busbar_db::repo::is_connection_media_active(&conn.data, Some(&ctx.service_kind))
            });
            if connections.is_empty() {
                return Err(SelectError(format!(
                    "no active connections for provider: {provider}"
                )));
            }
        }
        let exclude: HashSet<String> = exclude_ids.iter().cloned().collect();
        let strategy = conn_rotation_strategy(settings, provider);
        let has_strategy =
            !strategy.rotate_strategy.is_empty() && strategy.rotate_strategy != "none";
        let affinity = affinity_kind(&strategy, provider);
        let now = Utc::now();
        let session = if ctx.is_probe || affinity.is_none() { "" } else { ctx.session_id.as_str() };
        let binds = affinity == Some(true);
        // A bound conversation stays on its account and leaves the rotation alone; the strategy
        // stamps the row it picks, so running it here would cost another session its turn.
        if let Some(bound) = self.session_affinity.get(provider, model, session) {
            // A conversation that only prefers its account moves off a full one; a bound one
            // stays.
            let full = if binds {
                Vec::new()
            } else {
                over_cap(&connections, |conn| {
                    !exclude.contains(&conn.id) && !connection_model_blocked(conn, provider, model)
                })
            };
            let usable = connections.iter().find(|conn| {
                conn.id == bound
                    && !full.contains(&conn.id)
                    && !exclude.contains(&conn.id)
                    && codex_account_serves_model(conn, model)
                    && !connection_model_blocked(conn, provider, model)
                    && binding_park_blocked(conn, now).is_none()
                    && account_park_blocked(conn).is_none_or(|until| until <= now)
            });
            if let Some(conn) = usable {
                self.session_affinity.bind(provider, model, session, &conn.id, binds);
                return Ok(conn.clone());
            }
            // A conversation-bound provider's account still owns the conversation while it cools
            // down, so `evict` keeps those.
            self.session_affinity.evict(provider, model, session);
        }
        connections = filter_codex_quota_exhausted(provider, connections);
        // The cap weighs only the accounts that could serve: a locked sibling is no room.
        let full = split_full(&mut connections, |conn| {
            !exclude.contains(&conn.id)
                && !connection_model_blocked(conn, provider, model)
                && binding_park_blocked(conn, now).is_none()
                && account_park_blocked(conn).is_none_or(|until| until <= now)
        });
        let ranked = crate::lanes::codex::rank_by_plan(provider, &mut connections, settings);
        if !ranked && connections.len() > 1 && has_strategy {
            let mut effective = strategy.clone();
            if !session.is_empty() {
                effective.sticky_limit = 1;
            }
            connections = self.apply_connection_strategy(&mut connections, &effective);
        }
        connections.extend(full);
        let mut cooldown_until: Option<DateTime<Utc>> = None;
        let mut in_cooldown: Vec<ProviderConnection> = Vec::new();
        let mut note = |until: DateTime<Utc>,
                        conn: &ProviderConnection,
                        bucket: &mut Vec<ProviderConnection>| {
            bucket.push(conn.clone());
            if cooldown_until.is_none_or(|earliest| until < earliest) {
                cooldown_until = Some(until);
            }
        };
        let mut chosen: Option<ProviderConnection> = None;
        for conn in &connections {
            if exclude.contains(&conn.id) || !codex_account_serves_model(conn, model) {
                continue;
            }
            if connection_requires_reauth(&conn.data)
                && let Some(until) = connection_oauth_lock_until(&conn.data).filter(|u| *u > now)
            {
                note(until, conn, &mut in_cooldown);
                continue;
            }
            if !ctx.is_probe {
                if connection_model_blocked(conn, provider, model) {
                    continue;
                }
                if let Some(until) = binding_park_blocked(conn, now) {
                    note(until, conn, &mut in_cooldown);
                    continue;
                }
                if let Some(until) = account_park_blocked(conn).filter(|until| *until > now)
                    && ignored_account_park(conn, now).is_none()
                {
                    note(until, conn, &mut in_cooldown);
                    continue;
                }
            }
            chosen = Some(conn.clone());
            break;
        }
        if chosen.is_none()
            && let Some((forced, _)) = force_min_cooldown_connection(
                &in_cooldown,
                &exclude,
                model,
                settings,
                ctx.force_fallback_env.as_deref(),
            )
        {
            chosen = Some(forced.clone());
        }
        let chosen = chosen.ok_or_else(|| match cooldown_until {
            Some(until) => SelectError(format!(
                "no available connections for provider: {provider} (all in cooldown, earliest reset {})",
                until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            )),
            None => SelectError(format!("no available connections for provider: {provider} (all excluded)")),
        })?;
        self.session_affinity.bind(provider, model, session, &chosen.id, binds);
        Ok(chosen)
    }
}
