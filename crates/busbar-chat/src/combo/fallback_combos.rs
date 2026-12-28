use crate::attempt::ModelAttempt;
use crate::combo::dispatch::ComboRequest;
use crate::combo::strategy::ComboState;
use futures::future::BoxFuture;
use busbar_core::{Error, Result};
use busbar_db::{repo::Repo, settings::ComboStrategy};
use std::collections::HashSet;

pub fn configured_fallbacks(repo: &Repo, name: &str) -> Vec<String> {
    busbar_db::settings::get_settings(repo.db())
        .ok()
        .and_then(|settings| {
            settings
                .combo_strategies
                .get(name)
                .map(|strategy| strategy.fallback_combos.clone())
        })
        .unwrap_or_default()
}

/// The member names of a stored combo, as the dispatcher reads them; unreadable means none.
pub fn member_names(stored: &str) -> Vec<String> {
    Repo::parse_combo_models(stored)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|value| {
            value.as_str().map(str::to_owned).or_else(|| {
                value
                    .get("model")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
        })
        .collect()
}

/// Every combo `name` can fail over to, directly or through another fallback.
pub fn reachable_fallbacks(settings: &busbar_db::settings::SettingsData, name: &str) -> Vec<String> {
    let mut seen = vec![name.to_owned()];
    let mut next = 0;
    while let Some(current) = seen.get(next) {
        if let Some(strategy) = settings.combo_strategies.get(current) {
            for fallback in &strategy.fallback_combos {
                if !seen.contains(fallback) {
                    seen.push(fallback.clone());
                }
            }
        }
        next += 1;
    }
    seen.remove(0);
    seen
}

pub async fn fallback_chain(
    attempt: &dyn ModelAttempt,
    state: &ComboState,
    repo: &Repo,
    request: ComboRequest,
) -> Result<crate::combo::dispatch::ComboResponse> {
    let mut visited = HashSet::new();
    fallback_recursive(attempt, state, repo, request, &mut visited).await
}

fn fallback_recursive<'a>(
    attempt: &'a dyn ModelAttempt,
    state: &'a ComboState,
    repo: &'a Repo,
    request: ComboRequest,
    visited: &'a mut HashSet<String>,
) -> BoxFuture<'a, Result<crate::combo::dispatch::ComboResponse>> {
    Box::pin(async move {
        if !visited.insert(request.name.clone()) {
            return Err(Error::BadRequest("cyclic fallback combo".into()));
        }
        let error =
            match crate::combo::dispatch::fallback(attempt, state, repo, request.clone()).await {
                Ok(mut served) => {
                    // The route headers name the combo that answered, not the one asked for.
                    if let Some(name) = served.response.headers.get_mut("x-busbar-combo")
                        && let Ok(own) = http::HeaderValue::from_str(&request.name)
                    {
                        *name = own;
                    }
                    return Ok(served);
                }
                Err(error) => error,
            };
        let Error::Upstream { status, .. } = &error else {
            return Err(error);
        };
        if (400..500).contains(status) && *status != 429 {
            return Err(error);
        }
        for fallback_name in configured_fallbacks(repo, &request.name) {
            if visited.contains(&fallback_name) || request.refused_fallbacks.contains(&fallback_name) {
                continue;
            }
            let Some(combo) = repo.get_combo_by_name(&fallback_name)? else {
                continue;
            };
            let models = member_names(&combo.models);
            if models.is_empty() {
                continue;
            }
            let strategy = busbar_db::settings::get_settings(repo.db())
                .ok()
                .and_then(|settings| settings.combo_strategies.get(&fallback_name).cloned())
                .unwrap_or_else(|| ComboStrategy {
                    strategy: combo
                        .extra
                        .get("strategy")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .into(),
                    ..ComboStrategy::default()
                });
            let next = ComboRequest {
                smart_router: if request.refused_routers.contains(&fallback_name) {
                    None
                } else {
                    request.smart_router.clone()
                },
                name: fallback_name,
                members: models,
                strategy,
                ..request.clone()
            };
            match fallback_recursive(attempt, state, repo, next, visited).await {
                Ok(response) => return Ok(response),
                Err(next_error) => {
                    if matches!(next_error, Error::BadRequest(_)) {
                        return Err(next_error);
                    }
                }
            }
        }
        Err(error)
    })
}
