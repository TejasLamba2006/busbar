//! Live MiniMax discovery for the direct API-key lane (Go `live_catalog_minimax.go`).
//!
//! MiniMax lists new models before the static registry knows them, so the account's own catalogue
//! is read from both authenticated feeds (OpenAI-shaped `/v1/models`, Anthropic-shaped
//! `/anthropic/v1/models`), merged over the static registry, and cached per credential: the long
//! TTL when both feeds answered, the short one otherwise. When only one feed fails on a refresh,
//! its previous list is kept instead of dropping its models. This inner cache owns the
//! per-protocol lists; the outer live-catalogue cache still owns request collapsing.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use parking_lot::Mutex;
use sha2::{Digest, Sha256};

use super::{
    LiveModel, Target,
    fetch::{Request, get},
    parse::parse_minimax_models_feed,
};
use crate::ChatState;

const MAX_ACCOUNTS: usize = 128;
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_BODY: usize = 4 << 20;

type Feed = Option<Vec<LiveModel>>;

struct Entry {
    expires_at: Instant,
    models: Vec<LiveModel>,
    openai: Feed,
    anthropic: Feed,
}

/// One credential's cache line; `gate` makes concurrent misses wait for the first fetch.
#[derive(Default)]
struct Slot {
    gate: tokio::sync::Mutex<()>,
    entry: Mutex<Option<Entry>>,
}

#[derive(Default)]
pub(super) struct Cache {
    slots: Mutex<HashMap<String, Arc<Slot>>>,
}

impl Cache {
    fn slot(&self, key: String) -> Arc<Slot> {
        let mut slots = self.slots.lock();
        if !slots.contains_key(&key)
            && slots.len() >= MAX_ACCOUNTS
            && let Some(oldest) = slots.keys().next().cloned()
        {
            slots.remove(&oldest);
        }
        slots.entry(key).or_default().clone()
    }
}

/// Go `fetchMiniMaxLiveCatalog`: empty when both feeds are down so the caller keeps the static
/// registry.
pub(super) async fn fetch(state: &ChatState, target: &Target, token: &str) -> Vec<LiveModel> {
    let key = if target.data.api_key.is_empty() {
        token
    } else {
        target.data.api_key.as_str()
    };
    if key.is_empty() {
        return Vec::new();
    }
    let config = &state.live_catalog.config;
    let slot = state
        .live_catalog
        .minimax
        .slot(hex::encode(Sha256::digest(key.as_bytes())));
    let _leader = slot.gate.lock().await;
    let previous = {
        let guard = slot.entry.lock();
        match guard.as_ref() {
            Some(entry) if Instant::now() < entry.expires_at => return entry.models.clone(),
            Some(entry) => Some((entry.openai.clone(), entry.anthropic.clone())),
            None => None,
        }
    };

    // Both feeds race in parallel: a dead endpoint must not double the wait for the survivor.
    let (openai, anthropic) = tokio::join!(
        feed(
            state,
            target,
            config.endpoints.minimax_openai.as_deref().unwrap_or(super::MINIMAX_OPENAI_URL),
            vec![("Authorization".into(), format!("Bearer {key}"))],
        ),
        feed(
            state,
            target,
            config
                .endpoints
                .minimax_anthropic
                .as_deref()
                .unwrap_or(super::MINIMAX_ANTHROPIC_URL),
            vec![
                ("x-api-key".into(), key.to_owned()),
                ("anthropic-version".into(), "2023-06-01".into()),
            ],
        ),
    );
    let ttl = if openai.is_some() && anthropic.is_some() {
        config.minimax_ttl
    } else {
        config.minimax_partial_ttl
    };
    let (kept_openai, kept_anthropic) = previous.unwrap_or_default();
    let openai = openai.or(kept_openai);
    let anthropic = anthropic.or(kept_anthropic);
    let models = merge(openai.as_deref(), anthropic.as_deref());
    *slot.entry.lock() = Some(Entry {
        expires_at: Instant::now() + ttl,
        models: models.clone(),
        openai,
        anthropic,
    });
    models
}

/// One authenticated feed: any failure (transport, non-200, malformed, empty) is `None`.
async fn feed(
    state: &ChatState,
    target: &Target,
    url: &str,
    headers: Vec<(String, String)>,
) -> Feed {
    let body = get(
        state,
        target,
        Request {
            url: url.to_owned(),
            headers,
            timeout: FETCH_TIMEOUT,
            limit: MAX_BODY,
            // A catalogue that redirects is not the catalogue, and `x-api-key` would follow it.
            follow_redirects: false,
        },
    )
    .await?;
    parse_minimax_models_feed(&body)
}

/// Go `mergeMiniMaxLiveModels`: both feeds layered over the static registry. Statically declared
/// models (chat and non-chat) survive, live ids are added, and a feed's display name or stated
/// limits win over the static entry. No live ids at all yields nothing.
fn merge(openai: Option<&[LiveModel]>, anthropic: Option<&[LiveModel]>) -> Vec<LiveModel> {
    let live = openai
        .into_iter()
        .chain(anthropic)
        .flatten()
        .collect::<Vec<_>>();
    if live.is_empty() {
        return Vec::new();
    }
    let mut names = HashMap::new();
    let mut limits = HashMap::new();
    for model in &live {
        if !model.name.is_empty() && model.name != model.id {
            names.insert(model.id.as_str(), model.name.as_str());
        }
        if model.limits_authoritative {
            limits.entry(model.id.as_str()).or_insert(*model);
        }
    }
    let mut out: Vec<LiveModel> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut add = |model: LiveModel| match index.get(&model.id) {
        Some(at) => out[*at] = model,
        None => {
            index.insert(model.id.clone(), out.len());
            out.push(model);
        }
    };
    for id in busbar_providers::models::provider_models_for("minimax").unwrap_or_default() {
        add(LiveModel {
            id: id.clone(),
            name: id.clone(),
            ..LiveModel::default()
        });
    }
    for model in live {
        let name = [model.name.as_str(), names.get(model.id.as_str()).copied().unwrap_or("")]
            .into_iter()
            .find(|name| !name.is_empty() && *name != model.id)
            .unwrap_or(&model.id)
            .to_owned();
        let mut merged = LiveModel {
            id: model.id.clone(),
            name,
            ..LiveModel::default()
        };
        if let Some(stated) = limits.get(model.id.as_str()) {
            merged.context_length = stated.context_length;
            merged.max_output = stated.max_output;
            merged.limits_authoritative = true;
        }
        add(merged);
    }
    out
}
