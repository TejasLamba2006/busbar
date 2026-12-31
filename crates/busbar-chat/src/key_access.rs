//! Busbar's model access list on an API key (`accessRestricted`, `accessAllow`).
//!
//! A restricted key may call only the combos and models its list names. Matching is exact and
//! case-insensitive, on RESOLVED identities, so no spelling can route somewhere the list does not
//! name:
//!
//! - a request that routes as a combo is allowed iff that combo's own name is listed, and the
//!   combo then grants its members; a member called directly needs an entry of its own;
//! - a request that routes to a model is allowed iff its resolved `provider/model` equals the
//!   resolved `provider/model` of a listed entry (`provider/*`, `provider/search`,
//!   `provider/fetch` and a bare provider name grant the whole provider);
//! - search and fetch name a provider, not a model, and are allowed by a listed provider.
//!
//! The entries are NOT native `api_key_model_access` patterns: no globs, no deny entries, and an
//! empty list allows nothing. Port of Busbar's `src/sse/services/keyAccess.js`.

use std::collections::HashSet;

use busbar_db::repo::{ApiKey, RequestMemo};

use crate::ChatState;
use crate::access_policy::{AccessError, PolicyUnavailable};

/// Where a request string goes.
pub enum Route {
    /// The combo whose own name is `0`.
    Combo(String),
    Model {
        provider: String,
        model: String,
    },
    /// Nothing: unresolvable, or a combo without members.
    Nowhere,
}

/// What the access check needs to know about routing; [`StateRouting`] reads it from the
/// database and the resolver every dispatch uses, so the gate and the dispatch agree.
pub trait Routing {
    /// Every combo name, lowercased.
    fn combo_names(&self) -> Result<HashSet<String>, PolicyUnavailable>;
    /// Whether `name` is, spelled exactly so, a combo (the only way a request routes as one).
    fn combo_exists(&self, name: &str) -> Result<bool, PolicyUnavailable>;
    /// The provider id a provider alias stands for.
    fn provider_id(&self, name: &str) -> String;
    fn route(&self, requested: &str) -> Route;
}

pub struct StateRouting<'a> {
    state: &'a ChatState,
    memo: &'a RequestMemo,
}

impl Routing for StateRouting<'_> {
    fn combo_names(&self) -> Result<HashSet<String>, PolicyUnavailable> {
        let combos = self.state.repo.get_combos().map_err(|_| PolicyUnavailable)?;
        Ok(combos
            .into_iter()
            .map(|combo| combo.name.to_lowercase())
            .collect())
    }

    fn combo_exists(&self, name: &str) -> Result<bool, PolicyUnavailable> {
        self.state
            .repo
            .get_combo_by_name(name)
            .map(|combo| combo.is_some())
            .map_err(|_| PolicyUnavailable)
    }

    fn provider_id(&self, name: &str) -> String {
        busbar_providers::models::resolve_provider_alias(name).to_owned()
    }

    fn route(&self, requested: &str) -> Route {
        match crate::resolution::resolve_model_for_request(self.state, requested, self.memo) {
            Ok(target) if !target.combo_name.is_empty() => Route::Combo(target.combo_name),
            Ok(target) if !target.provider.is_empty() => Route::Model {
                provider: target.provider,
                model: target.model,
            },
            _ => Route::Nowhere,
        }
    }
}

fn canonical(provider: &str, model: &str) -> String {
    format!("{provider}/{model}").to_lowercase()
}

/// A key's allow list, resolved once into the identities it grants.
#[derive(Default)]
struct AllowSets {
    combos: HashSet<String>,
    models: HashSet<String>,
    /// Models whose own id contains a `/` (`vendor/model` on a provider that publishes it so).
    suffix_models: HashSet<String>,
    providers: HashSet<String>,
    wildcard_providers: HashSet<String>,
}

impl AllowSets {
    fn build(allow: &[String], routing: &impl Routing) -> Result<Self, PolicyUnavailable> {
        let combo_names = routing.combo_names()?;
        let mut sets = Self::default();
        for entry in allow {
            let key = entry.to_lowercase();
            if combo_names.contains(&key) {
                sets.combos.insert(key);
                continue;
            }
            let target = match routing.route(entry) {
                Route::Model { provider, model } => Some((provider, model)),
                Route::Combo(_) | Route::Nowhere => None,
            };
            if !entry.contains('/') {
                sets.providers
                    .insert(routing.provider_id(entry).to_lowercase());
                if let Some((provider, model)) = target.filter(|(_, model)| !model.is_empty()) {
                    sets.models.insert(canonical(&provider, &model));
                }
                continue;
            }
            let Some((provider, model)) = target else {
                continue;
            };
            if model == "*" {
                sets.wildcard_providers.insert(provider.to_lowercase());
                sets.providers.insert(provider.to_lowercase());
                continue;
            }
            if model == "search" || model == "fetch" {
                sets.providers.insert(provider.to_lowercase());
            }
            if !model.is_empty() {
                sets.models.insert(canonical(&provider, &model));
                if model.contains('/') {
                    sets.suffix_models.insert(model.to_lowercase());
                }
            }
        }
        Ok(sets)
    }

    fn grants_provider(&self, provider: &str) -> bool {
        let provider = provider.to_lowercase();
        self.wildcard_providers.contains(&provider) || self.providers.contains(&provider)
    }

    fn grants_model(&self, provider: &str, model: &str) -> bool {
        if provider.is_empty() || model.is_empty() {
            return false;
        }
        if self.grants_provider(provider) {
            return true;
        }
        let full = canonical(provider, model);
        if self.models.contains(&full) || self.suffix_models.contains(&full) {
            return true;
        }
        // A TTS request names `provider/tts-model/voice`; the list holds `provider/tts-model`.
        model
            .split_once('/')
            .is_some_and(|(base, _)| self.models.contains(&canonical(provider, base)))
    }
}

/// A restricted key's allow list, ready to judge requests.
pub struct Access<R: Routing> {
    routing: R,
    sets: AllowSets,
}

impl<'a> Access<StateRouting<'a>> {
    /// The access check for `key`; `None` when its models are unrestricted.
    pub fn open(
        state: &'a ChatState,
        memo: &'a RequestMemo,
        key: &ApiKey,
    ) -> Result<Option<Self>, PolicyUnavailable> {
        let Some(allow) = key.model_access() else {
            return Ok(None);
        };
        Self::with_routing(&allow, StateRouting { state, memo }).map(Some)
    }

    /// [`Self::open`] for a caller that holds only the key's id. A key that cannot be read may
    /// call nothing.
    pub fn open_by_id(
        state: &'a ChatState,
        memo: &'a RequestMemo,
        key_id: &str,
    ) -> Result<Option<Self>, PolicyUnavailable> {
        match state.repo.get_api_key_by_id(key_id) {
            Ok(Some(key)) => Self::open(state, memo, &key),
            Ok(None) => Self::with_routing(&[], StateRouting { state, memo }).map(Some),
            Err(_) => Err(PolicyUnavailable),
        }
    }
}

impl<R: Routing> Access<R> {
    pub fn with_routing(allow: &[String], routing: R) -> Result<Self, PolicyUnavailable> {
        let sets = AllowSets::build(allow, &routing)?;
        Ok(Self { routing, sets })
    }

    /// A `model` that may name a combo or a model (chat, images, speech and the rest).
    pub fn allows_requested(&self, requested: &str) -> Result<bool, PolicyUnavailable> {
        if requested.is_empty() {
            return Ok(false);
        }
        match self.routing.route(requested) {
            Route::Combo(name) => Ok(self.sets.combos.contains(&name.to_lowercase())),
            Route::Model { provider, model } => Ok(self.sets.grants_model(&provider, &model)),
            // Only an empty combo routes nowhere and is still a combo: exact spelling, listed.
            Route::Nowhere => Ok(self.sets.combos.contains(&requested.to_lowercase())
                && self.routing.combo_exists(requested)?),
        }
    }

    /// An endpoint that resolved the provider and model itself (Gemini native). Nothing resolved
    /// is not allowed.
    pub fn allows_resolved(&self, provider: &str, model: &str) -> bool {
        self.sets.grants_model(provider, model)
    }

    /// Whether the list grants the provider or any model on it, for a call that names no model.
    pub fn allows_any_model_of(&self, provider: &str) -> bool {
        let provider = provider.to_lowercase();
        self.sets.grants_provider(&provider)
            || self.sets.models.iter().any(|model| model.split_once('/').is_some_and(|(name, _)| name == provider))
    }

    /// Search and fetch: the provider is the model, so a listed provider or a listed combo
    /// allows it.
    pub fn allows_provider(&self, requested: &str) -> Result<bool, PolicyUnavailable> {
        if requested.is_empty() {
            return Ok(false);
        }
        let route = self.routing.route(requested);
        if let Route::Combo(name) = &route {
            return Ok(self.sets.combos.contains(&name.to_lowercase()));
        }
        let named = match &route {
            Route::Model { provider, .. } if requested.contains('/') => provider.clone(),
            _ => requested.to_owned(),
        };
        // A bare name the resolver sends elsewhere (a search provider the operator has no
        // account for falls back to another) is judged on where it lands as well.
        let lands = match &route {
            Route::Model { provider, .. } => self.sets.grants_provider(&self.routing.provider_id(provider)),
            _ => true,
        };
        Ok(lands
            && self
                .sets
                .grants_provider(&self.routing.provider_id(&named)))
    }

    /// One entry of a model list. `combo` marks an entry published as a combo, `provider_kind`
    /// one whose model is the provider itself (`webSearch`, `webFetch`).
    pub fn allows_listed(
        &self,
        id: &str,
        combo: bool,
        provider_kind: bool,
    ) -> Result<bool, PolicyUnavailable> {
        if id.is_empty() {
            return Ok(false);
        }
        if combo {
            return Ok(self.sets.combos.contains(&id.to_lowercase()));
        }
        // A provider-as-model entry may be just the provider (`/v1/models/tts` lists those).
        if provider_kind && !id.contains('/') {
            return Ok(self.sets.grants_provider(&self.routing.provider_id(id)));
        }
        let Route::Model { provider, model } = self.routing.route(id) else {
            return Ok(false);
        };
        if provider_kind {
            return Ok(self.sets.grants_provider(&provider)
                || self.sets.models.contains(&canonical(&provider, &model)));
        }
        Ok(self.sets.grants_model(&provider, &model))
    }

    /// A model the gateway adds on its own (capacity adapter): usable like any requested one.
    pub fn allows_entry(&self, entry: &str) -> bool {
        self.allows_requested(entry).unwrap_or(false)
    }
}

/// The dispatch gate for a model or combo the client named: refused when the key's list does
/// not grant it. `key` is the authenticated key; an unrestricted key passes.
pub fn check_requested(
    state: &ChatState,
    memo: &RequestMemo,
    key: &ApiKey,
    requested: &str,
) -> Result<(), AccessError> {
    let Some(access) = Access::open(state, memo, key).map_err(AccessError::Unavailable)? else {
        return Ok(());
    };
    match access.allows_requested(requested) {
        Ok(true) => Ok(()),
        Ok(false) => Err(denied(requested)),
        Err(unavailable) => Err(AccessError::Unavailable(unavailable)),
    }
}

pub fn denied(requested: &str) -> AccessError {
    AccessError::NotAllowed(crate::lanes::access::ModelNotAllowed {
        model: requested.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Busbar's `tests/unit/key-access.test.js` fixture: combos `Main` and `other`, aliases
    /// `fast` and `bee`, a custom node `mock`.
    struct Fixture;

    impl Routing for Fixture {
        fn combo_names(&self) -> Result<HashSet<String>, PolicyUnavailable> {
            Ok(["main".to_owned(), "other".to_owned()].into())
        }
        fn combo_exists(&self, name: &str) -> Result<bool, PolicyUnavailable> {
            Ok(matches!(name, "Main" | "other"))
        }
        fn provider_id(&self, name: &str) -> String {
            let ids: HashMap<&str, &str> = [("cx", "codex"), ("el", "elevenlabs")].into();
            ids.get(name).unwrap_or(&name).to_string()
        }
        fn route(&self, requested: &str) -> Route {
            let model = |provider: &str, model: &str| Route::Model {
                provider: provider.into(),
                model: model.into(),
            };
            match requested {
                "Main" | "other" => return Route::Combo(requested.into()),
                "fast" => return model("openai", "model-a"),
                "bee" => return model("openai", "model-b"),
                // A search provider the operator has an account for resolves to itself.
                _ if matches!(requested.to_lowercase().as_str(), "tavily" | "exa") => {
                    return model(&requested.to_lowercase(), "search");
                }
                _ => {}
            }
            match requested.split_once('/') {
                Some(("mock" | "openai-compatible-chat-n1", rest)) => {
                    model("openai-compatible-chat-n1", rest)
                }
                Some((prefix, rest)) => model(&self.provider_id(prefix), rest),
                None => model("openai", requested),
            }
        }
    }

    fn access(allow: &[&str]) -> Access<Fixture> {
        let allow: Vec<String> = allow.iter().map(|entry| (*entry).to_owned()).collect();
        Access::with_routing(&allow, Fixture).unwrap()
    }

    fn allowed(access: &Access<Fixture>, requested: &str) -> bool {
        access.allows_requested(requested).unwrap()
    }

    #[test]
    fn a_listed_model_is_allowed_exactly_not_by_prefix() {
        let key = access(&["openai/MODEL-B"]);
        assert!(allowed(&key, "openai/model-b"));
        assert!(allowed(&key, "openai/Model-B"));
        assert!(allowed(&key, "OpenAI/model-b"));
        assert!(!allowed(&key, "openai/model-a"));
        assert!(!allowed(&key, "openai/model-b-plus"));
        assert!(!allowed(&key, "Main"), "a combo with the model is not the model");
    }

    #[test]
    fn a_combo_is_allowed_by_its_own_name_and_does_not_grant_its_members_by_name() {
        let key = access(&["main"]);
        assert!(allowed(&key, "Main"));
        assert!(!allowed(&key, "other"));
        for member in ["openai/model-a", "openai/model-b", "fast"] {
            assert!(!allowed(&key, member), "{member}");
        }
    }

    #[test]
    fn a_case_variant_that_does_not_route_to_the_combo_is_refused() {
        let key = access(&["main"]);
        assert!(!allowed(&key, "MAIN"));
        assert!(!allowed(&key, "main"));
    }

    #[test]
    fn aliases_and_provider_aliases_resolve_before_matching() {
        let key = access(&["openai/model-b"]);
        assert!(!allowed(&key, "fast"), "alias of a forbidden model");
        assert!(allowed(&key, "bee"), "alias of the listed model");
        let key = access(&["cx/gpt-5"]);
        assert!(allowed(&key, "cx/gpt-5"));
        assert!(allowed(&key, "codex/gpt-5"));
        assert!(!allowed(&key, "cx/gpt-5-mini"));
        assert!(!allowed(&key, "openai/gpt-5"));
        let key = access(&["mock/glm-4"]);
        assert!(allowed(&key, "mock/glm-4"));
        assert!(allowed(&key, "openai-compatible-chat-n1/glm-4"));
        assert!(!allowed(&key, "mock/glm-5"));
    }

    #[test]
    fn a_restricted_key_with_an_empty_list_may_call_nothing() {
        let key = access(&[]);
        for requested in ["Main", "other", "openai/model-a", "fast", "cx/gpt-5", ""] {
            assert!(!allowed(&key, requested), "{requested:?}");
        }
        assert!(!key.allows_provider("tavily").unwrap());
        assert!(!key.allows_resolved("openai", "model-a"));
    }

    #[test]
    fn search_and_fetch_are_allowed_by_a_listed_provider_or_combo() {
        let key = access(&["tavily", "Main"]);
        assert!(key.allows_provider("tavily").unwrap());
        assert!(key.allows_provider("TAVILY").unwrap());
        assert!(key.allows_provider("tavily/search").unwrap());
        assert!(!key.allows_provider("exa").unwrap());
        assert!(key.allows_provider("Main").unwrap());
        assert!(!key.allows_provider("other").unwrap());
        // A bare name with no account of its own lands on another provider (`openai` here),
        // which the list does not grant.
        assert!(!access(&["nosuch"]).allows_provider("nosuch").unwrap());
    }

    #[test]
    fn provider_wildcards_and_tts_voices() {
        let key = access(&["el/*", "fish/s2-pro", "tavily/search"]);
        assert!(key.allows_resolved("elevenlabs", "scribe_v2"));
        assert!(allowed(&key, "el/eleven_flash_v2_5/rachel"));
        assert!(allowed(&key, "fish/s2-pro"));
        assert!(allowed(&key, "fish/s2-pro/voice-123"));
        assert!(!allowed(&key, "fish/s1"));
        assert!(key.allows_provider("tavily").unwrap());
    }

    #[test]
    fn model_lists_keep_only_what_the_key_may_call() {
        let list = [
            ("Main", true, false),
            ("other", true, false),
            ("openai/model-a", false, false),
            ("openai/model-b", false, false),
            ("cx/gpt-5", false, false),
            ("mock/glm-4", false, false),
            ("tavily/search", false, true),
            ("exa/search", false, true),
        ];
        let ids = |allow: &[&str]| {
            let key = access(allow);
            list.iter()
                .filter(|(id, combo, kind)| key.allows_listed(id, *combo, *kind).unwrap())
                .map(|(id, ..)| *id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&["main"]), ["Main"]);
        assert_eq!(ids(&["openai/model-b"]), ["openai/model-b"]);
        assert_eq!(ids(&["cx/gpt-5"]), ["cx/gpt-5"]);
        assert_eq!(ids(&["mock/glm-4"]), ["mock/glm-4"]);
        assert_eq!(ids(&["tavily", "Main"]), ["Main", "tavily/search"]);
        assert_eq!(ids(&["openai/*"]), ["openai/model-a", "openai/model-b"]);
        assert!(ids(&[]).is_empty());
    }

    #[test]
    fn capacity_adapter_entries_are_judged_like_requests() {
        let key = access(&["main"]);
        assert!(!key.allows_entry("oc/vision"));
        assert!(!key.allows_entry("openai/model-a"));
        assert!(access(&["openai/model-b"]).allows_entry("openai/model-b"));
    }
}
