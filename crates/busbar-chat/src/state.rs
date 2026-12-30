use std::sync::Arc;

use busbar_auth::token_refresh::{NoRefresher, TokenRefresher};
use busbar_db::{Db, repo::Repo};
use busbar_executor::HttpPool;
use busbar_policy::policy::PlanSource;
use busbar_resilience::{
    clock::{Clock, SystemClock},
    resilience::{Controller, Options, SemaphoreOptions},
};
use busbar_tokensaver::TokenSaverConfig;
use serde_json::{Map, Value};

use crate::{
    LiveTracker, balancer::Balancer, combo::strategy::ComboState,
    session_affinity::SessionAffinityStore, smart_router::SmartSticky,
};

/// What every part of a chat request may touch. A clone copies one pointer: the router clones its
/// state for each layer a request passes.
#[derive(Clone)]
pub struct ChatState(Arc<ChatParts>);

impl std::ops::Deref for ChatState {
    type Target = ChatParts;

    fn deref(&self) -> &ChatParts {
        &self.0
    }
}

/// Changing a shared state changes this copy only, as if each held its own fields.
impl std::ops::DerefMut for ChatState {
    fn deref_mut(&mut self) -> &mut ChatParts {
        Arc::make_mut(&mut self.0)
    }
}

#[derive(Clone)]
pub struct ChatParts {
    pub db: Db,
    pub repo: Arc<Repo>,
    pub http_pool: Arc<HttpPool>,
    pub clock: Arc<dyn Clock>,
    pub resilience: Arc<Controller>,
    pub policy: Option<Arc<dyn PlanSource>>,
    pub token_saver: TokenSaverConfig,
    /// CLI/env pins applied over the settings refresh until a settings write.
    pub saver_flags: Arc<parking_lot::RwLock<crate::token_saver::BootFlags>>,
    pub tracker: LiveTracker,
    pub combo: Arc<ComboState>,
    pub token_refresher: Arc<dyn TokenRefresher>,
    pub usage_writer: busbar_db::usage::UsageWriter,
    pub provider_limiter: Arc<busbar_auth::middleware::ratelimit::RateLimiter>,
    pub balancer: Arc<Balancer>,
    pub smart_sticky: Arc<SmartSticky>,
    pub session_affinity: Arc<SessionAffinityStore>,
    pub model_filings: Arc<crate::lanes::deprecation::ModelFilings>,
    /// Go `ChatHandler.SemanticCache`: shared with the dashboard so stats and invalidation see the
    /// entries chat serves.
    pub semantic_cache: Arc<busbar_policy::semanticcache::Cache>,
    /// Go `ChatHandler.PromptCache`: the exact-body layer in front of the semantic one.
    pub prompt_cache: Arc<parking_lot::Mutex<busbar_policy::promptcache::Cache>>,
    /// Live operator switches the caches read; refreshed from settings on every chat request.
    pub semantic_cache_enabled: Arc<std::sync::atomic::AtomicBool>,
    pub prompt_cache_enabled: Arc<std::sync::atomic::AtomicBool>,
    /// wham endpoints the Codex quota refresh reads; the access token goes to `usage`, so this is
    /// only ever set by whoever builds the state (tests point it at a local server).
    pub codex_quota_endpoints: Arc<crate::codexquota::Endpoints>,
    /// The guardrail policy table, cached so a request without policies reads nothing.
    pub guardrail_policies: Arc<crate::lanes::guardrails::PolicyCache>,
    /// Go `liveCatalogStore`: the accounts' own model catalogues `/v1/models` publishes.
    pub live_catalog: Arc<crate::live_catalog::LiveCatalog>,
    /// The client account this state serves (see [`Self::scoped`]); `None` serves the operator's
    /// connections only.
    pub client: Option<busbar_db::repo::ClientScope>,
    /// Whether the key this state serves has a Busbar model list: a connection it pins that it
    /// may not use is answered like one that does not exist.
    pub model_rule: bool,
    /// Run after a `claude` account served a request. The server installs the extra-usage check,
    /// which reads the usage API; a state without it (tests) reads nothing.
    pub after_claude_served: Option<AfterServed>,
}

pub type AfterServed =
    Arc<dyn Fn(&ChatState, &busbar_db::repo::ProviderConnection) + Send + Sync>;

impl ChatState {
    /// This state for one request made with `key`. A key with a client account is confined to
    /// that account's connections everywhere the state resolves, selects or lists them; any
    /// other key never reaches a client's connection. Call it once, where the key is known.
    pub fn scoped(&self, key: Option<&busbar_db::repo::ApiKey>) -> Self {
        let client = key.and_then(busbar_db::repo::ApiKey::client_scope);
        let model_rule = key.is_some_and(|key| key.model_access().is_some());
        let mut scoped = self.clone();
        // The operator's own keys change nothing, so they need no copy of the parts.
        if client.is_some() || self.client.is_some() || model_rule != self.model_rule {
            scoped.client = client;
            scoped.model_rule = model_rule;
        }
        scoped
    }

    /// A fresh request memo confined like this state.
    pub fn request_memo(&self) -> busbar_db::repo::RequestMemo {
        busbar_db::repo::RequestMemo::scoped(self.client.clone())
    }

    pub fn new(db: Db, repo: Arc<Repo>) -> Self {
        crate::quota::install_header_quota_burn_observer();
        let window = busbar_db::settings::get_rate_limit_defaults(&db)
            .window_seconds
            .max(0) as u64;
        let settings = busbar_db::settings::get_settings(&db).unwrap_or_default();
        let cache_ttl =
            std::time::Duration::from_secs(settings.semantic_cache_ttl.max(1) as u64 * 60);
        let cache_entries = settings.semantic_cache_max_entries.max(1) as usize;
        let semantic_enabled = Arc::new(std::sync::atomic::AtomicBool::new(
            settings.semantic_cache_enabled,
        ));
        let prompt_enabled = Arc::new(std::sync::atomic::AtomicBool::new(
            settings.prompt_cache_enabled,
        ));
        let semantic_cache = {
            let gate = semantic_enabled.clone();
            let backend: Arc<dyn busbar_policy::semanticcache::CacheBackend> =
                Arc::new(busbar_db::repo::SemanticCacheBackend(db.clone()));
            let store: Arc<dyn busbar_policy::semanticcache::Store> =
                Arc::new(busbar_policy::semanticcache::PersistentLruStore::new(
                    Some(backend),
                    cache_entries,
                    cache_ttl,
                ));
            Arc::new(busbar_policy::semanticcache::Cache::new(
                busbar_policy::semanticcache::Config {
                    enabled: settings.semantic_cache_enabled,
                    similarity_threshold: 0.95,
                    ttl: cache_ttl,
                    max_entries: cache_entries,
                },
                Some(store),
                Some(Box::new(move || {
                    gate.load(std::sync::atomic::Ordering::Relaxed)
                })),
            ))
        };
        let prompt_cache = Arc::new(parking_lot::Mutex::new(busbar_policy::promptcache::Cache::new(
            busbar_policy::promptcache::Config {
                capacity: cache_entries,
                ttl: cache_ttl,
                ..Default::default()
            },
        )));
        Self(Arc::new(ChatParts {
            semantic_cache,
            prompt_cache,
            codex_quota_endpoints: Arc::new(crate::codexquota::Endpoints::default()),
            semantic_cache_enabled: semantic_enabled,
            prompt_cache_enabled: prompt_enabled,
            db,
            usage_writer: busbar_db::usage::UsageWriter::new(repo.clone()),
            provider_limiter: busbar_auth::middleware::ratelimit::RateLimiter::new(
                std::time::Duration::from_secs(window),
            ),
            guardrail_policies: Arc::new(crate::lanes::guardrails::PolicyCache::new(repo.clone())),
            repo,
            http_pool: Arc::new(HttpPool::new()),
            clock: Arc::new(SystemClock),
            // Go runs this gate with zero options, which lets every request through; accounts are
            // limited by the operator's own settings. A default cap here would turn a busy account
            // into 503s and park it.
            resilience: Arc::new(Controller::new(
                Options::default(),
                SemaphoreOptions {
                    max_concurrency: 0,
                    ..SemaphoreOptions::default()
                },
            )),
            policy: None,
            token_saver: TokenSaverConfig::default(),
            saver_flags: Arc::default(),
            tracker: LiveTracker::new(),
            combo: Arc::new(ComboState::default()),
            token_refresher: Arc::new(NoRefresher),
            balancer: Arc::new(Balancer::default()),
            smart_sticky: Arc::new(SmartSticky::default()),
            session_affinity: Arc::new(SessionAffinityStore::default()),
            model_filings: Arc::default(),
            live_catalog: Arc::default(),
            client: None,
            model_rule: false,
            after_claude_served: None,
        }))
    }

    pub fn with_codex_quota_endpoints(mut self, endpoints: crate::codexquota::Endpoints) -> Self {
        self.codex_quota_endpoints = Arc::new(endpoints);
        self
    }


    pub fn with_token_refresher(mut self, refresher: Arc<dyn TokenRefresher>) -> Self {
        self.token_refresher = refresher;
        self
    }

    pub fn settings(&self) -> busbar_core::Result<busbar_db::settings::SettingsData> {
        busbar_db::settings::get_settings(&self.db)
    }

    pub fn settings_raw(&self) -> busbar_core::Result<Map<String, Value>> {
        busbar_db::settings::get_settings_raw(&self.db)
    }
}
