//! Live model discovery for `/v1/models` (Go `live_catalog*.go`).
//!
//! A connected account's own catalogue replaces the static registry for a provider that has a
//! live resolver (Kiro, Grok CLI, Codex, Claude/Anthropic, Qoder, Command Code, MiniMax, OpenCode,
//! Zed, custom compatible nodes and every provider with an OpenAI-style models feed) unless the
//! operator pinned `enabledModels`. Discovery failure falls back to the static registry.
//!
//! * One upstream call per credential, however many requests race a cold cache: the fetch runs
//!   detached from every caller, so a client that disconnects cannot cancel it for the waiters.
//! * A failed fetch is cached negatively so a dead endpoint is not re-dialled per request.
//! * An expired but good catalogue is served at once and refreshed once in the background.
//! * `prewarm` fills the cache for every active connection before the first client asks.

mod fetch;
mod minimax;
pub mod parse;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use futures::{
    FutureExt, StreamExt,
    future::{BoxFuture, Shared},
};
use busbar_db::repo::ProviderConnection;
use busbar_providers::models::ModelFormats;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::Value;

pub use fetch::compatible_node_models_url;
pub use parse::*;

use crate::{
    ChatState,
    conn_data::{ConnectionData, parse_connection_data},
};

const FAST_HTTP: Duration = Duration::from_secs(10);
const KIRO_HTTP: Duration = Duration::from_secs(30);
/// How many connections one warm pass resolves at once.
const WARM_CONCURRENCY: usize = 16;

const KIRO_URL: &str = "https://q.%s.amazonaws.com";
const GROK_CLI_URL: &str = "https://cli-chat-proxy.grok.com/v1/models";
const CODEX_URL: &str = "https://chatgpt.com/backend-api/codex/models";
const ANTHROPIC_URL: &str = "https://api.anthropic.com/v1/models?limit=1000";
const OPENCODE_URL: &str = "https://opencode.ai/zen/v1/models";
const MINIMAX_OPENAI_URL: &str = "https://api.minimax.io/v1/models";
const MINIMAX_ANTHROPIC_URL: &str = "https://api.minimax.io/anthropic/v1/models";

fn is_zero(value: &i64) -> bool {
    *value == 0
}

/// Go `LiveCapabilities`: the capability block a live resolver publishes next to a model.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveCapabilities {
    pub thinking: bool,
    pub agentic: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub vision: bool,
    #[serde(skip_serializing_if = "is_zero")]
    pub context_window: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub max_output: i64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub thinking_levels: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub thinking_default: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub thinking_can_disable: bool,
}

/// Go `LiveModel`: one entry of a provider's live catalogue.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveModel {
    pub id: String,
    pub name: String,
    pub context_length: i64,
    pub max_output: i64,
    pub capabilities: Option<LiveCapabilities>,
    /// Mistral's `capabilities.completion_chat`: `None` when the feed stated none, `Some(false)`
    /// for an embedding/OCR/speech model.
    pub completion_chat: Option<bool>,
    /// The feed's `context_length`/`max_output` are the provider's own numbers for this exact
    /// model, so they outrank the static substring table.
    pub limits_authoritative: bool,
    /// The lane contract the feed itself declared (`api` + `recommended_api`).
    pub formats: Option<ModelFormats>,
}

/// Where each resolver dials. `None` is the production endpoint; tests point them at a local
/// server. `kiro` carries a `%s` for the region.
#[derive(Clone, Debug, Default)]
pub struct Endpoints {
    pub kiro: Option<String>,
    pub grok_cli: Option<String>,
    pub codex: Option<String>,
    pub anthropic: Option<String>,
    pub commandcode: Option<String>,
    pub opencode: Option<String>,
    pub minimax_openai: Option<String>,
    pub minimax_anthropic: Option<String>,
    /// Origin every Qoder request is rewritten onto (the signed paths stay).
    pub qoder: Option<String>,
    pub zed: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub endpoints: Endpoints,
    pub ttl: Duration,
    pub negative_ttl: Duration,
    pub minimax_ttl: Duration,
    pub minimax_partial_ttl: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            endpoints: Endpoints::default(),
            ttl: Duration::from_secs(300),
            negative_ttl: Duration::from_secs(60),
            minimax_ttl: Duration::from_secs(600),
            minimax_partial_ttl: Duration::from_secs(30),
        }
    }
}

type Models = Arc<Vec<LiveModel>>;
type Flight = Shared<BoxFuture<'static, Option<Models>>>;

struct Entry {
    expires_at: Instant,
    /// `None` is the negative cache of a failed fetch.
    models: Option<Models>,
}

#[derive(Default)]
struct Store {
    entries: HashMap<String, Entry>,
    refreshing: HashSet<String>,
}

#[derive(Default)]
pub struct LiveCatalog {
    config: Config,
    store: Mutex<Store>,
    flights: Mutex<HashMap<String, Flight>>,
    minimax: minimax::Cache,
}

impl LiveCatalog {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    /// The listing's read: a good catalogue, fresh or expired; never the network. `warm` fills it.
    pub fn peek(&self, conn: &ProviderConnection) -> Option<Models> {
        let identity = identify(conn, &conn.provider)?;
        self.store.lock().entries.get(&identity.key)?.models.clone()
    }

    /// Go `InvalidateLiveCatalog`: purges a provider's cached catalogues (all when empty).
    pub fn invalidate(&self, provider_id: &str) {
        let mut store = self.store.lock();
        if provider_id.is_empty() {
            store.entries.clear();
            store.refreshing.clear();
            return;
        }
        let prefix = format!("{provider_id}|");
        let owned = |key: &String| key == provider_id || key.starts_with(&prefix);
        store.entries.retain(|key, _| !owned(key));
        store.refreshing.retain(|key| !owned(key));
    }

    /// `Some(models)` for a fresh entry (`Some(None)` for a fresh negative one).
    fn fresh(&self, key: &str) -> Option<Option<Models>> {
        let store = self.store.lock();
        let entry = store.entries.get(key)?;
        (Instant::now() < entry.expires_at).then(|| entry.models.clone())
    }

    /// Go `liveCatalogStale`: the last good catalogue whose TTL has passed. The negative cache is
    /// ignored, so a failed refresh never replaces a catalogue already served.
    fn stale(&self, key: &str) -> Option<Models> {
        let store = self.store.lock();
        let entry = store.entries.get(key)?;
        (Instant::now() >= entry.expires_at)
            .then(|| entry.models.clone())
            .flatten()
    }

    /// Claims the single background refresh of a key.
    fn start_refresh(&self, key: &str) -> bool {
        self.store.lock().refreshing.insert(key.to_owned())
    }

    fn store_models(&self, key: &str, models: Models) {
        let expires_at = Instant::now() + self.config.ttl;
        self.store.lock().entries.insert(
            key.to_owned(),
            Entry {
                expires_at,
                models: Some(models),
            },
        );
    }

    fn store_negative(&self, key: &str) {
        let expires_at = Instant::now() + self.config.negative_ttl;
        self.store
            .lock()
            .entries
            .insert(key.to_owned(), Entry { expires_at, models: None });
    }

    /// Records a cold fetch: a catalogue is cached and published, nothing is a cached failure.
    fn finish(&self, provider_id: &str, key: &str, found: Vec<LiveModel>) -> Option<Models> {
        if found.is_empty() {
            // Without this a catalogue endpoint that times out would be re-fetched by every
            // request, one 10s timeout after another.
            self.store_negative(key);
            return None;
        }
        let models = Arc::new(found);
        self.store_models(key, models.clone());
        publish(provider_id, &models);
        Some(models)
    }
}

/// Which resolver serves a provider (Go `resolveLiveCatalog`'s switch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Kiro,
    GrokCli,
    Zed,
    Codex,
    Commandcode,
    Compatible,
    OpenCode,
    MiniMax,
    Anthropic,
    Claude,
    Qoder,
    ModelsFeed,
}

fn has_models_fetcher(provider_id: &str) -> bool {
    busbar_providers::registry::get_metadata(provider_id)
        .and_then(|meta| meta.models_fetcher)
        .is_some_and(|fetcher| !fetcher.url.is_empty())
}

fn source_of(provider_id: &str) -> Option<Source> {
    Some(match provider_id {
        "kiro" => Source::Kiro,
        "grok-cli" => Source::GrokCli,
        "zed" => Source::Zed,
        "mistral" => Source::ModelsFeed,
        // The Codex CLI's own model list: what this account may run.
        "codex" => Source::Codex,
        // The CLI feed, not the public list: only it carries the per-model `hidden` flag.
        _ if busbar_providers::registry::resolve_alias(provider_id) == "commandcode" => {
            Source::Commandcode
        }
        _ if crate::model_list::is_compatible_provider_id(provider_id) => Source::Compatible,
        "opencode" | "oc" => Source::OpenCode,
        // `minimax-cn` keeps the static catalogue, like upstream's resolver table.
        "minimax" => Source::MiniMax,
        "anthropic" => Source::Anthropic,
        // The Claude Code OAuth lane: bearer plus the oauth beta header, not x-api-key.
        "claude" => Source::Claude,
        // Qoder signs its model list per account, so there is no anonymous feed.
        "qoder" | "qoder-cn" | "qoder-team" => Source::Qoder,
        _ if !busbar_providers::models_list::models_list_url(provider_id).is_empty()
            || has_models_fetcher(provider_id) =>
        {
            Source::ModelsFeed
        }
        _ => return None,
    })
}

/// What a connection resolves to, before any network: the same inputs give the same cache key.
struct Identity {
    source: Source,
    data: Arc<ConnectionData>,
    /// The OAuth refresh token, read from the raw blob (`ConnectionData` carries only the access
    /// token).
    refresh_token: String,
    token: String,
    key: String,
}

fn non_empty_array(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_array)
        .is_some_and(|items| !items.is_empty())
}

/// `None` when the provider has no live resolver, the operator pinned `enabledModels` (the
/// connection already publishes exactly that list), or there is no credential to ask with.
fn identify(conn: &ProviderConnection, provider_id: &str) -> Option<Identity> {
    let source = source_of(provider_id)?;
    let mut data = parse_connection_data(&conn.data).unwrap_or_default();
    data.hoist_provider_specific();
    let raw: Value = serde_json::from_str(&conn.data).unwrap_or(Value::Null);
    if non_empty_array(data.provider_specific_data.get("enabledModels"))
        || non_empty_array(raw.get("enabledModels"))
    {
        return None;
    }
    let token = [data.access_token.as_str(), data.api_key.as_str()]
        .into_iter()
        .find(|token| !token.is_empty())
        .unwrap_or_default()
        .to_owned();
    if token.is_empty() && source != Source::OpenCode {
        return None;
    }
    let refresh_token = raw
        .get("refreshToken")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let key = cache_key(provider_id, conn, &data, &refresh_token);
    Some(Identity {
        source,
        data: Arc::new(data),
        refresh_token,
        token,
        key,
    })
}

/// Go `liveCatalogKey`: accounts sharing a profile ARN or client id share a catalogue; anything
/// else is keyed by the connection and its credentials.
fn cache_key(
    provider_id: &str,
    conn: &ProviderConnection,
    data: &ConnectionData,
    refresh_token: &str,
) -> String {
    let psd_text = |key: &str| {
        data.provider_specific_data
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    };
    // A client's account never shares a catalogue with the operator's or another client's, even
    // under the same profile or client id.
    let owner = data
        .provider_specific_data
        .get("ownerKeyId")
        .filter(|owner| !owner.is_null())
        .map(Value::to_string)
        .unwrap_or_default();
    match psd_text("profileArn").or_else(|| psd_text("clientId")) {
        Some(seed) => format!("{provider_id}|{seed}|{owner}"),
        None => format!(
            "{provider_id}|{}|{refresh_token}|{}|{}",
            conn.id, data.access_token, data.api_key
        ),
    }
}

/// An identity plus what a fetch needs to run detached from its caller.
#[derive(Clone)]
struct Target {
    source: Source,
    key: String,
    token: String,
    refresh_token: String,
    data: Arc<ConnectionData>,
    provider_id: String,
    conn: ProviderConnection,
}

impl Target {
    fn new(conn: &ProviderConnection, provider_id: &str) -> Option<Self> {
        let identity = identify(conn, provider_id)?;
        Some(Self {
            source: identity.source,
            key: identity.key,
            token: identity.token,
            refresh_token: identity.refresh_token,
            data: identity.data,
            provider_id: provider_id.to_owned(),
            conn: conn.clone(),
        })
    }
}

/// Go `resolveLiveCatalog`: the live catalogue of a connection, or `None` when the provider has
/// no live resolver, the operator pinned a model list, or discovery failed (callers keep the
/// static registry).
pub async fn resolve(
    state: &ChatState,
    conn: &ProviderConnection,
    provider_id: &str,
) -> Option<Models> {
    let target = Target::new(conn, provider_id)?;
    let catalog = &state.live_catalog;
    if let Some(fresh) = catalog.fresh(&target.key) {
        return fresh;
    }
    // A feed whose upstream takes seconds must not put that latency on every request when its
    // cache expires: serve the last good catalogue and refresh once in the background. Only a
    // cold cache blocks the caller.
    if let Some(stale) = catalog.stale(&target.key) {
        if catalog.start_refresh(&target.key) {
            tokio::spawn(refresh(state.clone(), target));
        }
        return Some(stale);
    }
    let flight = {
        let mut flights = catalog.flights.lock();
        if let Some(flight) = flights.get(&target.key) {
            flight.clone()
        } else if let Some(fresh) = catalog.fresh(&target.key) {
            return fresh;
        } else {
            // The flight is shared, so its work must not inherit the leader's cancellation: one
            // client disconnecting would otherwise cancel the fetch for every waiter. Detached,
            // each fetch's own timeout is the only bound.
            let key = target.key.clone();
            let task_state = state.clone();
            let handle = tokio::spawn(async move {
                let found = fetch_with_credential_refresh(&task_state, &target).await;
                let catalog = &task_state.live_catalog;
                let result = catalog.finish(&target.provider_id, &target.key, found);
                catalog.flights.lock().remove(&target.key);
                result
            });
            let flight = async move { handle.await.unwrap_or(None) }.boxed().shared();
            flights.insert(key, flight.clone());
            flight
        }
    };
    flight.await
}

/// The fetch, retried once with a refreshed credential when it found nothing.
async fn fetch_with_credential_refresh(state: &ChatState, target: &Target) -> Vec<LiveModel> {
    let mut found = fetch::run(state, target, &target.token).await;
    if found.is_empty()
        && !target.refresh_token.is_empty()
        && let Some(refreshed) = crate::service::forced_refresh(state, &target.conn).await
    {
        let data: Value = serde_json::from_str(&refreshed.data).unwrap_or(Value::Null);
        let token = ["accessToken", "apiKey"]
            .into_iter()
            .find_map(|key| data.get(key).and_then(Value::as_str).filter(|t| !t.is_empty()));
        if let Some(token) = token {
            found = fetch::run(state, target, token).await;
        }
    }
    found
}

/// Go `refreshLiveCatalog`: replaces an expired catalogue, keeping it when the refresh finds
/// nothing.
async fn refresh(state: ChatState, target: Target) {
    let found = fetch_with_credential_refresh(&state, &target).await;
    let catalog = &state.live_catalog;
    if !found.is_empty() {
        let models = Arc::new(found);
        catalog.store_models(&target.key, models.clone());
        publish(&target.provider_id, &models);
    }
    catalog.store.lock().refreshing.remove(&target.key);
}

/// Resolves every connection of `conns` concurrently so the listing that follows reads a warm
/// cache. The caller passes the connections the listing is built from.
pub async fn warm(state: &ChatState, conns: &[ProviderConnection]) {
    futures::stream::iter(conns)
        .for_each_concurrent(WARM_CONCURRENCY, |conn| async move {
            resolve(state, conn, &conn.provider).await;
        })
        .await;
}

/// Go `PrewarmLiveCatalogs`: warms the cache for every active connection before the first client
/// asks `/v1/models`. Errors are swallowed: a cold cache falls back to the static registry.
pub async fn prewarm(state: &ChatState) {
    if let Ok(conns) = state.repo.get_provider_connections_in_scope("", true, None) {
        warm(state, &conns).await;
    }
}

fn publish(provider_id: &str, models: &[LiveModel]) {
    publish_formats(provider_id, models);
    publish_token_limits(provider_id, models);
}

/// Go `publishLiveModelFormats`: every lane contract a feed declared. Feeds are per credential
/// but the lane is a property of the model on that provider, so one refresh routes every
/// connection.
fn publish_formats(provider_id: &str, models: &[LiveModel]) {
    let declared = models
        .iter()
        .filter_map(|model| Some((model.id.clone(), model.formats.clone()?)))
        .collect::<BTreeMap<_, _>>();
    if !declared.is_empty() {
        busbar_providers::models::set_dynamic_model_formats(provider_id, declared);
    }
}

/// Go `publishLiveTokenLimits`: a catalogue's own windows, for the entries marked authoritative.
/// Publishing replaces the provider's previous live entry, so a model the feed stops listing
/// loses its pin on the next pass and the static chain answers again.
fn publish_token_limits(provider_id: &str, models: &[LiveModel]) {
    let limits = models
        .iter()
        .filter(|model| {
            model.limits_authoritative && (model.context_length > 0 || model.max_output > 0)
        })
        .map(|model| {
            (
                model.id.clone(),
                (
                    u32::try_from(model.context_length.max(0)).unwrap_or(u32::MAX),
                    u32::try_from(model.max_output.max(0)).unwrap_or(u32::MAX),
                ),
            )
        })
        .collect();
    busbar_providers::live_limits::register_live_provider_token_limits(provider_id, limits);
}
