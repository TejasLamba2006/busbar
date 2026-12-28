//! The `free` and `promo` combos the server keeps up to date from the connected providers.
//!
//! What was last written to each is remembered in kv scope `defaultCombos`, which Node ignores.
//! A combo that no longer matches that is the user's and is never written again; a marker whose
//! combo is gone means the user deleted it, so it stays gone.

use std::{collections::BTreeSet, sync::Mutex};

use busbar_db::repo::Combo;
use busbar_providers::registry::{Category, Tier};
use serde::{Deserialize, Serialize};

use crate::ApiState;

const SCOPE: &str = "defaultCombos";
const DEFAULTS: [(&str, &str, Tier); 2] = [
    ("free", "default-free", Tier::Free),
    ("promo", "default-promo", Tier::Promo),
];
/// Two requests must not both create or both judge the same combo.
static REFRESH: Mutex<()> = Mutex::new(());

#[derive(Default, Serialize, Deserialize)]
struct Marker {
    models: String,
    /// The user edited it: theirs from then on.
    #[serde(default)]
    user: bool,
}

pub(crate) fn refresh_best_effort(state: &ApiState) {
    let today = chrono::Utc::now().date_naive();
    let tier = |provider: &str| {
        busbar_providers::registry::get_metadata(provider)
            .map_or(Tier::Standard, |meta| meta.tier(today))
    };
    if let Err(error) = refresh(state, tier) {
        tracing::warn!(%error, "default combos not refreshed");
    }
}

/// The list item's `origin`: the default's id while the server still owns it.
pub(super) fn origin(state: &ApiState, combo: &Combo) -> Option<&'static str> {
    let (name, id, _) = DEFAULTS.into_iter().find(|(_, id, _)| *id == combo.id)?;
    marker(state, name).ok().flatten().filter(|marker| !marker.user).map(|_| id)
}

fn marker(state: &ApiState, name: &str) -> Result<Option<Marker>, busbar_db::Error> {
    let raw = state.repo.get_kv(SCOPE, name)?;
    Ok(serde_json::from_str(&raw).ok())
}

fn set_marker(state: &ApiState, name: &str, marker: &Marker) -> Result<(), busbar_db::Error> {
    state.repo.set_kv(SCOPE, name, &serde_json::to_string(marker)?)
}

fn untouched(state: &ApiState, combo: &Combo, name: &str, marker: &Marker) -> Result<bool, busbar_db::Error> {
    Ok(combo.name == name
        && combo.models == marker.models
        && combo.kind.is_none()
        && combo.custom_prompt.is_empty()
        && combo.match_rules.is_empty()
        && state.repo.combo_fallback_status_codes_by_name(name)?.is_empty()
        && !busbar_db::settings::get_settings(&state.db)?.combo_strategies.contains_key(name))
}

/// The defaults the server still owns; call before editing combos on the server's own behalf.
pub(super) fn untouched_defaults(state: &ApiState) -> Vec<(&'static str, &'static str)> {
    DEFAULTS
        .into_iter()
        .filter(|(name, id, _)| {
            let owned = || -> Result<bool, busbar_db::Error> {
                let (Some(marker), Some(combo)) = (marker(state, name)?, state.repo.get_combo_by_id(id)?)
                else {
                    return Ok(false);
                };
                Ok(!marker.user && untouched(state, &combo, name, &marker)?)
            };
            owned().unwrap_or(false)
        })
        .map(|(name, id, _)| (name, id))
        .collect()
}

/// Records the server's own edit of `owned` defaults as what was last written.
pub(super) fn rebaseline(state: &ApiState, owned: &[(&str, &str)]) {
    for (name, id) in owned {
        let written = state.repo.get_combo_by_id(id).and_then(|combo| match combo {
            Some(combo) => set_marker(state, name, &Marker { models: combo.models, user: false }),
            None => Ok(()),
        });
        if let Err(error) = written {
            tracing::warn!(%error, combo = name, "default combo marker not saved");
        }
    }
}

/// Chat models of the connected providers in `wanted`, by provider id then catalog order. A free
/// provider may also sell paid models, so `free` takes only models known to be free unless the
/// whole provider is.
fn members(
    state: &ApiState,
    providers: &BTreeSet<String>,
    wanted: Tier,
    tier: &impl Fn(&str) -> Tier,
) -> Result<Vec<String>, busbar_db::Error> {
    let disabled = super::combos_extra::disabled_models(state)?;
    let mut out = Vec::new();
    for provider in providers.iter().filter(|provider| tier(provider) == wanted) {
        let alias = busbar_providers::registry::provider_alias(provider);
        let off = disabled.get(alias);
        let models = busbar_providers::models::provider_models_for(provider).unwrap_or_default();
        let all_free = wanted != Tier::Free
            || busbar_providers::registry::get_metadata(provider)
                .is_some_and(|meta| meta.category == Category::Free);
        out.extend(
            models
                .iter()
                .filter(|id| {
                    (all_free
                        || busbar_providers::models::is_free_tier_model(id)
                        || busbar_providers::models::is_catalog_free_model(provider, id))
                        && busbar_providers::models::provider_model_kind(provider, id).is_none()
                        && !id.to_ascii_lowercase().contains("embedding")
                        && !off.is_some_and(|set| set.contains(id.as_str()))
                })
                .map(|id| format!("{alias}/{id}")),
        );
    }
    Ok(out)
}

fn refresh(state: &ApiState, tier: impl Fn(&str) -> Tier) -> Result<(), busbar_db::Error> {
    let _guard = REFRESH.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let providers: BTreeSet<String> = state
        .repo
        .provider_active_status()?
        .into_iter()
        .filter_map(|(provider, active)| active.then_some(provider))
        .collect();
    for (name, id, wanted) in DEFAULTS {
        let marker = marker(state, name)?;
        if marker.as_ref().is_some_and(|marker| marker.user) {
            continue;
        }
        let models = members(state, &providers, wanted, &tier)?;
        let encoded = serde_json::to_string(&models)?;
        let Some(marker) = marker else {
            // A combo, alias or variant of the user's by this name wins.
            if models.is_empty()
                || state.repo.get_combo_by_name(name)?.is_some()
                || !state.repo.get_model_alias(name)?.is_empty()
                || state.repo.get_variant(name)?.is_some()
            {
                continue;
            }
            state.repo.create_combo(id, name, None, &encoded, "", "fallback")?;
            set_marker(state, name, &Marker { models: encoded, user: false })?;
            continue;
        };
        let Some(combo) = state.repo.get_combo_by_id(id)? else {
            continue;
        };
        if !untouched(state, &combo, name, &marker)? {
            set_marker(state, name, &Marker { user: true, ..marker })?;
        } else if models.is_empty() {
            state.repo.delete_combo(id)?;
            state.repo.delete_kv(SCOPE, name)?;
        } else if combo.models != encoded {
            state.repo.save_combo(id, name, None, &encoded, "")?;
            set_marker(state, name, &Marker { models: encoded, user: false })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::test_support::{call, test_state};
    use serde_json::{Value, json};

    fn connect(state: &ApiState, id: &str, provider: &str) {
        state
            .repo
            .create_provider_connection(id, provider, "apikey", id, Some(1), &Default::default())
            .unwrap();
    }

    async fn combos(state: &ApiState) -> Vec<Value> {
        let (_, list) = call(state, "GET", "/api/combos", None).await;
        list.as_array().unwrap().clone()
    }

    fn named<'a>(list: &'a [Value], name: &str) -> Option<&'a Value> {
        list.iter().find(|combo| combo["name"] == name)
    }

    fn models_of(combo: &Value) -> Vec<String> {
        serde_json::from_str(combo["models"].as_str().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn the_free_combo_follows_the_connected_providers() {
        let (_file, state) = test_state();
        connect(&state, "paid", "openai");
        assert!(named(&combos(&state).await, "free").is_none());

        // A free plan alone says nothing about which models a key is not billed for.
        connect(&state, "g", "groq");
        assert!(named(&combos(&state).await, "free").is_none());

        connect(&state, "r", "routeway");
        let list = combos(&state).await;
        let free = named(&list, "free").unwrap();
        assert_eq!(free["origin"], "default-free");
        let first = models_of(free);
        let alias = busbar_providers::registry::provider_alias("routeway");
        assert!(!first.is_empty() && first.iter().all(|id| id.starts_with(&format!("{alias}/"))));
        assert_eq!(models_of(named(&combos(&state).await, "free").unwrap()), first);
        assert!(named(&list, "promo").is_none());

        connect(&state, "c", "cloudflare-ai");
        let grown = models_of(named(&combos(&state).await, "free").unwrap());
        assert!(grown.len() > first.len());
        let cloudflare = format!("{}/", busbar_providers::registry::provider_alias("cloudflare-ai"));
        assert!(
            grown
                .iter()
                .filter_map(|id| id.strip_prefix(&cloudflare))
                .all(|id| busbar_providers::models::is_catalog_free_model("cloudflare-ai", id))
        );

        // Removing the last qualifying connections removes the untouched default, and it returns.
        for id in ["r", "c"] {
            let (status, _) = call(&state, "DELETE", &format!("/api/connections/{id}"), None).await;
            assert_eq!(status, 200);
        }
        assert!(named(&combos(&state).await, "free").is_none());
        connect(&state, "r2", "routeway");
        assert_eq!(named(&combos(&state).await, "free").unwrap()["origin"], "default-free");
    }

    #[tokio::test]
    async fn an_edited_or_deleted_default_is_left_alone() {
        let (_file, state) = test_state();
        connect(&state, "r", "routeway");
        combos(&state).await;
        let body = json!({"models":["openai/gpt-4o"]}).to_string();
        let (status, _) = call(&state, "PUT", "/api/combos/default-free", Some(&body)).await;
        assert_eq!(status, 200);
        connect(&state, "c", "cloudflare-ai");
        let list = combos(&state).await;
        let free = named(&list, "free").unwrap();
        assert_eq!(free["origin"], Value::Null);
        assert_eq!(models_of(free), ["openai/gpt-4o"]);

        let (status, _) = call(&state, "DELETE", "/api/combos/default-free", None).await;
        assert_eq!(status, 200);
        assert!(named(&combos(&state).await, "free").is_none());

        let (_other, state) = test_state();
        connect(&state, "r", "routeway");
        combos(&state).await;
        call(&state, "DELETE", "/api/combos/default-free", None).await;
        assert!(named(&combos(&state).await, "free").is_none());
    }

    #[tokio::test]
    async fn a_connection_of_a_removed_provider_is_listed_and_deletable() {
        let (_file, state) = test_state();
        connect(&state, "u", "utim");
        let body = json!({"name":"mine","models":["ut/glm-5.3"]}).to_string();
        let (status, _) = call(&state, "POST", "/api/combos", Some(&body)).await;
        assert_eq!(status, 200);
        assert_eq!(combos(&state).await.len(), 1);
        let (status, list) = call(&state, "GET", "/api/connections", None).await;
        assert_eq!(status, 200);
        assert_eq!(list[0]["provider"], "utim");
        let (status, _) = call(&state, "DELETE", "/api/connections/u", None).await;
        assert_eq!(status, 200);
        assert_eq!(combos(&state).await.len(), 1);
    }

    #[tokio::test]
    async fn a_users_own_combo_named_free_wins() {
        let (_file, state) = test_state();
        let body = json!({"name":"free","models":["openai/gpt-4o"]}).to_string();
        let (status, _) = call(&state, "POST", "/api/combos", Some(&body)).await;
        assert_eq!(status, 200);
        connect(&state, "r", "routeway");
        let list = combos(&state).await;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["origin"], Value::Null);
        assert_eq!(models_of(&list[0]), ["openai/gpt-4o"]);
    }

    #[tokio::test]
    async fn the_promo_combo_lasts_as_long_as_the_tier() {
        let (_file, state) = test_state();
        connect(&state, "paid", "openai");
        let running = |provider: &str| {
            if provider == "openai" { Tier::Promo } else { Tier::Standard }
        };
        refresh(&state, running).unwrap();
        let promo = state.repo.get_combo_by_id("default-promo").unwrap().unwrap();
        assert_eq!(promo.name, "promo");
        assert!(promo.models.contains("openai/"));
        refresh(&state, |_| Tier::Standard).unwrap();
        assert!(state.repo.get_combo_by_id("default-promo").unwrap().is_none());
    }
}
