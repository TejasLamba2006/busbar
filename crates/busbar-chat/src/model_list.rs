use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use regex::Regex;

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use busbar_auth::AuthenticatedApiKey;
use busbar_db::repo::{Combo, CustomModel, ProviderConnection};
use serde_json::{Value, json};

/// Go `liveCatalogPrewarmInterval`: the feed cache lives 5 minutes, so a 4-minute pass keeps the
/// first `/v1/models` after boot and every later one off a cold upstream.
const PREWARM_INTERVAL: std::time::Duration = std::time::Duration::from_secs(4 * 60);
const MODEL_LIST_CACHE_TTL: Duration = Duration::from_secs(15);
const MODEL_LIST_CACHE_CAPACITY: usize = 8;
const MODEL_LIST_CACHE_MAX_BODY: usize = 2 * 1024 * 1024;

#[derive(Clone)]
struct CachedModelList {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
    inserted: Instant,
}

struct ModelListCache {
    entries: HashMap<String, CachedModelList>,
    capacity: usize,
    ttl: Duration,
}

impl ModelListCache {
    fn new(capacity: usize, ttl: Duration) -> Self {
        Self {
            entries: HashMap::new(),
            capacity,
            ttl,
        }
    }

    fn get(&mut self, key: &str, now: Instant) -> Option<CachedModelList> {
        let entry = self.entries.get(key)?;
        if now.duration_since(entry.inserted) >= self.ttl {
            self.entries.remove(key);
            return None;
        }
        Some(entry.clone())
    }

    fn insert(
        &mut self,
        key: &str,
        status: StatusCode,
        headers: HeaderMap,
        body: Vec<u8>,
        now: Instant,
    ) {
        if body.len() > MODEL_LIST_CACHE_MAX_BODY || self.capacity == 0 {
            return;
        }
        self.entries
            .retain(|_, entry| now.duration_since(entry.inserted) < self.ttl);
        if !self.entries.contains_key(key)
            && self.entries.len() >= self.capacity
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.inserted)
                .map(|(key, _)| key.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(
            key.to_owned(),
            CachedModelList {
                status,
                headers,
                body,
                inserted: now,
            },
        );
    }
}

static MODEL_LIST_CACHE: LazyLock<Mutex<ModelListCache>> = LazyLock::new(|| {
    Mutex::new(ModelListCache::new(
        MODEL_LIST_CACHE_CAPACITY,
        MODEL_LIST_CACHE_TTL,
    ))
});

fn model_list_cache_key(key: Option<&busbar_db::repo::ApiKey>, mode: ModelListMode) -> String {
    let mode = match mode {
        ModelListMode::All => "all",
        ModelListMode::Connected => "connected",
        ModelListMode::Catalog => "catalog",
    };
    format!("{}\0{mode}", key.map_or("operator", |key| key.id.as_str()))
}

fn cached_model_list_response(entry: CachedModelList) -> Response {
    let mut response = Response::new(axum::body::Body::from(entry.body));
    *response.status_mut() = entry.status;
    *response.headers_mut() = entry.headers;
    response
}

async fn cache_model_list_response(key: &str, response: Response) -> Response {
    if response.status() != StatusCode::OK {
        return response;
    }
    let (parts, body) = response.into_parts();
    let Ok(body) = axum::body::to_bytes(body, usize::MAX).await else {
        return Response::from_parts(parts, axum::body::Body::empty());
    };
    let body = body.to_vec();
    if let Ok(mut cache) = MODEL_LIST_CACHE.lock() {
        cache.insert(key, parts.status, parts.headers.clone(), body.clone(), Instant::now());
    }
    Response::from_parts(parts, axum::body::Body::from(body))
}

/// Go `startLiveCatalogPrewarm`: warms every active connection's live feed now and then every 4
/// minutes, until `stop` fires.
pub fn start_prewarm(state: ChatState, stop: tokio_util::sync::CancellationToken) {
    tokio::spawn(async move {
        loop {
            crate::live_catalog::prewarm(&state).await;
            tokio::select! {
                () = stop.cancelled() => return,
                () = tokio::time::sleep(PREWARM_INTERVAL) => {}
            }
        }
    });
}

use crate::{
    ChatState,
    lanes::access,
    live_catalog::LiveModel,
    service::{error_response, models_response},
};

#[derive(Clone, Debug)]
pub struct ModelEntry {
    pub id: String,
    pub object: String,
    pub owned_by: String,
    pub capabilities: Option<Value>,
    pub context_length: Option<u32>,
    pub max_completion_tokens: Option<u32>,
    pub thinking_levels: Vec<String>,
    pub pricing: Option<Value>,
}

mod inventory;
pub use inventory::{InventoryEntry, InventoryProvider, model_inventory};

pub type DisabledIndex = HashMap<String, HashSet<String>>;

/// The `disabledModels` KV scope the dashboard writes, keyed by both the stored
/// alias and its canonical provider. A client account's own `disabledModels:<key id>` scope
/// counts too.
pub fn disabled_index(repo: &busbar_db::repo::Repo, client: Option<&str>) -> DisabledIndex {
    let mut disabled = DisabledIndex::new();
    let scopes = std::iter::once("disabledModels".to_owned())
        .chain(client.map(|id| format!("disabledModels:{id}")));
    for scope in scopes {
        // An unreadable scope disables nothing, as it always did.
        let Ok(rows) = repo.get_kv_scope(&scope) else {
            continue;
        };
        merge_disabled(&mut disabled, rows);
    }
    disabled
}

/// The `disabledModels:<key id>` scope alone.
pub(crate) fn own_disabled_index(repo: &busbar_db::repo::Repo, key_id: &str) -> DisabledIndex {
    let mut disabled = DisabledIndex::new();
    if let Ok(rows) = repo.get_kv_scope(&format!("disabledModels:{key_id}")) {
        merge_disabled(&mut disabled, rows);
    }
    disabled
}

fn merge_disabled(disabled: &mut DisabledIndex, scope: impl IntoIterator<Item = (String, String)>) {
    for (provider, raw) in scope {
        let Ok(ids) = serde_json::from_str::<Vec<String>>(&raw) else {
            continue;
        };
        let canon = busbar_providers::registry::resolve_alias(&provider);
        let alias = busbar_providers::registry::provider_alias(&provider);
        let mut set = HashSet::new();
        for id in ids {
            let id = id.trim();
            if id.is_empty() {
                continue;
            }
            set.insert(id.to_owned());
            for prefix in [provider.as_str(), canon, alias] {
                if let Some(stripped) = id
                    .strip_prefix(prefix)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .filter(|stripped| !stripped.is_empty())
                {
                    set.insert(stripped.to_owned());
                }
            }
        }
        if set.is_empty() {
            continue;
        }
        for key in [canon, alias] {
            if !key.is_empty() {
                disabled
                    .entry(key.to_owned())
                    .or_default()
                    .extend(set.iter().cloned());
            }
        }
        disabled.entry(provider).or_default().extend(set);
    }
}

pub fn model_disabled(disabled: &DisabledIndex, provider: &str, model: &str) -> bool {
    let Some(set) = disabled.get(provider) else {
        return false;
    };
    set.contains(model)
        || set.contains(&format!("{provider}/{model}"))
        || model
            .split_once('/')
            .is_some_and(|(_, rest)| set.contains(rest))
}

fn hidden_provider(provider: &str) -> bool {
    !provider.is_empty()
        && busbar_providers::registry::get(busbar_providers::registry::resolve_alias(provider))
            .is_some_and(|config| config.hidden)
}

fn no_auth_provider(provider: &str) -> bool {
    busbar_providers::registry::get(busbar_providers::registry::resolve_alias(provider))
        .is_some_and(|config| config.no_auth)
}

fn is_usable_provider(provider: &str, usable: &HashSet<String>) -> bool {
    !provider.is_empty()
        && (usable.contains(provider)
            || usable.contains(busbar_providers::registry::resolve_alias(provider)))
}

pub(crate) fn is_compatible_provider_id(provider: &str) -> bool {
    provider.starts_with("openai-compatible-")
        || provider.starts_with("anthropic-compatible-")
        || provider.starts_with("custom-embedding-")
}

static EMBEDDING_HINT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)embed").expect("regex"));
static TTS_HINT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)tts|speech|audio|voice").expect("regex"));
static IMAGE_HINT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)image|imagen|dall-?e|flux|sdxl|sd-|stable-diffusion").expect("regex")
});

fn is_llm_model_id(model: &str) -> bool {
    !(EMBEDDING_HINT.is_match(model) || TTS_HINT.is_match(model) || IMAGE_HINT.is_match(model))
}

fn is_mistral_vibe_alias(model: &str) -> bool {
    matches!(
        model,
        "mistral-large"
            | "mistral-large-latest"
            | "deepseek-v4.1-flash"
            | "deepseek-v4.1-flash-1017"
            | "deepseek-v4-1-flash"
            | "deepseek-v4-flash-1017"
            | "zai-glm-5.3"
            | "zai-glm-5.3-flash"
            | "glm-5.3"
            | "glm-5.3-flash"
            | "zai-glm-5.2"
            | "glm-5.2"
    )
}

fn live_chat_capable(models: Option<&[LiveModel]>, id: &str) -> bool {
    models
        .and_then(|models| models.iter().find(|model| model.id == id))
        .is_none_or(|model| model.completion_chat != Some(false))
}

/// Only these kinds leave the LLM list; an unknown kind is an LLM.
fn is_llm_service_kind(kind: &str) -> bool {
    !matches!(
        kind.trim().to_lowercase().as_str(),
        "image" | "tts" | "embedding" | "stt" | "imagetotext" | "video"
    )
}

/// A custom row's own type wins, then the registry entry's declared kind, then the id heuristic.
fn is_llm_model_entry(keys: [&str; 3], model: &str, from_custom: bool) -> bool {
    if from_custom {
        return true;
    }
    for key in keys {
        if let Some(kind) = busbar_providers::models::provider_model_kind(key, model) {
            return is_llm_service_kind(kind);
        }
    }
    is_llm_model_id(model)
}

fn strip_model_prefix<'a>(model: &'a str, prefixes: &[&str]) -> &'a str {
    prefixes
        .iter()
        .filter(|prefix| !prefix.is_empty())
        .find_map(|prefix| {
            model
                .strip_prefix(*prefix)
                .and_then(|rest| rest.strip_prefix('/'))
        })
        .unwrap_or(model)
}

fn optional_limit(limit: u32) -> Option<u32> {
    (limit > 0).then_some(limit)
}

fn pricing_of(provider: &str, model: &str) -> Option<Value> {
    let provider = busbar_providers::models::resolve_provider_alias(provider);
    busbar_policy::pricing::build_openrouter_pricing(provider, model)
        .and_then(|pricing| serde_json::to_value(pricing).ok())
}

/// One published entry. `declared` is an operator-declared (context, output) pair.
fn model_entry(
    caps_provider: &str,
    owner: &str,
    model: &str,
    declared: (i64, i64),
    custom_caps: Option<&BTreeMap<String, bool>>,
) -> ModelEntry {
    let mut caps = capabilities_detail(caps_provider, model);
    if let Some(flags) = custom_caps {
        let on = |name: &str| flags.get(name).copied().unwrap_or(false);
        caps.vision |= on("vision");
        caps.reasoning |= on("reasoning");
        caps.search |= on("search");
        caps.tools |= on("tools");
        caps.image_output |= on("image") || on("imageOutput");
        caps.audio_input |= on("audio") || on("audioInput");
        caps.video_input |= on("videoInput");
        caps.audio_output |= on("audioOutput");
        caps.video_output |= on("videoOutput");
    }
    let context = u32::try_from(declared.0)
        .ok()
        .filter(|value| *value > 0)
        .unwrap_or(caps.context_window);
    let output = u32::try_from(declared.1)
        .ok()
        .filter(|value| *value > 0)
        .unwrap_or(caps.max_output);
    caps.context_window = context;
    caps.max_output = output;
    ModelEntry {
        id: format!("{owner}/{model}"),
        object: "model".into(),
        owned_by: owner.to_owned(),
        capabilities: serde_json::to_value(&caps).ok(),
        context_length: optional_limit(context),
        max_completion_tokens: optional_limit(output),
        thinking_levels: busbar_providers::caps::get_thinking_levels(caps_provider, model)
            .into_iter()
            .map(str::to_owned)
            .collect(),
        pricing: pricing_of(owner, model),
    }
}

struct Builder<'a> {
    state: &'a ChatState,
    disabled: DisabledIndex,
    entries: Vec<ModelEntry>,
    seen: HashSet<String>,
    /// Connection id / account name -> provider, loaded once so a combo seat never queries the DB.
    seat_providers: HashMap<String, String>,
    /// The client account the list is built for; it sees no shared no-auth provider its model
    /// list does not name.
    client: Option<busbar_db::repo::ClientScope>,
}

impl Builder<'_> {
    fn push(&mut self, entry: ModelEntry) {
        if self.seen.insert(entry.id.clone()) {
            self.entries.push(entry);
        }
    }

    fn append_combos(&mut self) -> busbar_core::Result<()> {
        let combos = self.state.repo.get_combos()?;
        let settings = self.state.settings().ok();
        let index = combo_index(&combos);
        for combo in &combos {
            let published = combo
                .kind
                .as_deref()
                .map(str::trim)
                .is_none_or(|kind| kind.is_empty() || kind == "llm");
            if combo.name.is_empty()
                || !published
                || self.seen.contains(&combo.name)
                || model_disabled(&self.disabled, "combos", &combo.name)
            {
                continue;
            }
            let seats = flatten_combo_seats(&index, &combo.name);
            let details = seats
                .iter()
                .map(|seat| seat_detail(seat, &self.seat_providers))
                .collect::<Vec<_>>();
            let aggregate = busbar_providers::caps::aggregate_combo_capabilities(&details);
            let (window, max_output) =
                combo_limits(&index, &combo.name, settings.as_ref(), &self.seat_providers);
            let pricing = seats.first().and_then(|seat| {
                let (provider, model) = resolve_seat(seat, &self.seat_providers);
                pricing_of(provider, model)
            });
            self.seen.insert(combo.name.clone());
            self.entries.push(ModelEntry {
                id: combo.name.clone(),
                object: "model".into(),
                owned_by: "combo".into(),
                capabilities: aggregate.and_then(|caps| serde_json::to_value(caps).ok()),
                context_length: optional_limit(window),
                max_completion_tokens: optional_limit(max_output),
                thinking_levels: Vec::new(),
                pricing,
            });
        }
        Ok(())
    }

    fn append_static(&mut self, alias: &str, model: &str) {
        let provider = if alias == "cx" { "codex" } else { alias };
        let entry = model_entry(provider, alias, model, (0, 0), None);
        self.push(entry);
    }

    fn append_loose_customs(
        &mut self,
        customs: &BTreeMap<String, Vec<CustomModel>>,
        prefixes: &HashMap<String, String>,
        filter_connected: bool,
        usable: &HashSet<String>,
        alive: &HashSet<String>,
    ) {
        for (provider, list) in customs {
            if !alive.contains(provider)
                || (filter_connected && !is_usable_provider(provider, usable))
                || hidden_provider(provider)
            {
                continue;
            }
            let prefix = prefixes
                .get(provider)
                .filter(|prefix| !prefix.is_empty())
                .unwrap_or(provider);
            for custom in list {
                let disabled = |key: &str| {
                    self.disabled
                        .get(key)
                        .is_some_and(|set| set.contains(&custom.id))
                };
                if !is_llm_service_kind(&custom.model_type)
                    || disabled(provider)
                    || disabled(prefix)
                {
                    continue;
                }
                busbar_providers::custom_caps::register_custom_model_caps(
                    prefix,
                    provider,
                    &custom.id,
                    custom.caps.as_ref(),
                    custom.context_window,
                    custom.max_output,
                );
                let entry = model_entry(
                    prefix,
                    prefix,
                    &custom.id,
                    (custom.context_window, custom.max_output),
                    custom.caps.as_ref(),
                );
                self.push(entry);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn append_connection(
        &mut self,
        conn: Option<&ProviderConnection>,
        provider_id: &str,
        customs: &BTreeMap<String, Vec<CustomModel>>,
        aliases: &BTreeMap<String, String>,
        node_prefixes: &HashMap<String, String>,
    ) {
        let data = conn
            .and_then(|conn| serde_json::from_str::<Value>(&conn.data).ok())
            .unwrap_or(Value::Null);
        let psd = data.get("providerSpecificData");
        let text = |value: Option<&Value>, key: &str| -> String {
            value
                .and_then(|value| value.get(key))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let static_alias = busbar_providers::registry::provider_alias(provider_id).to_owned();
        let mut output_alias = static_alias.clone();
        let psd_prefix = text(psd, "prefix");
        let top_prefix = text(Some(&data), "prefix");
        if !psd_prefix.is_empty() {
            output_alias = psd_prefix;
        } else if !top_prefix.is_empty() {
            output_alias = top_prefix;
        } else if is_compatible_provider_id(provider_id)
            && let Some(prefix) = node_prefixes
                .get(provider_id)
                .filter(|prefix| !prefix.is_empty())
        {
            output_alias = prefix.clone();
        }
        let strings_of = |value: Option<&Value>| -> Vec<String> {
            value
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut ids = strings_of(psd.and_then(|psd| psd.get("enabledModels")));
        if ids.is_empty() {
            ids = strings_of(data.get("enabledModels"));
        }
        // Go `buildConnectionModels`: the pooled deployment names are the azure connection's models.
        if provider_id == "azure"
            && let Some(pool) = busbar_providers::azure_deployment::get_azure_deployment_pool(psd)
                .filter(|pool| !pool.is_empty())
        {
            ids = pool;
        }
        let explicit = !ids.is_empty();
        let prefixes = [output_alias.as_str(), static_alias.as_str(), provider_id];
        let mut pinned = HashSet::new();
        for raw in &ids {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let bare = strip_model_prefix(trimmed, &prefixes);
            pinned.insert(trimmed.to_owned());
            pinned.insert(bare.to_owned());
            for prefix in prefixes {
                pinned.insert(format!("{prefix}/{bare}"));
            }
        }
        let vibe_mistral = provider_id == "mistral"
            && psd
                .and_then(|value| value.get("usageLane"))
                .and_then(Value::as_str)
                .is_some_and(|lane| lane.trim().eq_ignore_ascii_case("vibe"));
        // A live catalogue replaces the static one only when nothing is pinned (Go `resolveLiveCatalog`).
        let live = if ids.is_empty() {
            conn.and_then(|conn| self.state.live_catalog.peek(conn))
        } else {
            None
        };
        let live_by_id: HashMap<&str, &LiveModel> = live
            .iter()
            .flat_map(|models| models.iter())
            .map(|model| (model.id.as_str(), model))
            .collect();
        ids.extend(live.iter().flat_map(|models| models.iter()).map(|model| model.id.clone()));
        if ids.is_empty() && !is_compatible_provider_id(provider_id) {
            ids = [static_alias.as_str(), output_alias.as_str()]
                .into_iter()
                .find_map(busbar_providers::models::provider_models_for)
                .map(|models| models.to_vec())
                .unwrap_or_default();
        }
        let catalog_ids = if vibe_mistral && !explicit {
            ids.retain(|id| !is_mistral_vibe_alias(id) && live_chat_capable(live.as_ref().map(|models| models.as_slice()), id));
            if ids.is_empty() {
                ids.extend([
                    "mistral-large-4",
                    "mistral-medium-latest",
                    "mistral-small-latest",
                    "zai-glm-5-3",
                    "zai-glm-5-3-flash",
                    "deepseek-v4-1-flash-1017",
                    "mistral-large-2512",
                    "codestral-latest",
                    "ministral-14b-latest",
                    "ministral-8b-latest",
                    "ministral-3b-latest",
                    "voxtral-small-latest",
                ].into_iter().map(str::to_owned));
            }
            Some(ids.clone())
        } else {
            None
        };
        if let Some(catalog_ids) = &catalog_ids {
            for (alias, target) in [
                ("mistral-large", "mistral-large-4"),
                ("mistral-large-latest", "mistral-large-4"),
                ("deepseek-v4.1-flash", "deepseek-v4-1-flash-1017"),
                ("deepseek-v4.1-flash-1017", "deepseek-v4-1-flash-1017"),
                ("deepseek-v4-1-flash", "deepseek-v4-1-flash-1017"),
                ("deepseek-v4-flash-1017", "deepseek-v4-1-flash-1017"),
                ("zai-glm-5.3", "zai-glm-5-3"),
                ("zai-glm-5.3-flash", "zai-glm-5-3-flash"),
                ("glm-5.3", "zai-glm-5-3"),
                ("glm-5.3-flash", "zai-glm-5-3-flash"),
                ("zai-glm-5.2", "zai-glm-5-2"),
                ("glm-5.2", "zai-glm-5-2"),
            ] {
                if catalog_ids.iter().any(|id| id == target) {
                    ids.push(alias.to_owned());
                }
            }
        }
        // (id, from_custom, declared limits, custom caps)
        type Merged = (String, bool, (i64, i64), Option<BTreeMap<String, bool>>);
        let mut merged: Vec<Merged> = Vec::new();
        let mut seen_ids = HashSet::new();
        let mut add = |raw: &str,
                       from_custom: bool,
                       from_catalog: bool,
                       limits: (i64, i64),
                       caps: Option<BTreeMap<String, bool>>| {
            let trimmed = raw.trim();
            // Catalog ids are the provider's own spelling and publish verbatim.
            let id = if from_custom || from_catalog {
                trimmed
            } else {
                strip_model_prefix(trimmed, &prefixes)
            };
            if !id.is_empty() && seen_ids.insert(id.to_owned()) {
                merged.push((id.to_owned(), from_custom, limits, caps));
            }
        };
        for raw in &ids {
            // A catalogue that states its own limits outranks every static table.
            let limits = live_by_id
                .get(raw.as_str())
                .filter(|model| model.limits_authoritative)
                .map_or((0, 0), |model| (model.context_length, model.max_output));
            add(raw, false, !explicit, limits, None);
        }
        if let Some(catalog_ids) = catalog_ids {
            for alias in ids.iter().filter(|id| is_mistral_vibe_alias(id)) {
                let target = match alias.as_str() {
                    "mistral-large" | "mistral-large-latest" => "mistral-large-4",
                    "deepseek-v4.1-flash" | "deepseek-v4.1-flash-1017" | "deepseek-v4-1-flash" | "deepseek-v4-flash-1017" => "deepseek-v4-1-flash-1017",
                    "zai-glm-5.3" | "glm-5.3" => "zai-glm-5-3",
                    "zai-glm-5.3-flash" | "glm-5.3-flash" => "zai-glm-5-3-flash",
                    "zai-glm-5.2" | "glm-5.2" => "zai-glm-5-2",
                    _ => continue,
                };
                if let Some(live) = live_by_id.get(target).filter(|_| catalog_ids.iter().any(|id| id == target)) {
                    let mut entry = model_entry(provider_id, &output_alias, target, (live.context_length, live.max_output), None);
                    entry.id = format!("{output_alias}/{alias}");
                    if let Some(block) = live.capabilities.as_ref() {
                        entry.capabilities = serde_json::to_value(block).ok();
                    }
                    self.push(entry);
                }
            }
        }
        for key in [static_alias.as_str(), output_alias.as_str(), provider_id] {
            for custom in customs.get(key).into_iter().flatten() {
                if !is_llm_service_kind(&custom.model_type) {
                    continue;
                }
                if explicit {
                    let id = custom.id.trim();
                    let bare = strip_model_prefix(id, &prefixes);
                    if !pinned.contains(id)
                        && !pinned.contains(bare)
                        && !pinned.contains(&format!("{key}/{bare}"))
                    {
                        continue;
                    }
                }
                busbar_providers::custom_caps::register_custom_model_caps(
                    &output_alias,
                    key,
                    &custom.id,
                    custom.caps.as_ref(),
                    custom.context_window,
                    custom.max_output,
                );
                add(
                    &custom.id,
                    true,
                    false,
                    (custom.context_window, custom.max_output),
                    custom.caps.clone(),
                );
            }
        }
        for target in aliases.values() {
            if prefixes.iter().any(|prefix| {
                target
                    .strip_prefix(*prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
            }) {
                if explicit {
                    let trimmed = target.trim();
                    let bare = strip_model_prefix(trimmed, &prefixes);
                    if !pinned.contains(trimmed) && !pinned.contains(bare) {
                        continue;
                    }
                }
                add(target, false, false, (0, 0), None);
            }
        }
        for (model, from_custom, limits, caps) in merged {
            if [output_alias.as_str(), static_alias.as_str(), provider_id]
                .into_iter()
                .any(|key| model_disabled(&self.disabled, key, &model))
                || (explicit && !from_custom && !pinned.contains(&model))
                || !is_llm_model_entry(
                    [&output_alias, &static_alias, provider_id],
                    &model,
                    from_custom,
                )
            {
                continue;
            }
            // A custom gateway's catalog entry is keyed by its public prefix, not the node's storage id.
            let caps_provider = if is_compatible_provider_id(provider_id) {
                output_alias.as_str()
            } else {
                provider_id
            };
            let mut entry =
                model_entry(caps_provider, &output_alias, &model, limits, caps.as_ref());
            // A resolver's own capability block (Kiro, Codex, Qoder, Zed, ...) is published
            // verbatim; the listing then carries no static thinking levels.
            if let Some(block) = live_by_id
                .get(model.as_str())
                .and_then(|live| live.capabilities.as_ref())
            {
                entry.capabilities = serde_json::to_value(block).ok();
                entry.thinking_levels.clear();
            }
            self.push(entry);
        }
    }

    /// The static catalog of every noAuth provider without an active connection.
    fn append_no_auth_catalog(&mut self, connected: &[String]) {
        let mut covered = HashSet::new();
        for provider in connected {
            covered.insert(provider.clone());
            covered.insert(busbar_providers::registry::resolve_alias(provider).to_owned());
            covered.insert(busbar_providers::registry::provider_alias(provider).to_owned());
        }
        for (alias, models) in busbar_providers::models::provider_model_entries() {
            if covered.contains(alias) || !is_publishable_key(alias) || !no_auth_provider(alias) {
                continue;
            }
            if !crate::connections::scope_allows_no_auth(
                self.client.as_ref(),
                busbar_providers::registry::resolve_alias(alias),
            ) {
                continue;
            }
            if hidden_provider(alias) {
                continue;
            }
            for model in models {
                if model_disabled(&self.disabled, alias, model)
                    || !is_llm_model_entry([alias, alias, alias], model, false)
                {
                    continue;
                }
                self.append_static(alias, model);
            }
        }
    }
}

/// A catalog key is published once, under the alias upstream uses.
fn is_publishable_key(alias: &str) -> bool {
    let canon = busbar_providers::registry::resolve_alias(alias);
    canon == alias || busbar_providers::registry::provider_alias(canon) == alias
}

/// Go `connMap`: a seat prefix may name a connection (id or account name) instead of a provider.
fn seat_providers(conns: &[ProviderConnection]) -> HashMap<String, String> {
    let mut map = HashMap::with_capacity(conns.len() * 4);
    for conn in conns.iter().filter(|conn| !conn.provider.is_empty()) {
        map.insert(conn.id.clone(), conn.provider.clone());
        if let Some(name) = conn.name.as_deref().filter(|name| !name.is_empty()) {
            map.insert(name.to_owned(), conn.provider.clone());
            map.insert(name.to_lowercase().replace(' ', "-"), conn.provider.clone());
            map.insert(name.to_lowercase(), conn.provider.clone());
        }
    }
    map
}

/// Combo name -> seat ids (an object member contributes its `model`). A row whose models column
/// is not a JSON array has no entry.
type ComboIndex<'a> = HashMap<&'a str, Vec<String>>;

fn combo_index(combos: &[Combo]) -> ComboIndex<'_> {
    combos
        .iter()
        .filter_map(|combo| {
            let members = busbar_db::repo::Repo::parse_combo_models(&combo.models).ok()?;
            let seats = members
                .into_iter()
                .filter_map(|member| match member {
                    Value::String(seat) => Some(seat),
                    Value::Object(mut fields) => fields
                        .remove("model")
                        .and_then(|model| model.as_str().map(str::to_owned)),
                    _ => None,
                })
                .collect();
            Some((combo.name.as_str(), seats))
        })
        .collect()
}

/// A `provider/search` or `provider/fetch` seat is a web tool, not a chat model.
fn is_web_seat(seat: &str) -> bool {
    seat.split_once('/').is_some_and(|(prefix, rest)| {
        !prefix.is_empty()
            && (rest.eq_ignore_ascii_case("search") || rest.eq_ignore_ascii_case("fetch"))
    })
}

fn resolve_seat<'a>(seat: &'a str, conns: &'a HashMap<String, String>) -> (&'a str, &'a str) {
    let (prefix, model) = seat.split_once('/').unwrap_or(("", seat));
    let provider = conns.get(prefix).map_or_else(
        || busbar_providers::models::resolve_provider_alias(prefix),
        String::as_str,
    );
    (provider, model)
}

fn seat_detail(
    seat: &str,
    conns: &HashMap<String, String>,
) -> busbar_providers::caps::CapabilitiesDetail {
    let (provider, model) = resolve_seat(seat, conns);
    let model = ["(max)", "(high)", "(medium)", "(low)"]
        .iter()
        .find_map(|suffix| model.strip_suffix(suffix))
        .unwrap_or(model);
    capabilities_detail(provider, model)
}

/// Go `GetCapabilitiesDetailForModel` fills a max output the tables leave unset from the substring
/// token table; the window is never taken from it (deepseek-chat stays at its declared 128000).
fn capabilities_detail(provider: &str, model: &str) -> busbar_providers::caps::CapabilitiesDetail {
    let mut detail = busbar_providers::caps::get_capabilities_detail_for_model(provider, model);
    if detail.max_output == 0 {
        detail.max_output = busbar_providers::caps::get_model_token_limits(model).1;
    }
    detail
}

/// The concrete chat seats of a combo, nested combos expanded and cycles cut.
fn flatten_combo_seats(index: &ComboIndex, name: &str) -> Vec<String> {
    fn walk(index: &ComboIndex, name: &str, visiting: &mut HashSet<String>, out: &mut Vec<String>) {
        for seat in index.get(name).into_iter().flatten() {
            if seat.contains('/') {
                if !is_web_seat(seat) {
                    out.push(seat.clone());
                }
            } else if visiting.insert(seat.clone()) {
                walk(index, seat, visiting, out);
                visiting.remove(seat);
            }
        }
    }
    let mut out = Vec::new();
    walk(index, name, &mut HashSet::from([name.to_owned()]), &mut out);
    out
}

/// Context window and max output a combo advertises (Go `comboSeatLimits`).
fn combo_limits(
    index: &ComboIndex,
    name: &str,
    settings: Option<&busbar_db::settings::SettingsData>,
    conns: &HashMap<String, String>,
) -> (u32, u32) {
    let (min, max, output) = seat_range(
        index,
        name,
        &mut HashSet::from([name.to_owned()]),
        settings,
        conns,
    );
    (effective_window(settings, name, min, max), output)
}

/// The window a combo advertises from its stored mode and the range its seats span.
fn effective_window(
    settings: Option<&busbar_db::settings::SettingsData>,
    name: &str,
    min: u32,
    max: u32,
) -> u32 {
    let strategy = settings.and_then(|settings| settings.combo_strategies.get(name));
    let custom = strategy.map_or(0, |strategy| u32::try_from(strategy.context_window).unwrap_or(0));
    match strategy.map_or("", |strategy| strategy.context_window_mode.as_str()) {
        "custom" if custom > 0 => custom,
        "max" if max > 0 => max,
        _ => min,
    }
}

/// Narrowest and widest seat window plus the narrowest max output; zero means unknown and never
/// becomes a bound. A nested combo contributes its own effective window (Go `comboSeatWindowRange`).
fn seat_range(
    index: &ComboIndex,
    name: &str,
    visiting: &mut HashSet<String>,
    settings: Option<&busbar_db::settings::SettingsData>,
    conns: &HashMap<String, String>,
) -> (u32, u32, u32) {
    let mut range = (0, 0, 0);
    let mut fold = |window: u32, output: u32| {
        if window > 0 {
            if range.0 == 0 || window < range.0 {
                range.0 = window;
            }
            range.1 = range.1.max(window);
        }
        if output > 0 && (range.2 == 0 || output < range.2) {
            range.2 = output;
        }
    };
    for seat in index.get(name).into_iter().flatten() {
        if seat.contains('/') {
            if !is_web_seat(seat) {
                let detail = seat_detail(seat, conns);
                fold(detail.context_window, detail.max_output);
            }
        } else if index.contains_key(seat.as_str()) && visiting.insert(seat.clone()) {
            let (min, max, output) = seat_range(index, seat, visiting, settings, conns);
            visiting.remove(seat);
            fold(effective_window(settings, seat, min, max), output);
        }
    }
    range
}

/// The models `client` (a client account; `None` for the operator's keys) may be offered: those
/// of its own connections, never of anyone else's.
pub fn build_models(
    state: &ChatState,
    mode: ModelListMode,
    client: Option<&busbar_db::repo::ClientScope>,
) -> busbar_core::Result<(Vec<ModelEntry>, usize)> {
    let client_id = client.map(|client| client.key_id.as_str());
    let all_conns = state
        .repo
        .get_provider_connections_in_scope("", false, client_id)?;
    // The operator's active switch applies to no client.
    let active: Vec<&ProviderConnection> = all_conns
        .iter()
        .filter(|conn| !conn.provider.is_empty() && (client.is_some() || conn.is_active == 1))
        .collect();
    // A client with no connection of its own gets no list to pick from; the full catalog is the
    // operator's fallback.
    let mode = if client.is_some() && mode == ModelListMode::Catalog {
        ModelListMode::All
    } else {
        mode
    };
    let active_count = active
        .iter()
        .map(|conn| busbar_providers::registry::resolve_alias(&conn.provider))
        .collect::<HashSet<_>>()
        .len();
    let mut usable = HashSet::new();
    for conn in &active {
        usable.insert(conn.provider.clone());
        usable.insert(busbar_providers::registry::resolve_alias(&conn.provider).to_owned());
    }
    usable.extend(
        busbar_providers::registry::iter()
            .filter(|(_, config)| config.no_auth)
            .map(|(id, _)| id.to_owned()),
    );

    let mut builder = Builder {
        state,
        disabled: disabled_index(&state.repo, client_id),
        entries: Vec::new(),
        seen: HashSet::new(),
        seat_providers: seat_providers(&all_conns),
        client: client.cloned(),
    };
    builder.append_combos()?;
    let mut filter_connected = mode == ModelListMode::Connected;
    let catalog_when_empty = active.is_empty() && client.is_none();
    // Rows exist but none is active: narrow to the noAuth subset rather than
    // re-advertising providers the operator switched off.
    if catalog_when_empty
        && !all_conns.is_empty()
        && !filter_connected
        && mode != ModelListMode::Catalog
    {
        filter_connected = true;
    }
    let customs = state.repo.get_custom_models()?.into_iter().fold(
        BTreeMap::<String, Vec<CustomModel>>::new(),
        |mut result, model| {
            if !model.provider_alias.is_empty() && !model.id.is_empty() {
                result
                    .entry(model.provider_alias.clone())
                    .or_default()
                    .push(model);
            }
            result
        },
    );
    let node_prefixes = state
        .repo
        .get_provider_node_prefix_map()
        .unwrap_or_default();

    if catalog_when_empty || mode == ModelListMode::Catalog {
        for (alias, models) in busbar_providers::models::provider_model_entries() {
            if !is_publishable_key(alias)
                || (filter_connected && !is_usable_provider(alias, &usable))
                || hidden_provider(alias)
            {
                continue;
            }
            for model in models {
                if model_disabled(&builder.disabled, alias, model)
                    || !is_llm_model_entry([alias, alias, alias], model, false)
                {
                    continue;
                }
                builder.append_static(alias, model);
            }
        }
        let mut alive: HashSet<String> = busbar_providers::registry::iter()
            .map(|(id, _)| id.to_owned())
            .collect();
        alive.extend(busbar_providers::registry::aliases().map(|(alias, _)| alias.to_owned()));
        for node in state.repo.get_provider_nodes().unwrap_or_default() {
            if let Some(prefix) = node_prefixes.get(&node.id) {
                alive.insert(prefix.clone());
            }
            alive.insert(node.id);
        }
        alive.extend(all_conns.iter().map(|conn| conn.provider.clone()));
        builder.append_loose_customs(&customs, &node_prefixes, filter_connected, &usable, &alive);
        return Ok((builder.entries, active_count));
    }

    let aliases = state.repo.get_model_aliases().unwrap_or_default();
    let mut order: Vec<(String, Option<&ProviderConnection>)> = Vec::new();
    for conn in &active {
        if hidden_provider(&conn.provider)
            || (filter_connected && !is_usable_provider(&conn.provider, &usable))
            || order.iter().any(|(provider, _)| *provider == conn.provider)
        {
            continue;
        }
        order.push((conn.provider.clone(), Some(conn)));
    }
    // noAuth providers are published whether or not the operator created a connection.
    let mut no_auth_ids = busbar_providers::registry::iter()
        .filter(|(_, config)| config.no_auth && !config.hidden)
        .map(|(id, _)| id)
        .collect::<Vec<_>>();
    no_auth_ids.sort_unstable();
    for id in no_auth_ids {
        let alias = busbar_providers::registry::provider_alias(id);
        if order
            .iter()
            .any(|(provider, _)| provider == id || provider == alias)
            || !crate::connections::scope_allows_no_auth(client, id)
        {
            continue;
        }
        order.push((alias.to_owned(), None));
    }
    for (provider, conn) in &order {
        builder.append_connection(*conn, provider, &customs, &aliases, &node_prefixes);
    }
    if filter_connected {
        let connected = order
            .iter()
            .map(|(provider, _)| provider.clone())
            .collect::<Vec<_>>();
        builder.append_no_auth_catalog(&connected);
    }
    Ok((builder.entries, active_count))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModelListMode {
    All,
    Connected,
    Catalog,
}
impl ModelListMode {
    pub fn from_query(uri: &str) -> Self {
        let query = uri.split_once('?').map_or("", |(_, query)| query);
        let flags = url::form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect::<HashMap<_, _>>();
        let enabled = |key: &str| {
            flags.get(key).is_some_and(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes"
                )
            })
        };
        if enabled("connected") {
            Self::Connected
        } else if enabled("all") {
            Self::Catalog
        } else {
            Self::All
        }
    }
}

pub(crate) enum ListError {
    Build(busbar_core::Error),
    Policy(crate::access_policy::PolicyUnavailable),
}

/// The models `key` may see, built from the connections it may use and cut down to what its
/// allow lists grant (the native patterns and Busbar's access list). Blocking.
pub(crate) fn visible_models(
    state: &ChatState,
    mode: ModelListMode,
    key: Option<&busbar_db::repo::ApiKey>,
) -> Result<(Vec<ModelEntry>, usize), ListError> {
    let memo = busbar_db::repo::RequestMemo::for_key(key);
    let (mut entries, connections) =
        build_models(state, mode, memo.client().as_ref()).map_err(ListError::Build)?;
    let Some(key) = key else {
        return Ok((entries, connections));
    };
    if memo.client().is_none()
        && let Some(own) = crate::combo::availability::ComboAvailability::own(&state.repo, &key.id)
    {
        entries.retain(|entry| own.is_entry_available(&entry.id));
    }
    let unavailable = |_| ListError::Policy(crate::access_policy::PolicyUnavailable);
    let allowed = state.repo.get_allowed_models(&key.id).map_err(unavailable)?;
    entries.retain(|entry| {
        access::model_allowed(
            &allowed,
            &access::candidates(&entry.id, Some(&entry.owned_by)),
        )
    });
    if let Some(access) =
        crate::key_access::Access::open(state, &memo, key).map_err(ListError::Policy)?
    {
        let mut kept = Vec::with_capacity(entries.len());
        for entry in entries {
            if access
                .allows_listed(&entry.id, entry.owned_by == "combo", false)
                .map_err(ListError::Policy)?
            {
                kept.push(entry);
            }
        }
        entries = kept;
    }
    Ok((entries, connections))
}

/// Resolves the live feeds of the connections the key's list is built from, so the list reads a
/// warm cache.
pub(crate) async fn warm_live_catalogs(state: &ChatState, key: Option<&busbar_db::repo::ApiKey>) {
    let client = key.and_then(busbar_db::repo::ApiKey::client_scope);
    if let Ok(conns) = state.repo.get_provider_connections_in_scope(
        "",
        true,
        client.as_ref().map(|client| client.key_id.as_str()),
    ) {
        crate::live_catalog::warm(state, &conns).await;
    }
}

#[axum::debug_handler]
pub async fn models_handler(
    State(state): State<ChatState>,
    request: axum::extract::Request,
) -> Response {
    let mode = ModelListMode::from_query(&request.uri().to_string());
    let key = request
        .extensions()
        .get::<AuthenticatedApiKey>()
        .map(|key| key.0.clone());
    drop(request);
    let cache_key = model_list_cache_key(key.as_ref(), mode);
    if let Ok(mut cache) = MODEL_LIST_CACHE.lock()
        && let Some(entry) = cache.get(&cache_key, Instant::now())
    {
        return cached_model_list_response(entry);
    }
    // The count is of the operator's accounts, which a key with a model list does not see.
    let show_connections = key.as_ref().is_none_or(|key| key.model_access().is_none());
    warm_live_catalogs(&state, key.as_ref()).await;
    match tokio::task::spawn_blocking(move || visible_models(&state, mode, key.as_ref())).await {
        Ok(Err(ListError::Policy(unavailable))) => crate::access_policy::access_error_response(
            &crate::access_policy::AccessError::Unavailable(unavailable),
        ),
        Ok(Ok((entries, connections))) => {
            let mode = match mode {
                ModelListMode::All => "all",
                ModelListMode::Connected => "connected",
                ModelListMode::Catalog => "catalog",
            };
            let response = models_response(
                show_connections.then_some(connections),
                mode,
                entries.into_iter().map(wire_model).collect(),
            );
            cache_model_list_response(&cache_key, response).await
        }
        Ok(Err(ListError::Build(error))) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(json!({"error":error.to_string()})),
        )
            .into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(json!({"error":error.to_string()})),
        )
            .into_response(),
    }
}

fn wire_model(entry: ModelEntry) -> Value {
    let mut result = json!({"id":entry.id,"object":entry.object,"owned_by":entry.owned_by});
    if let Some(caps) = entry.capabilities {
        result["capabilities"] = caps;
    }
    if let Some(context) = entry.context_length {
        result["context_length"] = json!(context);
        result["context_window"] = json!(context);
        result["limit"]["context"] = json!(context);
    }
    if let Some(output) = entry.max_completion_tokens {
        result["max_completion_tokens"] = json!(output);
        result["limit"]["output"] = json!(output);
    }
    if !entry.thinking_levels.is_empty() {
        result["thinking_levels"] = json!(entry.thinking_levels);
    }
    if let Some(pricing) = entry.pricing {
        result["pricing"] = pricing;
    }
    result
}

#[axum::debug_handler]
pub async fn models_info_handler(
    State(state): State<ChatState>,
    request: axum::extract::Request,
) -> Response {
    let decoded = url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
        .find(|(name, _)| name == "id")
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default();
    if decoded.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "missing id query parameter");
    }
    let key = request
        .extensions()
        .get::<AuthenticatedApiKey>()
        .map(|key| key.0.clone());
    drop(request);
    // A key that cannot dispatch the model gets no metadata for it either.
    let allowed = key_allowlist(&state, key.as_ref().map(|key| key.id.as_str()));
    if !allowed.is_empty() && !access::model_allowed(&allowed, &access::candidates(&decoded, None))
    {
        return crate::service::model_access_error(&access::denial_message(&decoded));
    }
    tokio::task::spawn_blocking(move || model_info_response_sync(state, decoded, key))
        .await
        .unwrap_or_else(|_| {
            error_response(StatusCode::INTERNAL_SERVER_ERROR, "model lookup failed")
        })
}

fn model_info_response_sync(
    state: ChatState,
    decoded: String,
    key: Option<busbar_db::repo::ApiKey>,
) -> Response {
    let memo = busbar_db::repo::RequestMemo::for_key(key.as_ref());
    if let Some(key) = &key
        && let Err(denied) = crate::key_access::check_requested(&state, &memo, key, &decoded)
    {
        return crate::access_policy::access_error_response(&denied);
    }
    let Ok(target) = crate::resolution::resolve_model_for_request(&state, &decoded, &memo) else {
        return error_response(
            StatusCode::NOT_FOUND,
            &format!("model not found: {decoded}"),
        );
    };
    // A custom gateway's limits are keyed by its public prefix, not the node's storage id.
    let prefix = decoded.split_once('/').map_or("", |(prefix, _)| prefix);
    let caps_provider = if is_compatible_provider_id(&target.provider) && !prefix.is_empty() {
        prefix
    } else {
        target.provider.as_str()
    };
    let mut detail = capabilities_detail(caps_provider, &target.model);
    let declared = state
        .repo
        .get_custom_models()
        .unwrap_or_default()
        .into_iter()
        .find(|custom| {
            custom.id == target.model
                && (custom.provider_alias == prefix || custom.provider_alias == target.provider)
        });
    if let Some(custom) = declared {
        if let Some(window) = u32::try_from(custom.context_window).ok().filter(|v| *v > 0) {
            detail.context_window = window;
        }
        if let Some(output) = u32::try_from(custom.max_output).ok().filter(|v| *v > 0) {
            detail.max_output = output;
        }
    }
    let input = detail.context_window.saturating_sub(detail.max_output);
    // An image or non-LLM model id points discovery clients at the image lane (#2291).
    let endpoint = if busbar_providers::models::provider_model_kind(&target.provider, &target.model)
        == Some("image")
        || detail.image_output
        || !is_llm_model_id(&target.model)
    {
        kind_endpoint("image")
    } else {
        "/v1/chat/completions"
    };
    let mut response = json!({"id":decoded,"object":"model","owned_by":target.provider,"endpoint":endpoint,"context_length":detail.context_window,"context_window":detail.context_window,"max_completion_tokens":detail.max_output,"max_input_tokens":input,"max_output_tokens":detail.max_output});
    if !target.combo_models.is_empty() {
        response["combo"] = json!(true);
        // What a combo is made of is the operator's to show; a key with its own rules sees none of it.
        if key.as_ref().is_none_or(|key| !key.has_model_rule()) {
            response["strategy"] = json!(target.strategy);
            response["models"] = json!(target.combo_models);
        }
    }
    (StatusCode::OK, axum::Json(response)).into_response()
}

fn key_allowlist(state: &ChatState, key_id: Option<&str>) -> Vec<String> {
    key_id
        .and_then(|id| state.repo.get_allowed_models(id).ok())
        .unwrap_or_default()
}

/// `GET /models/*`: a known kind slug lists that kind, anything else is a
/// `provider/model` lookup in the published list.
pub async fn model_lookup_handler(
    State(state): State<ChatState>,
    request: axum::extract::Request,
    model: String,
) -> Response {
    let model = model.trim().trim_matches('/').to_owned();
    if model.is_empty() {
        return models_handler(State(state), request).await;
    }
    if matches!(
        model.as_str(),
        "image" | "tts" | "stt" | "embedding" | "image-to-text" | "web"
    ) {
        return models_by_kind_handler(State(state), request, model).await;
    }
    let key = request
        .extensions()
        .get::<AuthenticatedApiKey>()
        .map(|key| key.0.clone());
    drop(request);
    let not_found = |model: &str| {
        (StatusCode::NOT_FOUND, axum::Json(json!({"error":{"message":format!("The model '{model}' does not exist or you do not have access to it."),"type":"invalid_request_error","code":"model_not_found"}}))).into_response()
    };
    let allowed = key_allowlist(&state, key.as_ref().map(|key| key.id.as_str()));
    if !allowed.is_empty() && !access::model_allowed(&allowed, &access::candidates(&model, None)) {
        return crate::service::model_access_error(&access::denial_message(&model));
    }
    let lookup = tokio::task::spawn_blocking({
        let state = state.clone();
        let model = model.clone();
        move || {
            // The default list is connection-scoped once any connection exists, so a
            // noAuth model that ?connected=1 advertises falls back to that list.
            for mode in [ModelListMode::All, ModelListMode::Connected] {
                let (entries, _) = visible_models(&state, mode, key.as_ref())?;
                if let Some(entry) = entries.into_iter().find(|entry| entry.id == model) {
                    return Ok(Some(entry));
                }
            }
            Ok::<_, ListError>(None)
        }
    })
    .await;
    match lookup {
        Ok(Ok(Some(entry))) => (StatusCode::OK, axum::Json(wire_model(entry))).into_response(),
        Ok(Ok(None)) => not_found(&model),
        Ok(Err(ListError::Policy(unavailable))) => crate::access_policy::access_error_response(
            &crate::access_policy::AccessError::Unavailable(unavailable),
        ),
        _ => error_response(StatusCode::INTERNAL_SERVER_ERROR, "model lookup failed"),
    }
}

fn kind_endpoint(kind: &str) -> &'static str {
    match kind {
        "web" => "/v1/search",
        "image" => "/v1/images/generations",
        "tts" => "/v1/audio/speech",
        "stt" => "/v1/audio/transcriptions",
        "embedding" => "/v1/embeddings",
        "rerank" => "/v1/rerank",
        "systemone" => "/v1/systemone",
        _ => "/v1/chat/completions",
    }
}

const IMAGE_MARKERS: &[&str] = &[
    "imagen",
    "image",
    "dall-e",
    "gpt-image",
    "flux",
    "stable-diffusion",
    "stable-image",
    "sd3",
    "sd35",
    "seedance",
    "seedream",
    "recraft",
    "gen4_image",
    "gen4-image",
    "kling",
    "venice-sd",
    "sdwebui",
];

/// Reports whether a model ID belongs in the image catalog.
fn is_image_model_id(model: &str) -> bool {
    let model = model.to_lowercase();
    IMAGE_MARKERS.iter().any(|marker| model.contains(marker))
}

/// A provider's catalog image models in catalog order, matched by marker so a new
/// image family lands without an edit here.
fn image_models_for_provider(provider: &str) -> Vec<&'static str> {
    busbar_providers::models::provider_models_for(provider)
        .map(|catalog| {
            catalog
                .iter()
                .map(String::as_str)
                .filter(|model| is_image_model_id(model))
                .collect()
        })
        .unwrap_or_default()
}

/// The addressable default model published when provider catalog has no image family.
fn default_image_model(provider: &str) -> &'static str {
    image_models_for_provider(provider)
        .first()
        .copied()
        .or_else(|| busbar_providers::models::provider_models_for(provider).and_then(|models| models.first().map(String::as_str)))
        .unwrap_or("default")
}

/// `GET /models/{kind}`: models filtered by service kind; an unknown kind is an empty list.
pub async fn models_by_kind_handler(
    State(state): State<ChatState>,
    request: axum::extract::Request,
    kind: String,
) -> Response {
    let key = request
        .extensions()
        .get::<AuthenticatedApiKey>()
        .map(|key| key.0.clone());
    drop(request);
    let created = chrono::Utc::now().timestamp();
    // (id, kind, owned_by, endpoint)
    let mut entries: Vec<(String, String, String, &'static str)> = Vec::new();
    if kind == "web" {
        for meta in busbar_providers::registry::metadata() {
            let Some(config) = busbar_providers::registry::get(meta.id) else {
                continue;
            };
            let alias = meta.alias;
            if config.search_url.is_some() {
                entries.push((
                    format!("{alias}/search"),
                    "webSearch".into(),
                    alias.to_owned(),
                    "/v1/search",
                ));
            }
            if config.fetch_url.is_some() {
                entries.push((
                    format!("{alias}/fetch"),
                    "webFetch".into(),
                    alias.to_owned(),
                    "/v1/web/fetch",
                ));
            }
        }
        entries.sort_by(|left, right| left.0.cmp(&right.0));
    } else {
        let endpoint = kind_endpoint(&kind);
        for (id, config) in busbar_providers::registry::iter() {
            let image_models = if kind == "image" {
                image_models_for_provider(id)
            } else {
                Vec::new()
            };
            let matched = match kind.as_str() {
                "image" => config.image_url.is_some() || !image_models.is_empty(),
                "tts" => config.tts_url.is_some(),
                "stt" => config.stt_url.is_some(),
                "systemone" => config.systemone_url.is_some(),
                "embedding" | "rerank" => config
                    .base_url
                    .is_some_and(|url| url.contains("/embeddings")),
                "image-to-text" => true,
                _ => false,
            };
            if !matched {
                continue;
            }
            if kind == "image" {
                if image_models.is_empty() {
                    // A bare ImageURL provider still needs an addressable id.
                    let fallback = default_image_model(id);
                    entries.push((
                        format!("{id}/{fallback}"),
                        kind.clone(),
                        id.to_owned(),
                        endpoint,
                    ));
                }
                for model in image_models {
                    entries.push((
                        format!("{id}/{model}"),
                        kind.clone(),
                        id.to_owned(),
                        endpoint,
                    ));
                }
                continue;
            }
            entries.push((id.to_owned(), kind.clone(), id.to_owned(), endpoint));
        }
    }
    let allowed = key_allowlist(&state, key.as_ref().map(|key| key.id.as_str()));
    let listing = tokio::task::spawn_blocking({
        let state = state.clone();
        move || -> Result<_, crate::access_policy::PolicyUnavailable> {
            let memo = busbar_db::repo::RequestMemo::for_key(key.as_ref());
            let access = match &key {
                Some(key) => crate::key_access::Access::open(&state, &memo, key)?,
                None => None,
            };
            // A client lists only the kinds its own accounts offer.
            let owned: Option<std::collections::HashSet<String>> = key
                .as_ref()
                .and_then(busbar_db::repo::ApiKey::client_scope)
                .map(|client| {
                    state
                        .repo
                        .get_provider_connections_in_scope("", true, Some(&client.key_id))
                        .unwrap_or_default()
                        .into_iter()
                        .map(|connection| connection.provider)
                        .collect()
                });
            let mut kept = Vec::with_capacity(entries.len());
            for entry in entries {
                if owned.as_ref().is_some_and(|owned| {
                    !owned.contains(busbar_providers::models::resolve_provider_alias(&entry.2))
                }) {
                    continue;
                }
                if !(allowed.is_empty()
                    || access::model_allowed(
                        &allowed,
                        &access::candidates(&entry.0, Some(&entry.2)),
                    ))
                {
                    continue;
                }
                if let Some(access) = &access
                    && !access.allows_listed(
                        &entry.0,
                        false,
                        matches!(entry.1.as_str(), "webSearch" | "webFetch") || !entry.0.contains('/'),
                    )?
                {
                    continue;
                }
                kept.push(entry);
            }
            Ok(kept)
        }
    })
    .await;
    let entries = match listing {
        Ok(Ok(kept)) => kept,
        Ok(Err(unavailable)) => {
            return crate::access_policy::access_error_response(
                &crate::access_policy::AccessError::Unavailable(unavailable),
            );
        }
        Err(_) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, "model lookup failed"),
    };
    let data = entries
        .into_iter()
        .map(|(id, entry_kind, owner, endpoint)| {
            json!({"id":id,"object":"model","kind":entry_kind,"owned_by":owner,"endpoint":endpoint,"created":created})
        })
        .collect::<Vec<_>>();
    (
        StatusCode::OK,
        axum::Json(json!({"object":"list","data":data})),
    )
        .into_response()
}

#[cfg(test)]
mod wire_model_tests {
    use super::{ModelEntry, wire_model};

    #[test]
    fn publishes_context_window_for_model_discovery_clients() {
        let model = ModelEntry {
            id: "fp/deepseek-v4-pro".into(),
            object: "model".into(),
            owned_by: "fp".into(),
            capabilities: None,
            context_length: Some(850_000),
            max_completion_tokens: Some(32_768),
            thinking_levels: Vec::new(),
            pricing: None,
        };

        let json = wire_model(model);

        assert_eq!(json["context_length"], 850_000);
        assert_eq!(json["context_window"], 850_000);
        assert_eq!(json["limit"]["context"], 850_000);
        assert_eq!(json["limit"]["output"], 32_768);
    }
}

#[cfg(test)]
mod model_list_cache_tests {
    use super::ModelListCache;
    use axum::http::{HeaderMap, StatusCode};
    use std::time::{Duration, Instant};

    #[test]
    fn caches_response_by_key_and_mode_until_ttl_expires() {
        let mut cache = ModelListCache::new(2, Duration::from_secs(15));
        let now = Instant::now();
        cache.insert(
            "operator:all",
            StatusCode::OK,
            HeaderMap::new(),
            b"cached models".to_vec(),
            now,
        );

        assert!(cache.get("client:all", now).is_none());
        assert!(cache.get("operator:connected", now).is_none());
        assert_eq!(
            cache.get("operator:all", now).map(|entry| entry.body),
                Some(b"cached models".to_vec())
        );
        assert!(
            cache
                .get("operator:all", now + Duration::from_secs(16))
                .is_none()
        );
    }

    #[test]
    fn evicts_oldest_response_when_capacity_is_reached() {
        let mut cache = ModelListCache::new(1, Duration::from_secs(15));
        let now = Instant::now();
        for key in ["operator:all", "operator:connected"] {
            cache.insert(
                key,
                StatusCode::OK,
                HeaderMap::new(),
                b"cached models".to_vec(),
                now,
            );
        }
        assert!(cache.get("operator:all", now).is_none());
        assert!(cache.get("operator:connected", now).is_some());
    }
}

#[cfg(test)]
mod image_catalog_tests {
    use super::{default_image_model, image_models_for_provider, is_image_model_id};

    // go: internal/providers/image_catalog_test.go::TestIsImageModelID
    #[test]
    fn is_image_model_id_matches_go_catalog_classifier() {
        for (model, expected) in [
            ("dall-e-3", true),
            ("gpt-image", true),
            ("google/imagen-3.0-generate-002", true),
            ("fal-ai/flux-pro/v1.1", true),
            ("gemini-3.1-flash-image-preview", true),
            ("bytedance-seedance-2.0", true),
            ("deeprelay/seedream-4.0", true),
            ("fal-ai/recraft-v3", true),
            ("fal-ai/stable-diffusion-v35-large", true),
            ("DALL-E-2", true),
            ("gpt-4o-mini-tts", false),
            ("gemini-embedding-001", false),
            ("google/veo-3.1", false),
            ("claude-sonnet-4-6", false),
            ("", false),
        ] {
            assert_eq!(is_image_model_id(model), expected, "{model}");
        }
    }

    // go: internal/providers/image_catalog_test.go::TestImageModelsForProvider_MatchesShippedCatalog
    #[test]
    fn image_models_for_provider_matches_shipped_catalog() {
        for (provider, expected) in [("fal-ai", "fal-ai/flux-pro/v1.1"), ("openai", "dall-e-3")] {
            let models = image_models_for_provider(provider);
            assert!(!models.is_empty(), "{provider}");
            assert!(models.iter().all(|model| is_image_model_id(model)), "{provider}");
            assert!(models.contains(&expected), "{provider}: {models:?}");
        }
    }

    // go: internal/providers/image_catalog_test.go::TestDefaultImageModel_NeverReturnsBareAlias
    #[test]
    fn default_image_model_never_returns_bare_alias() {
        for provider in ["xai", "openrouter", "stability-ai"] {
            let listed = default_image_model(provider);
            assert!(!listed.is_empty(), "{provider}");
            assert_ne!(listed, provider, "{provider}");
        }
    }

    // go: internal/providers/image_catalog_test.go::TestDefaultImageModel_UnknownProviderFallsBack
    #[test]
    fn unknown_provider_has_no_catalog_and_falls_back_to_default() {
        assert!(image_models_for_provider("no-such-provider-xyz").is_empty());
        assert_eq!(default_image_model("no-such-provider-xyz"), "default");
    }
}
