//! Provider-level proxy pools: which pool a request leaves through, which proxy of that pool, and
//! which proxies a provider has refused (Go `connections_pool.go`, `connections_proxy.go`
//! `nextProxyURL`, `proxy_cooldown.go`, `proxy_pool_walk.go`).
//!
//! Selection is process-global state keyed by provider: a refusal is one provider's verdict on one
//! egress, never a fact about the proxy itself.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use busbar_db::repo::{ProxyPool, Repo, is_proxy_pool_rotation};
use busbar_db::settings::SettingsData;
use parking_lot::Mutex;
use rand::Rng;

use crate::conn_data::ConnectionData;
use crate::retry::{MAX_RESET_COOLDOWN, UpstreamFailure, retry_after_wait};

/// Bound on each cooldown map: a pool rotating through distinct URLs must not grow it forever.
pub const PROXY_COOLDOWN_ENTRIES: usize = 2048;
/// How long a proxy socket that failed at the transport layer stays out of rotation.
pub const DEAD_PROXY_COOLDOWN: Duration = Duration::from_secs(5 * 60);
/// Ceiling for an OpenCode free-tier refusal parked against one proxy.
pub const OPENCODE_PROXY_MAX_COOLDOWN: Duration = Duration::from_secs(6 * 3600);
/// Longest a whole-walk may hold one client request.
pub const PROXY_WALK_BUDGET: Duration = Duration::from_secs(180);
/// Safety bound on egress retries per request.
pub const MAX_PROXY_WALK_STEPS: usize = 1024;
/// How long the reachability dial of a failed proxy may take.
pub const PROXY_EGRESS_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// The pool binding was dropped on purpose (every pool already refused this turn): the attempt
/// goes out unbound rather than failing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoUsablePool;

// ---------------------------------------------------------------------------------------------
// Cooldowns
// ---------------------------------------------------------------------------------------------

/// Which providers record refusals (Go `hasProxyCooldownSupport`): only the OpenCode free tier.
pub fn has_proxy_cooldown_support(provider: &str) -> bool {
    matches!(provider, "opencode" | "opencode-go" | "opencode-zen")
}

/// How long a provider's refusal may park one proxy (Go `proxyCooldownCeiling`).
pub fn proxy_cooldown_ceiling(provider: &str) -> Duration {
    if has_proxy_cooldown_support(provider) {
        OPENCODE_PROXY_MAX_COOLDOWN
    } else {
        MAX_RESET_COOLDOWN
    }
}

/// The aliases of one upstream share a single cooldown entry.
fn canonical_proxy_provider(provider: &str) -> &str {
    if has_proxy_cooldown_support(provider) {
        "opencode"
    } else {
        provider
    }
}

fn cooldown_key(provider: &str, subject: &str) -> String {
    format!("{}\0{subject}", canonical_proxy_provider(provider))
}

#[derive(Default)]
struct Cooldowns {
    proxies: HashMap<String, Instant>,
    pools: HashMap<String, Instant>,
}

static COOLDOWNS: LazyLock<Mutex<Cooldowns>> = LazyLock::new(Mutex::default);

/// Whether `proxy_url` is parked for `provider`. Expiry is lazy: checked on read.
pub fn proxy_cooling_down(provider: &str, proxy_url: &str, now: Instant) -> bool {
    if proxy_url.is_empty() {
        return false;
    }
    let key = cooldown_key(provider, proxy_url);
    let mut cooldowns = COOLDOWNS.lock();
    match cooldowns.proxies.get(&key) {
        Some(until) if now < *until => true,
        Some(_) => {
            cooldowns.proxies.remove(&key);
            false
        }
        None => false,
    }
}

/// Drops expired entries, and when the map is still full evicts the soonest-expiring one:
/// forgetting a cooldown can never send a request to an egress that was never refused.
fn make_room(map: &mut HashMap<String, Instant>, now: Instant) {
    if map.len() < PROXY_COOLDOWN_ENTRIES {
        return;
    }
    map.retain(|_, until| now < *until);
    if map.len() >= PROXY_COOLDOWN_ENTRIES
        && let Some(oldest) = map
            .iter()
            .min_by_key(|(_, until)| **until)
            .map(|(key, _)| key.clone())
    {
        map.remove(&oldest);
    }
}

/// Records that `provider` refused `proxy_url` until `now + window`. A window only ever extends,
/// and a non-positive one parks nothing: an upstream that names no window must not park an egress.
pub fn park_proxy_cooling(provider: &str, proxy_url: &str, window: Duration, now: Instant) {
    if proxy_url.is_empty() || window.is_zero() {
        return;
    }
    let key = cooldown_key(provider, proxy_url);
    let until = now + window;
    let mut cooldowns = COOLDOWNS.lock();
    if cooldowns.proxies.get(&key).is_some_and(|held| *held > until) {
        return;
    }
    make_room(&mut cooldowns.proxies, now);
    cooldowns.proxies.insert(key, until);
}

/// Whether every URL of `pool_id` is parked for `provider` (checked in memory during multi-pool
/// rotation so exhausted single-URL pools cost no query).
pub fn pool_cooling_down(provider: &str, pool_id: &str, now: Instant) -> bool {
    if pool_id.is_empty() {
        return false;
    }
    let key = cooldown_key(provider, pool_id);
    let mut cooldowns = COOLDOWNS.lock();
    match cooldowns.pools.get(&key) {
        Some(until) if now < *until => true,
        Some(_) => {
            cooldowns.pools.remove(&key);
            false
        }
        None => false,
    }
}

/// Parks `pool` as a whole when every one of its URLs is cooling, expiring when the earliest
/// becomes eligible again.
pub fn sync_pool_cooldown(provider: &str, pool: &ProxyPool, now: Instant) {
    if pool.id.is_empty() || pool.urls.is_empty() || !has_proxy_cooldown_support(provider) {
        return;
    }
    let mut cooldowns = COOLDOWNS.lock();
    let mut earliest: Option<Instant> = None;
    for url in &pool.urls {
        match cooldowns.proxies.get(&cooldown_key(provider, url)) {
            Some(until) if now < *until => {
                earliest = Some(earliest.map_or(*until, |held| held.min(*until)));
            }
            _ => return,
        }
    }
    if let Some(earliest) = earliest {
        make_room(&mut cooldowns.pools, now);
        cooldowns
            .pools
            .insert(cooldown_key(provider, &pool.id), earliest);
    }
}

/// Clears every cooldown (the process-global state outlives a test otherwise).
pub fn reset_proxy_cooldowns() {
    let mut cooldowns = COOLDOWNS.lock();
    cooldowns.proxies.clear();
    cooldowns.pools.clear();
}

/// Number of parked proxies, for the bound check.
pub fn proxy_cooldown_len() -> usize {
    COOLDOWNS.lock().proxies.len()
}

/// Removes the userinfo from a proxy URL so it can be logged and stored as a label (Go
/// `redactProxyURL`).
pub fn redact_proxy_url(raw: &str) -> String {
    let raw = raw.trim();
    let Some(at) = raw.rfind('@') else {
        return raw.to_owned();
    };
    match raw.find("://") {
        Some(scheme_end) if at >= scheme_end => {
            format!("{}***{}", &raw[..scheme_end + 3], &raw[at..])
        }
        _ => raw.to_owned(),
    }
}

/// Parks the proxy a refused request just used, for the wait the upstream named clamped by the
/// provider's ceiling (Go `parkRefusedProxy`). Nothing is parked without a stated window.
pub fn park_refused_proxy(provider: &str, proxy_url: &str, failure: &UpstreamFailure) {
    if !has_proxy_cooldown_support(provider) || proxy_url.is_empty() {
        return;
    }
    let Some(wait) = retry_after_wait(failure) else {
        return;
    };
    let wait = wait.min(proxy_cooldown_ceiling(provider));
    park_proxy_cooling(provider, proxy_url, wait, Instant::now());
    tracing::warn!(
        provider,
        proxy = %redact_proxy_url(proxy_url),
        cooldown = ?wait,
        "proxy parked for provider after refusal"
    );
}

/// [`park_refused_proxy`] plus the pool-level entry; a refusal with no stated window still parks
/// the proxy for a short default so the next request prefers healthy pools.
pub fn park_refused_proxy_with_pool(
    provider: &str,
    proxy_url: &str,
    pool: &ProxyPool,
    failure: &UpstreamFailure,
) {
    if !has_proxy_cooldown_support(provider) || proxy_url.is_empty() {
        return;
    }
    if retry_after_wait(failure).is_some() {
        park_refused_proxy(provider, proxy_url, failure);
    } else {
        park_proxy_cooling(provider, proxy_url, DEAD_PROXY_COOLDOWN, Instant::now());
    }
    sync_pool_cooldown(provider, pool, Instant::now());
}

/// Parks an unreachable proxy socket so later requests do not keep stalling on it.
pub fn park_dead_proxy_with_pool(provider: &str, proxy_url: &str, pool: &ProxyPool) {
    if !has_proxy_cooldown_support(provider) || proxy_url.is_empty() {
        return;
    }
    let now = Instant::now();
    park_proxy_cooling(provider, proxy_url, DEAD_PROXY_COOLDOWN, now);
    sync_pool_cooldown(provider, pool, now);
    tracing::warn!(
        provider,
        proxy = %redact_proxy_url(proxy_url),
        pool = %pool.id,
        "proxy parked after transport failure"
    );
}

// ---------------------------------------------------------------------------------------------
// Which pool
// ---------------------------------------------------------------------------------------------

static CURSORS: LazyLock<Mutex<HashMap<String, Arc<AtomicU64>>>> = LazyLock::new(Mutex::default);

/// One round-robin cursor per provider, keyed by canonical id so `oc` and `opencode` advance
/// together while two providers rotating at once do not move each other.
pub fn pool_rotation_cursor(provider: &str) -> Arc<AtomicU64> {
    let key = busbar_providers::registry::resolve_alias(provider).to_owned();
    CURSORS.lock().entry(key).or_default().clone()
}

/// Forgets a provider's cursor so the next call starts at a known position.
pub fn reset_pool_rotation_cursor(provider: &str) {
    CURSORS
        .lock()
        .remove(busbar_providers::registry::resolve_alias(provider));
}

/// Only ever moves the cursor forward: a slower caller whose scan landed earlier must not pull it
/// back over positions a faster one has consumed.
pub fn advance_pool_cursor_past(cursor: &AtomicU64, target: u64) {
    cursor.fetch_max(target, Ordering::AcqRel);
}

/// Picks the next pool for a provider under a rotation strategy, never one in `excluded` (Go
/// `rotatedActiveProxyPoolWithin`).
pub fn rotated_active_proxy_pool_within(
    repo: &Repo,
    provider: &str,
    strategy: &str,
    excluded: &HashSet<String>,
) -> Result<String, NoUsablePool> {
    let Ok(all) = repo.active_pool_ids() else {
        return Ok(String::new());
    };
    if all.is_empty() {
        return Ok(String::new());
    }
    let cooling_aware = has_proxy_cooldown_support(provider);
    let now = Instant::now();

    if strategy.trim().eq_ignore_ascii_case("random") {
        let usable: Vec<&String> = all.iter().filter(|id| !excluded.contains(*id)).collect();
        if usable.is_empty() {
            return Err(NoUsablePool);
        }
        let fresh: Vec<&String> = usable
            .iter()
            .copied()
            .filter(|id| !cooling_aware || !pool_cooling_down(provider, id, now))
            .collect();
        let from = if fresh.is_empty() { &usable } else { &fresh };
        return Ok(from[rand::rng().random_range(0..from.len())].clone());
    }

    // Scan forward over the stable list from the claimed position instead of indexing a filtered
    // copy: dropping an entry shifts every later index while the cursor advances, which skipped
    // every second pool.
    let cursor = pool_rotation_cursor(provider);
    let n = all.len() as u64;
    // `fetch_add` claims a position per caller; a load followed by a store hands two concurrent
    // callers the same pool.
    let start = cursor.fetch_add(1, Ordering::AcqRel);
    let scan = |skip_cooling: bool| {
        (0..n).find_map(|offset| {
            let id = &all[((start + offset) % n) as usize];
            if excluded.contains(id) || (skip_cooling && pool_cooling_down(provider, id, now)) {
                return None;
            }
            advance_pool_cursor_past(&cursor, start + offset + 1);
            Some(id.clone())
        })
    };
    if cooling_aware && let Some(id) = scan(true) {
        return Ok(id);
    }
    scan(false).ok_or(NoUsablePool)
}

/// Settings keys a provider's pool may be stored under, most specific first: the id as given, its
/// dashboard alias, the canonical id, and the provider sharing its upstream account pool (Go
/// `providerStrategyKeys`).
pub fn provider_strategy_keys(provider: &str) -> Vec<&str> {
    use busbar_providers::registry::{provider_alias, resolve_alias};
    let counterpart = match provider {
        "cline" => "clinepass",
        "clinepass" => "cline",
        _ => "",
    };
    let canonical = resolve_alias(provider);
    let mut keys = vec![provider];
    for key in [
        provider_alias(provider),
        canonical,
        provider_alias(canonical),
        counterpart,
        provider_alias(counterpart),
    ] {
        if !key.is_empty() && !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

/// The provider-level pool one attempt should use (Go `resolveProviderProxyPoolIDFrom`).
/// `excluded` carries the pools already refused during this turn, so a rotated attempt never
/// lands back on an egress that just failed.
pub fn resolve_provider_proxy_pool_id(
    repo: &Repo,
    provider: &str,
    excluded: &HashSet<String>,
    settings: Option<&SettingsData>,
) -> Result<String, NoUsablePool> {
    let Some(settings) = settings else {
        return Ok(String::new());
    };
    let (mut single, mut rotate) = ("", "");
    for key in provider_strategy_keys(provider) {
        let Some(strategy) = settings.provider_strategies.get(key) else {
            continue;
        };
        if single.is_empty()
            && !strategy.proxy_pool_id.is_empty()
            && strategy.proxy_pool_id != "__none__"
        {
            single = &strategy.proxy_pool_id;
        }
        if rotate.is_empty() && is_proxy_pool_rotation(&strategy.proxy_rotate_strategy) {
            rotate = &strategy.proxy_rotate_strategy;
        }
    }
    // Pool rotation is a NoAuth-provider feature: on a keyed provider the same key holds ACCOUNT
    // rotation. The exception is a live exclusion set, which the loop only fills after an OpenCode
    // free-tier refusal, and rotating to the next egress is exactly the fix for that refusal.
    if !rotate.is_empty()
        && (busbar_providers::aliases::is_no_auth_provider(provider) || !excluded.is_empty())
    {
        let id = rotated_active_proxy_pool_within(repo, provider, rotate, excluded)?;
        if !id.is_empty() {
            return Ok(id);
        }
    }
    if excluded.contains(single) {
        return Err(NoUsablePool);
    }
    Ok(single.to_owned())
}

/// [`resolve_provider_proxy_pool_id`] reading its own settings and excluding nothing (Go
/// `ResolveProviderProxyPoolID`), for callers that hold no request.
pub fn resolve_provider_proxy_pool(repo: &Repo, provider: &str) -> String {
    let settings = repo.settings_for_request(&busbar_db::repo::RequestMemo::new());
    resolve_provider_proxy_pool_id(repo, provider, &HashSet::new(), settings.as_deref())
        .unwrap_or_default()
}

/// The rotation a connection asks for by storing one of these markers where a pool id goes, so
/// each request leaves through another active pool.
pub fn connection_pool_rotation(pool_id: &str) -> Option<&'static str> {
    match pool_id {
        "__rotate_random__" => Some("random"),
        "__rotate_rr__" => Some("round-robin"),
        _ => None,
    }
}

/// The next pool of a connection that rotates. A Vercel relay cuts a stream after 60 s, so it is
/// used only when no other pool is left.
fn rotated_connection_pool(
    repo: &Repo,
    provider: &str,
    strategy: &str,
    excluded: &HashSet<String>,
) -> Result<String, NoUsablePool> {
    let first = rotated_active_proxy_pool_within(repo, provider, strategy, excluded)?;
    let mut skipped = excluded.clone();
    let mut pick = first.clone();
    while !pick.is_empty()
        && matches!(repo.get_proxy_pool(&pick), Ok(Some(pool)) if pool.r#type == "vercel")
    {
        skipped.insert(pick);
        match rotated_active_proxy_pool_within(repo, provider, strategy, &skipped) {
            Ok(next) => pick = next,
            Err(NoUsablePool) => return Ok(first),
        }
    }
    Ok(pick)
}

/// Binds the provider-level pool to a connection that has none of its own (Go
/// `applyProviderProxyPool`). An explicit per-connection binding wins unless that pool already
/// refused this turn; with every pool excluded the binding is dropped.
pub fn apply_provider_proxy_pool(
    data: &mut ConnectionData,
    repo: &Repo,
    settings: Option<&SettingsData>,
    provider: &str,
    excluded: &HashSet<String>,
) {
    if let Some(strategy) = connection_pool_rotation(&data.proxy_pool_id) {
        data.proxy_rotate = Some(strategy);
        // With no pool left the marker stays and the egress refuses it: never the host's own IP.
        if let Ok(pool) = rotated_connection_pool(repo, provider, strategy, excluded)
            && !pool.is_empty()
        {
            data.proxy_pool_id = pool;
        }
        return;
    }
    if !data.proxy_pool_id.is_empty() {
        if !excluded.contains(&data.proxy_pool_id) {
            return;
        }
        data.proxy_pool_id.clear();
    }
    if let Ok(pool) = resolve_provider_proxy_pool_id(repo, provider, excluded, settings)
        && !pool.is_empty()
    {
        data.proxy_pool_id = pool;
    }
}

// ---------------------------------------------------------------------------------------------
// Which proxy of the pool
// ---------------------------------------------------------------------------------------------

static URL_CURSORS: LazyLock<Mutex<HashMap<String, Arc<AtomicU64>>>> =
    LazyLock::new(Mutex::default);

/// The pool's next URL by round robin. The cursor lives here, keyed by pool id, because pool rows
/// are read fresh on every attempt and a cursor on the row would restart each time.
pub fn next_pool_url(pool: &ProxyPool) -> &str {
    if pool.urls.is_empty() {
        return "";
    }
    let cursor = URL_CURSORS.lock().entry(pool.id.clone()).or_default().clone();
    let index = cursor.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    &pool.urls[(index % pool.urls.len() as u64) as usize]
}

/// Whether any proxy of the pool is parked for `provider`; lets the no-cooldown case skip the scan.
fn pool_has_cooling_proxy(provider: &str, pool: &ProxyPool) -> bool {
    let now = Instant::now();
    pool.urls
        .iter()
        .any(|url| proxy_cooling_down(provider, url, now))
}

/// Picks the proxy of `pool` this request should dial, skipping proxies it must not use: one
/// parked by an earlier refusal (outlives the request) and one this turn already spent
/// (`refused`, does not). `""` means every proxy is spent for this turn (Go `selectProxyURL`).
///
/// With nothing disqualified the plain rotation applies, and when everything is merely cooling
/// the request still has to leave: going direct would publish the host's real IP.
pub fn select_proxy_url(
    provider: &str,
    pool: &ProxyPool,
    refused: &HashSet<String>,
    refuse_only: bool,
) -> String {
    let cooling_aware = !provider.is_empty() && has_proxy_cooldown_support(provider);
    if refused.is_empty()
        && (refuse_only || !cooling_aware || !pool_has_cooling_proxy(provider, pool))
    {
        return next_pool_url(pool).to_owned();
    }
    let now = Instant::now();
    let attempts = pool.urls.len() + 1;
    // Pass 1: neither spent this turn nor cooling.
    if !refuse_only && cooling_aware {
        for _ in 0..attempts {
            let candidate = next_pool_url(pool);
            if !refused.contains(candidate) && !proxy_cooling_down(provider, candidate, now) {
                return candidate.to_owned();
            }
        }
    }
    // Pass 2: every remaining proxy is cooling, so any unspent one.
    for _ in 0..attempts {
        let candidate = next_pool_url(pool);
        if !refused.contains(candidate) {
            return candidate.to_owned();
        }
    }
    if refused.is_empty() {
        next_pool_url(pool).to_owned()
    } else {
        String::new()
    }
}

/// Whether the pool holds a proxy not yet refused this turn, without moving its cursor.
pub fn pool_has_unrefused_url(refused: &HashSet<String>, pool: &ProxyPool) -> bool {
    pool.is_active && pool.urls.iter().any(|url| !refused.contains(url))
}

// ---------------------------------------------------------------------------------------------
// The walk
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct WalkState {
    /// Pools that refused this turn; outlives one connection so the next account does not land
    /// back on them.
    excluded_pools: HashSet<String>,
    /// Per pool, the proxies already spent by this connection's attempts.
    refused: HashMap<String, HashSet<String>>,
    /// The connection under walk and the pool its selection bound it to.
    connection_id: String,
    bound_pool: String,
    /// The pool the walk moved to; wins over the binding.
    pool_override: String,
    /// What the last resolved attempt left through.
    resolved_pool: String,
    resolved_url: String,
}

/// Egress state of one request that spans its attempts: the executor resolves the egress deep
/// inside the dial, and the failover loop above it has to know which proxy that was.
#[derive(Default)]
pub struct ProxyWalk {
    state: Mutex<WalkState>,
}

tokio::task_local! {
    static WALK: Arc<ProxyWalk>;
}

impl ProxyWalk {
    /// The walk the current attempt runs under, if any.
    pub fn current() -> Option<Arc<ProxyWalk>> {
        WALK.try_with(Arc::clone).ok()
    }

    /// Runs `future` with this walk as the current one.
    // Not an `async fn`: that would hold `future` twice, as its argument and inside the scope.
    pub fn scope<F: std::future::Future>(self: &Arc<Self>, future: F) -> impl Future<Output = F::Output> + use<F> {
        WALK.scope(self.clone(), future)
    }

    /// Runs `body` with this walk as the current one.
    pub fn sync_scope<R>(self: &Arc<Self>, body: impl FnOnce() -> R) -> R {
        WALK.sync_scope(self.clone(), body)
    }

    /// A new connection starts clean; the pools that refused earlier stay excluded.
    pub fn begin_connection(&self, connection_id: &str, bound_pool: &str) {
        let mut state = self.state.lock();
        state.connection_id = connection_id.to_owned();
        state.bound_pool = bound_pool.to_owned();
        state.refused.clear();
        state.pool_override.clear();
        state.resolved_pool.clear();
        state.resolved_url.clear();
    }

    /// A new attempt names its egress afresh.
    pub fn begin_attempt(&self) {
        let mut state = self.state.lock();
        state.resolved_pool.clear();
        state.resolved_url.clear();
    }

    pub fn excluded_pools(&self) -> HashSet<String> {
        self.state.lock().excluded_pools.clone()
    }

    pub fn exclude_pool(&self, pool_id: &str) {
        self.state.lock().excluded_pools.insert(pool_id.to_owned());
    }

    /// The pool `connection_id` leaves through: where the walk moved it, else what its selection
    /// bound. `None` for a connection the walk is not on.
    pub fn pool_for(&self, connection_id: &str) -> Option<String> {
        let state = self.state.lock();
        (state.connection_id == connection_id).then(|| {
            if state.pool_override.is_empty() {
                state.bound_pool.clone()
            } else {
                state.pool_override.clone()
            }
        })
    }

    pub fn refused_for(&self, pool_id: &str) -> HashSet<String> {
        self.state
            .lock()
            .refused
            .get(pool_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Records the egress the resolver just picked.
    pub fn note_resolved(&self, pool_id: &str, proxy_url: &str) {
        let mut state = self.state.lock();
        state.resolved_pool = pool_id.to_owned();
        state.resolved_url = proxy_url.to_owned();
    }

    pub fn resolved(&self) -> (String, String) {
        let state = self.state.lock();
        (state.resolved_pool.clone(), state.resolved_url.clone())
    }

    /// Records that the turn's current proxy answered with a free-tier refusal, so the next
    /// selection moves to a different egress (Go `refuseProxy`). A dead socket or a 5xx is not
    /// recorded: it may be the upstream's fault.
    pub fn refuse_current(&self) {
        let mut state = self.state.lock();
        if state.resolved_url.is_empty() || state.resolved_pool.is_empty() {
            return;
        }
        let (pool, url) = (state.resolved_pool.clone(), state.resolved_url.clone());
        state.refused.entry(pool).or_default().insert(url);
    }

    /// Moves the walk to another pool.
    fn move_to_pool(&self, pool_id: &str) {
        let mut state = self.state.lock();
        state.pool_override = pool_id.to_owned();
        state.resolved_pool = pool_id.to_owned();
        state.resolved_url.clear();
    }

    fn forget_resolved_url(&self) {
        self.state.lock().resolved_url.clear();
    }
}

/// Where the walk goes after one proxy was spent.
pub enum WalkTarget {
    /// Another proxy of the pool the walk is on.
    SamePool,
    /// Another pool.
    Pool(Arc<ProxyPool>),
}

/// Records the just-failed proxy and selects the next egress: any remaining unrefused proxy of the
/// current pool, and once that is exhausted (immediately so for single-URL imported pools) the next
/// active pool of the connection's own rotation (`rotate`) or the provider-level one (Go
/// `advanceWalkTarget`). `None` ends the walk.
pub fn advance_walk_target(
    repo: &Repo,
    walk: &ProxyWalk,
    provider: &str,
    pool: &ProxyPool,
    rotate: Option<&str>,
    settings: Option<&SettingsData>,
    pools: &mut HashMap<String, Option<Arc<ProxyPool>>>,
) -> Option<WalkTarget> {
    walk.refuse_current();
    let (current, _) = walk.resolved();
    if pool_has_unrefused_url(&walk.refused_for(&current), pool) {
        walk.forget_resolved_url();
        return Some(WalkTarget::SamePool);
    }
    if !current.is_empty() {
        walk.exclude_pool(&current);
    }
    loop {
        let excluded = walk.excluded_pools();
        let next = match rotate {
            Some(strategy) => rotated_connection_pool(repo, provider, strategy, &excluded),
            None => resolve_provider_proxy_pool_id(repo, provider, &excluded, settings),
        }
        .ok()?;
        if next.is_empty() || excluded.contains(&next) {
            return None;
        }
        let row = pools
            .entry(next.clone())
            .or_insert_with(|| repo.get_proxy_pool(&next).ok().flatten().map(Arc::new));
        let usable = row
            .clone()
            .filter(|row| row.is_active && !row.urls.is_empty())
            .filter(|row| pool_has_unrefused_url(&walk.refused_for(&next), row));
        let Some(usable) = usable else {
            walk.exclude_pool(&next);
            continue;
        };
        walk.move_to_pool(&next);
        return Some(WalkTarget::Pool(usable));
    }
}

/// Recognises dial and tunnel failures of a proxied attempt without spending a probe dial.
pub fn is_proxy_transport_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains(busbar_executor::STRICT_PROXY_REQUIRED)
        || [
            "connection refused",
            "connection reset",
            "connection closed",
            "connection aborted",
            "broken pipe",
            "network is unreachable",
            "host is unreachable",
            "timed out",
            "timeout",
            "socks ",
            "socks5",
            "proxyconnect",
            "proxy connect",
            "connect tunnel failed",
            "tunnel",
            "proxy authentication required",
        ]
        .iter()
        .any(|token| lower.contains(token))
}

/// Whether the proxy the request just used cannot be dialed at all (Go `proxyEgressIsDead`): a
/// socket that refuses its own address would refuse any target.
pub async fn proxy_egress_is_dead(proxy_url: &str) -> bool {
    let Some(parsed) = url::Url::parse(proxy_url).ok().filter(url::Url::has_host) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or_default();
    let address = format!("{host}:{}", parsed.port().unwrap_or(1080));
    let dialed = tokio::time::timeout(
        PROXY_EGRESS_PROBE_TIMEOUT,
        tokio::net::TcpStream::connect(&address),
    )
    .await;
    let dead = !matches!(dialed, Ok(Ok(_)));
    if dead {
        tracing::warn!(proxy = %redact_proxy_url(proxy_url), "proxy egress is unreachable, walking the pool");
    }
    dead
}
