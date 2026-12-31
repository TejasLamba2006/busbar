use std::collections::HashSet;

use busbar_core::{Error, Result};
use serde_json::Value;

use crate::{ChatState, ModelTarget};

/// Go `wireModelForNode`: a custom node publishes its models as `<prefix>/<id>`, but the gateway
/// behind it only knows `<id>`. Only an exact `<prefix>/` is removed.
pub fn wire_model_for_node<'a>(
    provider: &str,
    node: Option<&crate::attempt::NodeRoute>,
    model: &'a str,
) -> std::borrow::Cow<'a, str> {
    if crate::lanes::compat::is_compatible_node_provider(provider)
        && let Some(node) = node.filter(|node| !node.prefix.is_empty())
        && let Some(rest) = model
            .strip_prefix(node.prefix.as_str())
            .and_then(|rest| rest.strip_prefix('/'))
    {
        return std::borrow::Cow::Owned(rest.to_owned());
    }
    std::borrow::Cow::Borrowed(model)
}

/// The provider as a caller may see it: a custom node by the prefix its models are published under,
/// not by its storage id.
pub fn public_provider_name<'a>(repo: &busbar_db::repo::Repo, provider: &'a str) -> std::borrow::Cow<'a, str> {
    if busbar_providers::registry::get(provider).is_none()
        && let Ok(Some(node)) = repo.get_provider_node_by_id(provider)
    {
        let prefix = busbar_db::repo::ProviderNodeData::from_json(&node.data.to_string()).prefix;
        if !prefix.is_empty() {
            return prefix.into();
        }
    }
    provider.into()
}

pub fn resolve_model(state: &ChatState, model: &str) -> Result<ModelTarget> {
    resolve_model_inner(state, model, &mut HashSet::new(), None)
}

#[derive(Default)]
struct RequestResolutions {
    by_model: parking_lot::Mutex<std::collections::HashMap<String, RequestResolution>>,
    /// The provider nodes with their parsed data, read once for the whole request.
    provider_nodes: parking_lot::Mutex<Option<Vec<ProviderNodeEntry>>>,
}

type ProviderNodeEntry = (busbar_db::repo::ProviderNode, busbar_db::repo::ProviderNodeData);

enum RequestResolution {
    Target(ModelTarget),
    Error(busbar_core::Error),
}

pub fn resolve_model_for_request(
    state: &ChatState,
    model: &str,
    memo: &busbar_db::repo::RequestMemo,
) -> Result<ModelTarget> {
    let resolutions = memo.extension::<RequestResolutions>();
    if let Some(cached) = resolutions.by_model.lock().get(model) {
        return match cached {
            RequestResolution::Target(target) => Ok(target.clone()),
            RequestResolution::Error(error) => Err(error.replicate()),
        };
    }
    let result = resolve_model_inner(state, model, &mut HashSet::new(), Some(memo));
    resolutions.by_model.lock().insert(
        model.to_owned(),
        match &result {
            Ok(target) => RequestResolution::Target(target.clone()),
            Err(error) => RequestResolution::Error(error.replicate()),
        },
    );
    result
}

fn resolve_model_inner(
    state: &ChatState,
    requested: &str,
    visited: &mut HashSet<String>,
    request_memo: Option<&busbar_db::repo::RequestMemo>,
) -> Result<ModelTarget> {
    let model = requested.trim();
    if model.is_empty() {
        return Err(Error::bad_request("missing model"));
    }
    let model = strip_context_suffix(model);
    // A `(level)` thinking suffix is a request override, not part of the id (Go resolution.go).
    // A combo or alias literally named with the parentheses still wins.
    let bare = busbar_translator::thinking::strip_suffix(model);
    let model = if bare != model && !literal_name_is_defined(state, model)? {
        bare.as_str()
    } else {
        model
    };
    // An alias may itself look like `vendor/model`, so its exact name comes before the prefix. One
    // already followed is read literally, which ends a circle.
    if model.contains('/') && !visited.contains(model) {
        let alias = state.repo.get_model_alias(model)?;
        if !alias.is_empty() && alias != model {
            visited.insert(model.to_owned());
            return resolve_model_inner(state, &alias, visited, request_memo);
        }
    }
    if let Some((prefix, name)) = model.split_once('/') {
        if prefix.is_empty() || name.is_empty() {
            return Err(Error::bad_request("model must use provider/model format"));
        }
        let prefix_node = request_provider_node(state, request_memo, prefix)?;
        if let Some((node, _)) = &prefix_node {
            let local;
            let memo = match request_memo {
                Some(memo) => memo,
                None => {
                    local = busbar_db::repo::RequestMemo::new();
                    &local
                }
            };
            if crate::provider_limits::node_refusal(&state.repo, memo, &node.id).is_some() {
                // The node stays the provider the request resolves to, with no connection
                // pinned: the walk then reports the node's own refusal instead of "no active
                // connections".
                return Ok(ModelTarget {
                    provider: node.id.clone(),
                    model: name.to_owned(),
                    ..ModelTarget::default()
                });
            }
        }
        if let Some((node, _)) = &prefix_node
            && let Some(connection) = request_connections(state, request_memo, &node.id)?
                .into_iter()
                .next()
        {
            return Ok(ModelTarget {
                provider: node.id.clone(),
                model: name.to_owned(),
                connection_id: connection.id,
                ..ModelTarget::default()
            });
        }
        let provider = busbar_providers::models::resolve_provider_alias(prefix).to_owned();
        let client = request_memo
            .and_then(busbar_db::repo::RequestMemo::client)
            .or_else(|| state.client.clone());
        if let Some(connection) = state
            .repo
            .resolve_connection_routing_by_prefix(prefix, client.as_ref())
        {
            return Ok(ModelTarget {
                provider: connection.0,
                model: name.to_owned(),
                connection_id: connection.1,
                ..ModelTarget::default()
            });
        }
        // A node whose prefix is an alias of a provider with no connection is named by its id,
        // so the error points at the intended custom node (Go `resolveModel`).
        if provider != prefix
            && let Some((node, _)) = prefix_node
            && request_connections(state, request_memo, &provider)?.is_empty()
        {
            return Ok(ModelTarget {
                provider: node.id,
                model: name.to_owned(),
                ..ModelTarget::default()
            });
        }
        return Ok(ModelTarget {
            provider,
            model: name.to_owned(),
            ..ModelTarget::default()
        });
    }

    if !visited.insert(model.to_owned()) {
        return Err(Error::bad_request("cyclic model alias"));
    }
    let combo = match request_memo {
        Some(memo) => state.repo.get_combo_by_name_for_request(memo, model)?,
        None => state.repo.get_combo_by_name(model)?,
    };
    if let Some(combo) = combo
        && let Ok(members) = busbar_db::repo::Repo::parse_combo_models(&combo.models)
    {
        let members = combo_members(members);
        let mut models = Vec::new();
        flatten_combo_members(
            state,
            &members,
            &mut HashSet::new(),
            &mut models,
            combo.kind.as_deref(),
        )?;
        if models.is_empty() {
            return Err(Error::bad_request("combo contains no resolvable models"));
        }
        let first = &models[0];
        let mut target = resolve_model_inner(state, first, visited, request_memo)?;
        let settings = request_memo
            .map(|memo| state.repo.settings_for_request(memo))
            .unwrap_or_else(|| state.settings().ok().map(std::sync::Arc::new));
        let combo_settings = settings
            .as_ref()
            .and_then(|settings| settings.combo_strategies.get(model));
        target.combo_name = model.to_owned();
        target.combo_models = models;
        target.strategy = combo_settings
            .map(|strategy| strategy.strategy.clone())
            .filter(|strategy| !strategy.is_empty())
            .or_else(|| {
                settings
                    .as_ref()
                    .map(|settings| settings.combo_strategy.clone())
                    .filter(|strategy| !strategy.is_empty())
            })
            .or_else(|| {
                combo
                    .extra
                    .get("strategy")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "fallback".into());
        target.sticky_limit = combo_settings
            .map(|strategy| strategy.sticky_limit.max(1) as usize)
            .or_else(|| {
                settings
                    .as_ref()
                    .map(|settings| settings.combo_sticky_round_robin_limit.max(1) as usize)
            })
            .unwrap_or(1);
        target.judge_model = combo_settings
            .map(|strategy| strategy.judge_model.clone())
            .unwrap_or_default();
        return Ok(target);
    }
    let alias = state.repo.get_model_alias(model)?;
    if !alias.is_empty() && alias != model {
        return resolve_model_inner(state, &alias, visited, request_memo);
    }
    if is_codex_only_model_slug(model)
        || busbar_providers::models::provider_models_for("codex")
            .is_some_and(|provider| provider.iter().any(|candidate| candidate == model))
    {
        return Ok(ModelTarget {
            provider: "codex".into(),
            model: model.to_owned(),
            ..ModelTarget::default()
        });
    }
    // Agentastic model ids carry their own namespace ("agentastic:particle").
    if model.starts_with("agentastic:") {
        return Ok(ModelTarget {
            provider: "agentastic".into(),
            model: model.to_owned(),
            ..ModelTarget::default()
        });
    }
    if model.starts_with("claude-") {
        let anthropic = request_connections(state, request_memo, "anthropic")?;
        let provider = if anthropic.is_empty()
            && !request_connections(state, request_memo, "claude")?.is_empty()
        {
            "claude"
        } else {
            "anthropic"
        };
        return Ok(ModelTarget {
            provider: provider.into(),
            model: model.to_owned(),
            ..ModelTarget::default()
        });
    }
    if let Some((node, _)) = request_provider_node(state, request_memo, model)? {
        return Ok(ModelTarget {
            provider: node.id,
            ..ModelTarget::default()
        });
    }
    let provider = busbar_providers::models::resolve_provider_alias(model);
    if busbar_providers::registry::get(provider).is_some()
        && !request_connections(state, request_memo, provider)?.is_empty()
    {
        return Ok(ModelTarget {
            provider: provider.into(),
            model: String::new(),
            ..ModelTarget::default()
        });
    }
    for provider in ["openai", "anthropic", "deepseek"] {
        if !request_connections(state, request_memo, provider)?.is_empty()
        {
            return Ok(ModelTarget {
                provider: provider.into(),
                model: model.to_owned(),
                ..ModelTarget::default()
            });
        }
    }
    if let Some(target) = resolve_wildcard_model(state, model, request_memo)? {
        return Ok(target);
    }
    Err(Error::bad_request(format!(
        "could not resolve model: {model}"
    )))
}

/// Busbar `getBareModelFailoverTargets`: the `provider/model` pairs that can serve a model id
/// written without a provider, the inferred primary first. Empty for a qualified id, a combo or
/// an alias: those keep their own rules.
fn bare_model_targets(
    state: &ChatState,
    requested: &str,
    memo: &busbar_db::repo::RequestMemo,
    primary: Option<&str>,
) -> Result<Vec<String>> {
    let model = strip_context_suffix(requested.trim());
    if model.is_empty() || model.contains('/') {
        return Ok(Vec::new());
    }
    let stripped = busbar_translator::thinking::strip_suffix(model);
    let model = stripped.as_str();
    if state.repo.get_combo_by_name_for_request(memo, model)?.is_some() {
        return Ok(Vec::new());
    }
    let alias = state.repo.get_model_alias(model)?;
    if !alias.is_empty() && alias != model {
        return Ok(Vec::new());
    }
    let client = memo.client().or_else(|| state.client.clone());
    // One aggregate query: a bare id must not cost a connection list per provider that lists it.
    let mut active: HashSet<String> = state
        .repo
        .provider_active_status_in_scope(client.as_ref())?
        .into_iter()
        .filter_map(|(provider, active)| active.then_some(provider))
        .collect();
    active.extend(
        busbar_providers::registry::iter()
            .filter(|(id, config)| {
                config.no_auth && crate::connections::scope_allows_no_auth(client.as_ref(), id)
            })
            .map(|(id, _)| id.to_owned()),
    );
    let mut targets: Vec<String> = Vec::new();
    for provider in primary
        .into_iter()
        .chain(busbar_providers::registry::iter().map(|(id, _)| id))
    {
        if !active.contains(provider) {
            continue;
        }
        let listed = busbar_providers::models::provider_models_for(provider)
            .and_then(|models| models.iter().find(|id| id.eq_ignore_ascii_case(model)));
        if let Some(listed) = listed {
            let target = format!("{provider}/{listed}");
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
    }
    Ok(targets)
}

/// Where a bare model id goes when more (or other) providers than the inferred one list it:
/// several become a one-off fallback chain, a single different one takes the request over.
/// Entries the key may not call, or that are switched off, never enter the chain. `None` keeps
/// the ordinary resolution.
pub(crate) fn bare_failover(
    state: &ChatState,
    memo: &busbar_db::repo::RequestMemo,
    key: Option<&busbar_db::repo::ApiKey>,
    key_id: &str,
    requested: &str,
    primary: Option<&ModelTarget>,
) -> Option<ModelTarget> {
    if requested.contains('/') || primary.is_some_and(|target| !target.combo_models.is_empty()) {
        return None;
    }
    let primary_provider = primary.map(|target| target.provider.as_str());
    let mut targets = bare_model_targets(state, requested, memo, primary_provider).ok()?;
    if targets.is_empty() {
        return None;
    }
    let patterns = if key_id.is_empty() {
        Vec::new()
    } else {
        crate::access_policy::allowed_model_patterns(&state.repo, key_id)
    };
    let access = match key {
        Some(key) => crate::key_access::Access::open(state, memo, key).ok()?,
        None => None,
    };
    let client = memo.client().or_else(|| state.client.clone());
    let availability = crate::combo::availability::ComboAvailability::load(&state.repo, client.as_ref());
    targets.retain(|entry| {
        availability.is_entry_available(entry)
            && (patterns.is_empty()
                || crate::lanes::access::model_allowed(
                    &patterns,
                    &access_candidates_for_request(state, entry, memo),
                ))
            && access.as_ref().is_none_or(|access| access.allows_entry(entry))
    });
    let (provider, model) = targets.first()?.split_once('/')?;
    let (provider, model) = (provider.to_owned(), model.to_owned());
    if targets.len() == 1 {
        let same = primary.is_some_and(|target| target.provider == provider && target.model == model);
        return (!same).then(|| ModelTarget {
            provider,
            model,
            ..ModelTarget::default()
        });
    }
    Some(ModelTarget {
        provider,
        model,
        combo_name: busbar_translator::thinking::strip_suffix(strip_context_suffix(requested.trim())),
        combo_models: targets,
        strategy: "fallback".into(),
        sticky_limit: 1,
        ..ModelTarget::default()
    })
}

/// Go `GetProviderNodeByPrefix`; within a request the node list is read and parsed once.
fn request_provider_node(
    state: &ChatState,
    memo: Option<&busbar_db::repo::RequestMemo>,
    prefix: &str,
) -> Result<Option<ProviderNodeEntry>> {
    let Some(memo) = memo else {
        return state.repo.get_provider_node_by_prefix(prefix);
    };
    if prefix.is_empty() {
        return Ok(None);
    }
    let holder = memo.extension::<RequestResolutions>();
    let mut cached = holder.provider_nodes.lock();
    if cached.is_none() {
        *cached = Some(
            state
                .repo
                .get_provider_nodes()?
                .into_iter()
                .map(|node| {
                    let data = busbar_db::repo::ProviderNodeData::from_json(&node.data.to_string());
                    (node, data)
                })
                .collect(),
        );
    }
    Ok(cached
        .iter()
        .flatten()
        .find(|(_, data)| data.prefix == prefix)
        .cloned())
}

fn request_connections(
    state: &ChatState,
    memo: Option<&busbar_db::repo::RequestMemo>,
    provider: &str,
) -> Result<Vec<busbar_db::repo::ProviderConnection>> {
    let scope = memo
        .and_then(busbar_db::repo::RequestMemo::client)
        .or_else(|| state.client.clone());
    let client = scope.as_ref();
    let mut connections = match memo {
        Some(memo) => state.repo.provider_connections_for_request(memo, provider, true)?,
        None => state
            .repo
            .get_provider_connections_in_scope(provider, true, client)?,
    };
    // A memo made for another account must not widen what the client reaches.
    connections.retain(|connection| connection.in_scope(client));
    Ok(connections)
}

/// A routing-wildcard combo member (issue #2722): `Some("")` for the bare `*`, `Some(provider)`
/// for `provider/*`. A deeper slash or an empty half stays a literal entry.
pub fn split_wildcard_member(entry: &str) -> Option<&str> {
    let entry = entry.trim();
    if entry == "*" {
        return Some("");
    }
    let (prefix, model) = entry.split_once('/')?;
    (model == "*" && !prefix.is_empty() && !prefix.contains('/')).then_some(prefix)
}

/// Distinct wildcard members across every combo: provider-scoped entries first (sorted), the
/// bare `*` last. A combo whose model column fails to parse is skipped.
fn combo_wildcard_members(repo: &busbar_db::repo::Repo) -> Result<Vec<String>> {
    let (mut scoped, mut bare) = (Vec::new(), Vec::new());
    for combo in repo.get_combos()? {
        let Ok(members) = busbar_db::repo::Repo::parse_combo_models(&combo.models) else {
            continue;
        };
        for name in combo_members(members) {
            let Some(provider) = split_wildcard_member(&name) else {
                continue;
            };
            let list = if provider.is_empty() {
                &mut bare
            } else {
                &mut scoped
            };
            if !list.contains(&name) {
                list.push(name);
            }
        }
    }
    scoped.sort();
    scoped.append(&mut bare);
    Ok(scoped)
}

/// Whether a connection publishes `model` by the precedence `/v1/models` uses: the operator's
/// pinned `enabledModels`, else the live catalogue the listing cached, else the static registry (a
/// custom compatible node publishes nothing without a pinned list).
fn connection_advertises_model(
    state: &ChatState,
    connection: &busbar_db::repo::ProviderConnection,
    provider: &str,
    model: &str,
) -> bool {
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    let pinned = |value: Option<&Value>| -> Vec<String> {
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
    let mut ids = pinned(data.pointer("/providerSpecificData/enabledModels"));
    if ids.is_empty() {
        ids = pinned(data.get("enabledModels"));
    }
    if ids.is_empty()
        && let Some(live) = state.live_catalog.peek(connection)
    {
        ids = live.iter().map(|model| model.id.clone()).collect();
    }
    if ids.is_empty() && !crate::model_list::is_compatible_provider_id(provider) {
        let alias = busbar_providers::registry::provider_alias(provider);
        let alias = if alias.is_empty() { provider } else { alias };
        ids = [alias, provider]
            .into_iter()
            .find_map(busbar_providers::models::provider_models_for)
            .map(|models| models.to_vec())
            .unwrap_or_default();
    }
    ids.iter().any(|id| id == model)
}

/// Resolves the literal id on one provider: the member's spelling may be an alias or a node
/// prefix, and the first active connection advertising the id is pinned so dispatch reuses it.
fn wildcard_target_for_provider(
    state: &ChatState,
    provider: &str,
    model: &str,
    memo: Option<&busbar_db::repo::RequestMemo>,
) -> Result<Option<ModelTarget>> {
    let provider = match request_provider_node(state, memo, provider)? {
        Some((node, _)) => node.id,
        None => busbar_providers::models::resolve_provider_alias(provider).to_owned(),
    };
    Ok(request_connections(state, memo, &provider)?
        .into_iter()
        .find(|connection| connection_advertises_model(state, connection, &provider, model))
        .map(|connection| ModelTarget {
            provider,
            model: model.to_owned(),
            connection_id: connection.id,
            ..ModelTarget::default()
        }))
}

/// Last resolution step: an unregistered id may still be forwarded literally to a provider a
/// combo's wildcard member names, but only from a connection that advertises it.
fn resolve_wildcard_model(
    state: &ChatState,
    model: &str,
    memo: Option<&busbar_db::repo::RequestMemo>,
) -> Result<Option<ModelTarget>> {
    for entry in combo_wildcard_members(&state.repo)? {
        let provider = split_wildcard_member(&entry).unwrap_or_default();
        if !provider.is_empty() {
            if let Some(target) = wildcard_target_for_provider(state, provider, model, memo)? {
                return Ok(Some(target));
            }
            continue;
        }
        // A bare `*` names no provider: scan every provider with an active connection.
        let mut seen = HashSet::new();
        for connection in request_connections(state, memo, "")? {
            if seen.insert(connection.provider.clone())
                && let Some(target) =
                    wildcard_target_for_provider(state, &connection.provider, model, memo)?
            {
                return Ok(Some(target));
            }
        }
    }
    Ok(None)
}

/// The spellings a request for `model` can arrive as, plus the provider-qualified form
/// resolution arrives at, so an allowlist written `gpt-4o` covers an `openai/gpt-4o` call and
/// vice versa. Only reads the resolved provider, for matching.
pub(crate) fn access_candidates_for_request(
    state: &ChatState,
    model: &str,
    memo: &busbar_db::repo::RequestMemo,
) -> Vec<String> {
    let bare = strip_context_suffix(model.trim());
    let bare = match busbar_translator::thinking::strip_suffix(bare) {
        clean if !clean.is_empty() => std::borrow::Cow::Owned(clean),
        _ => std::borrow::Cow::Borrowed(bare),
    };
    let mut candidates = crate::lanes::access::candidates(&bare, None);
    if !candidates.iter().any(|candidate| candidate == model) {
        candidates.push(model.to_owned());
    }
    if let Ok(target) = resolve_model_for_request(state, &candidates[0], memo)
        && !target.provider.is_empty()
    {
        let qualified = format!("{}/{}", target.provider, target.model);
        if !candidates.contains(&qualified) {
            candidates.push(qualified);
        }
    }
    candidates
}

pub fn access_candidates(state: &ChatState, model: &str) -> Vec<String> {
    let bare = strip_context_suffix(model.trim());
    let bare = match busbar_translator::thinking::strip_suffix(bare) {
        clean if !clean.is_empty() => std::borrow::Cow::Owned(clean),
        _ => std::borrow::Cow::Borrowed(bare),
    };
    let mut candidates = crate::lanes::access::candidates(&bare, None);
    if !candidates.iter().any(|candidate| candidate == model) {
        candidates.push(model.to_owned());
    }
    if let Ok(target) = resolve_model(state, &candidates[0])
        && !target.provider.is_empty()
    {
        let qualified = format!("{}/{}", target.provider, target.model);
        if !candidates.contains(&qualified) {
            candidates.push(qualified);
        }
    }
    candidates
}

fn combo_members(members: Vec<Value>) -> Vec<String> {
    members
        .into_iter()
        .filter_map(|member| match member {
            Value::String(text) => Some(text),
            Value::Object(mut object) => object
                .remove("model")
                .and_then(|value| value.as_str().map(str::to_owned)),
            _ => None,
        })
        .collect()
}

fn flatten_combo_members(
    state: &ChatState,
    members: &[String],
    visiting: &mut HashSet<String>,
    flattened: &mut Vec<String>,
    web_kind: Option<&str>,
) -> Result<()> {
    for member in members {
        if !visiting.insert(member.clone()) {
            continue;
        }
        if let Some(combo) = state.repo.get_combo_by_name(member)? {
            if let Ok(nested) = busbar_db::repo::Repo::parse_combo_models(&combo.models) {
                flatten_combo_members(
                    state,
                    &combo_members(nested),
                    visiting,
                    flattened,
                    combo.kind.as_deref().or(web_kind),
                )?;
            }
        } else {
            let member = match (web_kind, member.as_str()) {
                (Some("webSearch"), "exa" | "serper" | "tavily") => format!("{member}/search"),
                (Some("webFetch"), "exa" | "firecrawl") => format!("{member}/fetch"),
                _ => member.clone(),
            };
            if flattened.last() != Some(&member) {
                flattened.push(member);
            }
        }
        visiting.remove(member);
    }
    Ok(())
}

fn is_codex_only_model_slug(model: &str) -> bool {
    let model = model.trim().to_ascii_lowercase();
    if matches!(model.as_str(), "gpt-5.5" | "gpt-6" | "gpt-5") {
        return false;
    }
    model == "codex-auto-review"
        || (model.len() > 7 && (model.starts_with("gpt-5.") || model.starts_with("gpt-6.")))
        || model.starts_with("gpt-6-")
        || model.starts_with("gpt-daybreak-")
        || model.starts_with("gpt-reserve")
}

/// Whether `name` is a combo or model alias defined under exactly that spelling.
fn literal_name_is_defined(state: &ChatState, name: &str) -> Result<bool> {
    if state.repo.get_combo_by_name(name)?.is_some() {
        return Ok(true);
    }
    let alias = state.repo.get_model_alias(name)?;
    Ok(!alias.is_empty() && alias != name)
}

fn strip_context_suffix(model: &str) -> &str {
    model.strip_suffix("[1m]").map_or(model, str::trim_end)
}
