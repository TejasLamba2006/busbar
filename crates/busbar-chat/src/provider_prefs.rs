//! The request-level `provider` routing object (Go `provider_prefs*.go`): a client steers which
//! providers may serve one turn without the operator touching any combo. The default value is
//! inert, so a request that does not send one pays nothing for the feature.

use std::collections::{BTreeMap, HashMap, HashSet};

use busbar_core::Error;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Value, value::RawValue};

use crate::provider_sort::{SortMetrics, normalize_sort, sort_tail_by_metric};
use crate::{ChatState, ModelTarget};

/// Capabilities the request carries, keyed by the capability table's names. Only `true` entries
/// count.
pub type Requirements = BTreeMap<String, bool>;

#[derive(Clone, Debug, Default, Serialize)]
pub struct ProviderPreferences {
    /// Tried first, in this sequence; unlisted entries keep their relative order behind them.
    pub order: Vec<String>,
    /// Restricts candidates to these providers.
    pub only: Vec<String>,
    /// Excludes these providers.
    pub ignore: Vec<String>,
    /// Explicit `false` turns `order` into a hard allowlist.
    pub allow_fallbacks: Option<bool>,
    /// A client-side budget guard per million tokens, per axis.
    pub max_price: Option<PriceCeiling>,
    /// `price`, `latency` or `throughput`; anything else is dropped at parse.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sort: String,
    /// Drops every candidate whose declared capabilities miss a parameter the request carries.
    #[serde(skip_serializing_if = "is_false")]
    pub require_parameters: bool,
    /// The capability set read off the request body. Serialised as the sorted list of keys so
    /// two identical requests render one cache key.
    #[serde(
        skip_serializing_if = "requirements_empty",
        serialize_with = "serialize_requirements"
    )]
    pub requirements: Requirements,
    /// Custom provider-node prefix -> node id, set by the pipeline before filtering.
    #[serde(skip)]
    pub prefix_to_node: HashMap<String, String>,
}

/// Go `maxPriceCeiling`: both axes are optional so `{"max_price":{}}` caps nothing.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct PriceCeiling {
    pub prompt: Option<f64>,
    pub completion: Option<f64>,
}

fn is_false(value: &bool) -> bool {
    !value
}

fn required_keys(required: &Requirements) -> Vec<String> {
    required
        .iter()
        .filter(|(_, on)| **on)
        .map(|(key, _)| key.clone())
        .collect()
}

fn requirements_empty(required: &Requirements) -> bool {
    required.values().all(|on| !on)
}

fn serialize_requirements<S: Serializer>(
    required: &Requirements,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    required_keys(required).serialize(serializer)
}

impl PriceCeiling {
    pub fn armed(&self) -> bool {
        self.prompt.is_some() || self.completion.is_some()
    }

    /// Whether one candidate's list price sits at or below the ceiling on every capped axis. A
    /// candidate with no price row is refused: a ceiling that cannot be checked is not a ceiling.
    pub fn permits(&self, provider: &str, model: &str) -> bool {
        let Some(rates) = busbar_policy::pricing::get_pricing_for_model(provider, model) else {
            return false;
        };
        self.prompt.is_none_or(|limit| rates.input_per_1m <= limit)
            && self
                .completion
                .is_none_or(|limit| rates.output_per_1m <= limit)
    }

    fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(prompt) = self.prompt {
            parts.push(format!("prompt<={prompt}"));
        }
        if let Some(completion) = self.completion {
            parts.push(format!("completion<={completion}"));
        }
        format!("max_price={}", parts.join(","))
    }
}

/// Go `normalizeProviderToken`: trimmed, lowercased and alias-folded; unknown spellings pass
/// through so a custom node id matches itself.
pub fn normalize_provider_token(token: &str) -> String {
    let token = token.trim().to_lowercase();
    busbar_providers::models::resolve_provider_alias(&token).to_owned()
}

/// Alias resolution is additive: a spelling that is both a registry alias and a node prefix
/// matches either reading.
pub fn provider_id_set(tokens: &[String]) -> HashSet<String> {
    let mut set = HashSet::with_capacity(tokens.len() * 2);
    for token in tokens {
        let raw = token.trim().to_lowercase();
        if raw.is_empty() {
            continue;
        }
        let id = busbar_providers::models::resolve_provider_alias(&raw).to_owned();
        set.insert(raw);
        if !id.is_empty() {
            set.insert(id);
        }
    }
    set
}

pub fn provider_id_list(tokens: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |value: String| {
        if !out.contains(&value) {
            out.push(value);
        }
    };
    for token in tokens {
        let raw = token.trim().to_lowercase();
        if raw.is_empty() {
            continue;
        }
        let id = busbar_providers::models::resolve_provider_alias(&raw).to_owned();
        push(raw.clone());
        if !id.is_empty() && id != raw {
            push(id);
        }
    }
    out
}

/// Splits `provider/model`; an entry without a slash is all provider.
pub fn split_provider_model(entry: &str) -> (&str, &str) {
    entry.split_once('/').unwrap_or((entry, ""))
}

/// The provider id a `provider/model` entry dispatches through: the node id behind a custom
/// prefix, else the canonical id of the spelling.
pub fn entry_provider_id(entry: &str, prefix_to_node: &HashMap<String, String>) -> String {
    let (prefix, _) = split_provider_model(entry);
    let prefix = prefix.trim().to_lowercase();
    match prefix_to_node.get(&prefix) {
        Some(node) if !node.is_empty() => node.clone(),
        _ => normalize_provider_token(&prefix),
    }
}

/// Whether the set names the entry under either spelling: the id it dispatches to, or the literal
/// prefix the client wrote (never alias-folded: custom prefixes shadow aliases).
pub fn entry_matches_any(
    set: &HashSet<String>,
    entry: &str,
    prefix_to_node: &HashMap<String, String>,
) -> bool {
    if set.is_empty() {
        return false;
    }
    if set.contains(&entry_provider_id(entry, prefix_to_node)) {
        return true;
    }
    let (prefix, _) = split_provider_model(entry);
    set.contains(&prefix.trim().to_lowercase())
}

fn spelling_matches(tokens: &[String], id: &str, prefix_to_node: &HashMap<String, String>) -> bool {
    let set = provider_id_set(tokens);
    set.contains(id)
        || prefix_to_node
            .iter()
            .any(|(prefix, node)| node == id && set.contains(&prefix.trim().to_lowercase()))
}

/// Stably moves entries whose provider appears in `order` to the front, in that sequence.
pub fn order_candidates(
    entries: &[String],
    order: &[String],
    prefix_to_node: &HashMap<String, String>,
) -> Vec<String> {
    if order.is_empty() || entries.len() < 2 {
        return entries.to_vec();
    }
    let rank = |entry: &String| {
        let id = entry_provider_id(entry, prefix_to_node);
        if let Some(at) = order.iter().position(|item| *item == id) {
            return at;
        }
        let (prefix, _) = split_provider_model(entry);
        let prefix = prefix.trim().to_lowercase();
        order
            .iter()
            .position(|item| *item == prefix)
            .unwrap_or(order.len())
    };
    let mut ranked: Vec<(usize, &String)> = entries.iter().map(|entry| (rank(entry), entry)).collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked.into_iter().map(|(_, entry)| entry.clone()).collect()
}

/// Go `capabilityFlag`.
fn capability_flag(caps: &busbar_providers::caps::Capabilities, key: &str) -> bool {
    match key {
        "vision" => caps.vision,
        "pdf" => caps.pdf,
        "audioInput" => caps.audio_input,
        "videoInput" => caps.video_input,
        "imageOutput" => caps.image_output,
        "audioOutput" => caps.audio_output,
        "search" => caps.search,
        "tools" => caps.tools,
        "reasoning" => caps.reasoning,
        _ => false,
    }
}

/// Go `modelSatisfiesHardMapped`: whether a `provider/model` entry covers every required
/// capability. A bare name (a combo) carries none of its own.
pub fn model_satisfies_hard(
    entry: &str,
    required: &[String],
    prefix_to_node: &HashMap<String, String>,
) -> bool {
    let Some((_, model)) = entry.split_once('/') else {
        return false;
    };
    let caps = busbar_providers::caps::get_capabilities_for_model(
        &entry_provider_id(entry, prefix_to_node),
        model,
    );
    required.iter().all(|key| capability_flag(&caps, key))
}

/// Go `DetectRequiredCapabilities` in the map shape the steer carries.
fn detect_requirements(body: &Value) -> Requirements {
    let required = crate::combo::capability::required_capabilities(body);
    [
        ("vision", required.vision),
        ("pdf", required.pdf),
        ("audioInput", required.audio_input),
        ("videoInput", required.video_input),
        ("tools", required.tools),
        ("reasoning", required.reasoning),
    ]
    .into_iter()
    .filter(|(_, on)| *on)
    .map(|(key, _)| (key.to_owned(), true))
    .collect()
}

/// Inverts the stored node map (node id -> prefix) into prefix -> node id.
pub fn invert_node_prefixes(by_id: HashMap<String, String>) -> HashMap<String, String> {
    by_id
        .into_iter()
        .filter_map(|(id, prefix)| {
            let prefix = prefix.trim().to_lowercase();
            (!prefix.is_empty()).then(|| (prefix, id.trim().to_lowercase()))
        })
        .collect()
}

impl ProviderPreferences {
    /// Removes the `provider` object from the body and parses it. A malformed member reads as
    /// absent and never fails the request.
    pub fn take(body: &mut Value) -> Self {
        let Some(provider) = body.as_object_mut().and_then(|object| object.remove("provider"))
        else {
            return Self::default();
        };
        let mut preferences = Self::from_raw(&provider.to_string());
        if preferences.require_parameters {
            preferences.requirements = detect_requirements(body);
        }
        preferences
    }

    /// Go `parseProviderPreferences`: reads the steer off raw body bytes.
    pub fn parse_bytes(body: &[u8]) -> Self {
        let Ok(members) = serde_json::from_slice::<HashMap<String, Box<RawValue>>>(body) else {
            return Self::default();
        };
        let Some(raw) = members.get("provider") else {
            return Self::default();
        };
        let mut preferences = Self::from_raw(raw.get());
        if preferences.require_parameters {
            let value = serde_json::from_slice::<Value>(body).unwrap_or(Value::Null);
            preferences.requirements = detect_requirements(&value);
        }
        preferences
    }

    /// Each member decodes on its own, so a malformed `max_price` (or any other member) is
    /// dropped without losing the members around it.
    fn from_raw(raw: &str) -> Self {
        let Ok(members) = serde_json::from_str::<HashMap<String, Box<RawValue>>>(raw) else {
            return Self::default();
        };
        fn member<'a, T: Deserialize<'a>>(
            members: &'a HashMap<String, Box<RawValue>>,
            key: &str,
        ) -> Option<T> {
            serde_json::from_str(members.get(key)?.get()).ok()
        }
        let list = |key: &str| {
            member::<Option<Vec<String>>>(&members, key)
                .flatten()
                .unwrap_or_default()
        };
        Self {
            order: list("order"),
            only: list("only"),
            ignore: list("ignore"),
            allow_fallbacks: member::<Option<bool>>(&members, "allow_fallbacks").flatten(),
            max_price: member::<PriceCeiling>(&members, "max_price").filter(PriceCeiling::armed),
            sort: member::<String>(&members, "sort")
                .map(|sort| normalize_sort(&sort).to_owned())
                .unwrap_or_default(),
            require_parameters: member::<bool>(&members, "require_parameters").unwrap_or(false),
            requirements: Requirements::new(),
            prefix_to_node: HashMap::new(),
        }
    }

    /// Records the stored node map (node id -> prefix) the filters match custom prefixes with.
    pub fn map_node_prefixes(&mut self, by_id: HashMap<String, String>) {
        self.prefix_to_node = invert_node_prefixes(by_id);
    }

    pub fn nodes(&self) -> &HashMap<String, String> {
        &self.prefix_to_node
    }

    /// Whether any preference was set; an armed filter counts on its own.
    pub fn is_active(&self) -> bool {
        !self.order.is_empty()
            || !self.only.is_empty()
            || !self.ignore.is_empty()
            || self.allow_fallbacks.is_some()
            || self.max_price.as_ref().is_some_and(PriceCeiling::armed)
            || self.require_parameters
            || !self.sort.is_empty()
    }

    /// Deterministic bytes for the cache keys; empty for an inert steer so a steer-less request
    /// keeps its historical key.
    pub fn canonical(&self) -> Vec<u8> {
        if !self.is_active() {
            return Vec::new();
        }
        serde_json::to_vec(self).unwrap_or_default()
    }

    /// Filters a candidate list and returns the survivors in decision order. Nothing surviving is
    /// an error, never a fall-through to the unfiltered set.
    pub fn filter_candidates(
        &self,
        candidates: &[String],
        prefix_to_node: &HashMap<String, String>,
    ) -> Result<Vec<String>, String> {
        if !self.is_active() || candidates.is_empty() {
            return Ok(candidates.to_vec());
        }
        let only = provider_id_set(&self.only);
        let ignore = provider_id_set(&self.ignore);
        let order_set = provider_id_set(&self.order);
        let order = provider_id_list(&self.order);
        let hard_order = self.allow_fallbacks == Some(false) && !order.is_empty();
        let mut kept: Vec<String> = candidates
            .iter()
            .filter(|entry| {
                if !only.is_empty() && !entry_matches_any(&only, entry, prefix_to_node) {
                    return false;
                }
                if entry_matches_any(&ignore, entry, prefix_to_node) {
                    return false;
                }
                !hard_order || entry_matches_any(&order_set, entry, prefix_to_node)
            })
            .cloned()
            .collect();
        if let Some(ceiling) = self.max_price.as_ref().filter(|c| c.armed()) {
            kept.retain(|entry| {
                let (_, model) = split_provider_model(entry);
                ceiling.permits(&entry_provider_id(entry, prefix_to_node), model)
            });
        }
        if self.require_parameters {
            let required = required_keys(&self.requirements);
            if !required.is_empty() {
                kept.retain(|entry| model_satisfies_hard(entry, &required, prefix_to_node));
            }
        }
        let kept = order_candidates(&kept, &order, prefix_to_node);
        if kept.is_empty() {
            return Err(format!(
                "no provider left to route to: the request's provider preferences ({}) exclude every candidate",
                self.summary()
            ));
        }
        Ok(kept)
    }

    /// Applies just the ordering half to an already filtered list; the client's steer outranks
    /// every strategy, so the combo loop reapplies it last.
    pub fn reorder(
        &self,
        candidates: &[String],
        prefix_to_node: &HashMap<String, String>,
        metrics: &SortMetrics,
    ) -> Vec<String> {
        if !self.is_active() || candidates.len() < 2 {
            return candidates.to_vec();
        }
        let ordered = order_candidates(candidates, &provider_id_list(&self.order), prefix_to_node);
        if self.sort.is_empty() {
            return ordered;
        }
        sort_tail_by_metric(&ordered, &self.order, prefix_to_node, &self.sort, metrics)
    }

    /// Filter plus ordering over a combo's members with the node map the pipeline recorded.
    pub fn filter_combo(
        &self,
        members: &mut Vec<String>,
        metrics: &SortMetrics,
    ) -> Result<(), String> {
        let kept = self.filter_candidates(members, &self.prefix_to_node)?;
        *members = self.reorder(&kept, &self.prefix_to_node, metrics);
        Ok(())
    }

    /// The error a single-model request carries when its one resolved provider is excluded, over
    /// its price ceiling or unable to serve a parameter it sent. Order alone never excludes it.
    pub fn allows_single(
        &self,
        provider: &str,
        model: &str,
        prefix_to_node: &HashMap<String, String>,
    ) -> Result<(), String> {
        if !self.is_active() {
            return Ok(());
        }
        let id = normalize_provider_token(provider);
        if !self.only.is_empty() && !spelling_matches(&self.only, &id, prefix_to_node) {
            return Err(format!(
                "provider {id:?} is not in the request's provider preferences (only {})",
                self.summary()
            ));
        }
        if spelling_matches(&self.ignore, &id, prefix_to_node) {
            return Err(format!(
                "provider {id:?} is excluded by the request's provider preferences ({})",
                self.summary()
            ));
        }
        if self.allow_fallbacks == Some(false)
            && !self.order.is_empty()
            && !spelling_matches(&self.order, &id, prefix_to_node)
        {
            return Err(format!(
                "provider {id:?} is outside the request's provider order with fallbacks disabled ({})",
                self.summary()
            ));
        }
        if let Some(ceiling) = self.max_price.as_ref().filter(|c| c.armed())
            && !ceiling.permits(&id, model)
        {
            return Err(format!(
                "provider {id:?} (model {model:?}) is over the request's price ceiling ({})",
                ceiling.summary()
            ));
        }
        let keys = required_keys(&self.requirements);
        if !keys.is_empty() && !model_satisfies_hard(&format!("{id}/{model}"), &keys, prefix_to_node)
        {
            return Err(format!(
                "provider {id:?} (model {model:?}) does not support every parameter the request carries ({})",
                keys.join(",")
            ));
        }
        Ok(())
    }

    /// The active preferences for an error message.
    fn summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.only.is_empty() {
            parts.push(format!("only={}", self.only.join(",")));
        }
        if !self.ignore.is_empty() {
            parts.push(format!("ignore={}", self.ignore.join(",")));
        }
        if !self.order.is_empty() {
            parts.push(format!("order={}", self.order.join(",")));
        }
        if self.allow_fallbacks == Some(false) {
            parts.push("allow_fallbacks=false".into());
        }
        if let Some(ceiling) = self.max_price.as_ref().filter(|c| c.armed()) {
            parts.push(ceiling.summary());
        }
        if self.require_parameters {
            parts.push("require_parameters".into());
        }
        parts.join(" ")
    }
}

/// Go `resolveModelWithPrefs`: resolves the model, then filters and reorders a combo's members
/// by the caller's steer or rejects a single model whose provider is excluded.
pub fn resolve_model_with_prefs(
    state: &ChatState,
    model: &str,
    preferences: &ProviderPreferences,
) -> busbar_core::Result<ModelTarget> {
    resolve_model_with_prefs_inner(state, model, preferences, None)
}

pub(crate) fn resolve_model_with_prefs_for_request(
    state: &ChatState,
    model: &str,
    preferences: &ProviderPreferences,
    memo: &busbar_db::repo::RequestMemo,
) -> busbar_core::Result<ModelTarget> {
    resolve_model_with_prefs_inner(state, model, preferences, Some(memo))
}

fn resolve_model_with_prefs_inner(
    state: &ChatState,
    model: &str,
    preferences: &ProviderPreferences,
    memo: Option<&busbar_db::repo::RequestMemo>,
) -> busbar_core::Result<ModelTarget> {
    let mut target = match memo {
        Some(memo) => crate::resolution::resolve_model_for_request(state, model, memo)?,
        None => crate::resolution::resolve_model(state, model)?,
    };
    if !preferences.is_active() {
        return Ok(target);
    }
    let by_id = state.repo.get_provider_node_prefix_map().map_err(|error| {
        Error::bad_request(format!(
            "provider preferences cannot be enforced: {error}"
        ))
    })?;
    let nodes = invert_node_prefixes(by_id);
    if target.combo_models.is_empty() {
        preferences
            .allows_single(&target.provider, &target.model, &nodes)
            .map_err(Error::bad_request)?;
        return Ok(target);
    }
    let kept = preferences
        .filter_candidates(&target.combo_models, &nodes)
        .map_err(Error::bad_request)?;
    // The primary describes what the client sees first, so it follows the first surviving member.
    let first = match memo {
        Some(memo) => crate::resolution::resolve_model_for_request(state, &kept[0], memo),
        None => crate::resolution::resolve_model(state, &kept[0]),
    };
    match first {
        Ok(first) => {
            target.provider = first.provider;
            target.model = first.model;
            target.connection_id = first.connection_id;
        }
        Err(_) => {
            let (provider, model) = split_provider_model(&kept[0]);
            target.provider = provider.to_owned();
            target.model = model.to_owned();
            target.connection_id.clear();
        }
    }
    target.combo_models = kept;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::ProviderPreferences;
    use serde_json::{Value, json};
    use std::collections::HashMap;

    #[test]
    fn canonical_steer_is_stable_and_excludes_runtime_prefix_map() {
        let mut body = json!({"provider":{"ignore":["deepseek"],"sort":"price"}});
        let mut preferences = ProviderPreferences::take(&mut body);
        let canonical = preferences.canonical();
        let encoded: Value = serde_json::from_slice(&canonical).expect("canonical JSON");
        assert_eq!(encoded["ignore"], json!(["deepseek"]));
        assert_eq!(encoded["sort"], "price");
        let mut alternate = json!({"provider":{"ignore":["groq"],"sort":"price"}});
        assert_ne!(preferences.canonical(), ProviderPreferences::take(&mut alternate).canonical());

        preferences.map_node_prefixes(HashMap::from([("node-nara".into(), "nara".into())]));
        assert_eq!(preferences.canonical(), canonical);
        assert!(ProviderPreferences::default().canonical().is_empty());
    }
}
