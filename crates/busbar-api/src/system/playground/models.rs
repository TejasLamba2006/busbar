//! Which models each Playground kind offers a key (Busbar `buildModelsList([kind])`).

use std::collections::{BTreeSet, HashSet};

use axum::{
    Json,
    body::Body,
    extract::{Query, State},
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
};
use busbar_auth::{AuthenticatedApiKey, client_routes::Principal};
use busbar_db::repo::ApiKey;
use serde_json::{Value, json};

use super::{Params, outward, playground_key};
use crate::{ApiState, media::error_json::json_error, media::model_access_denied};

const MEDIA_KINDS: [&str; 5] = ["image", "tts", "stt", "embedding", "video"];

/// A model the catalog declares for another kind than chat.
pub(super) fn is_media_model(model: &str) -> bool {
    model.split_once('/').is_some_and(|(provider, id)| {
        busbar_providers::models::provider_model_kind(provider, id).is_some_and(|kind| MEDIA_KINDS.contains(&kind))
    })
}

/// The models of `kind` the accounts in this state's scope serve, spelled `prefix/model`, plus
/// the combos of that kind. For speech, a bare `prefix` stands for every voice under it.
/// Connected accounts come first, so a page's default is one the operator set up.
fn offered(state: &ApiState, kind: &str) -> busbar_core::Result<Vec<String>> {
    let client = state.client();
    let disabled = busbar_chat::model_list::disabled_index(&state.repo, client.map(|client| client.key_id.as_str()));
    let prefixes = state.repo.get_provider_node_prefix_map()?;
    let customs = state.repo.get_custom_models()?;
    let mut providers: BTreeSet<String> = state
        .repo
        .get_provider_connections_in_scope("", false, client)?
        .into_iter()
        // What a client's scope holds is already usable to it.
        .filter(|connection| client.is_some() || connection.is_active == 1)
        .map(|connection| connection.provider)
        .collect();
    // shortcut: a client is offered its own accounts only, not the keyless providers chat adds.
    let keyless: Vec<String> = busbar_providers::registry::iter()
        .filter(|(id, config)| client.is_none() && config.no_auth && !config.hidden && !providers.contains(*id))
        .map(|(id, _)| id.to_owned())
        .collect();
    providers.extend(keyless.iter().cloned());
    let mut ids = BTreeSet::new();
    let mut extra = BTreeSet::new();
    for provider in &providers {
        let into = if keyless.contains(provider) { &mut extra } else { &mut ids };
        let alias = match busbar_providers::registry::provider_alias(provider) {
            "" => provider.as_str(),
            alias => alias,
        };
        let prefix = prefixes.get(provider).map_or(alias, String::as_str);
        let off = |model: &str| {
            [provider.as_str(), alias, prefix]
                .iter()
                .any(|name| busbar_chat::model_list::model_disabled(&disabled, name, model))
        };
        let catalog = busbar_providers::models::provider_model_kinds_for(provider)
            .into_iter()
            .flatten()
            // A live-only model answers on the stream route alone, which the playground has not.
            .filter(|(model, declared)| *declared == kind && !crate::media::is_live_only(model))
            .map(|(model, _)| model.as_str());
        let custom = customs
            .iter()
            .filter(|custom| {
                [provider.as_str(), alias, prefix].contains(&custom.provider_alias.as_str())
                    && custom.model_type.eq_ignore_ascii_case(kind)
            })
            .map(|custom| custom.id.as_str());
        into.extend(
            catalog
                .chain(custom)
                .filter(|model| !off(model))
                .map(|model| format!("{prefix}/{model}")),
        );
        if kind == "tts" && busbar_providers::registry::get(provider).is_some_and(|config| config.tts_url.is_some()) {
            into.insert(prefix.to_owned());
        }
    }
    ids.extend(
        state
            .repo
            .get_combos()?
            .into_iter()
            .filter(|combo| combo.kind.as_deref() == Some(kind))
            .filter(|combo| !busbar_chat::model_list::model_disabled(&disabled, "combos", &combo.name))
            .map(|combo| combo.name),
    );
    let mut seen = HashSet::new();
    Ok(ids.into_iter().chain(extra).filter(|id| seen.insert(id.clone())).collect())
}

fn listing_failed(error: busbar_core::Error) -> Response {
    json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
}

/// Refuses a model the key may not use (403) or that nothing offers for `kind` (400).
/// `state` is scoped to `key`.
pub(super) fn check(state: &ApiState, key: Option<&ApiKey>, kind: &str, model: &str) -> Result<(), Response> {
    if let Some(response) = model_access_denied(state, &state.chat.request_memo(), key, kind, model) {
        return Err(response);
    }
    let ids = offered(state, kind).map_err(listing_failed)?;
    let voice_of = |id: &String| {
        kind == "tts" && model.strip_prefix(id.as_str()).is_some_and(|rest| rest.starts_with('/'))
    };
    if ids.iter().any(|id| id == model || voice_of(id)) {
        return Ok(());
    }
    Err(json_error(StatusCode::BAD_REQUEST, format!("Model is not available for {kind}")))
}

/// `GET /api/playground/models?kind=&keyId=`: `{"data":[{"id":…}]}`.
pub(super) async fn list(
    State(state): State<ApiState>,
    principal: Principal,
    Query(params): Query<Params>,
) -> Response {
    let kind = params.kind.as_deref().unwrap_or("chat");
    let path = match kind {
        "chat" => "/chat/completions",
        "image" => "/images/generations",
        "tts" => "/audio/speech",
        "stt" => "/audio/transcriptions",
        "embedding" => "/embeddings",
        "video" => "/videos/generations",
        _ => return json_error(StatusCode::BAD_REQUEST, "unknown kind"),
    };
    let key = match playground_key(&state, &principal, params.key_id.as_deref(), path).await {
        Ok(key) => key,
        Err(response) => return response,
    };
    if kind == "chat" {
        let mut request = Request::new(Body::empty());
        *request.uri_mut() = axum::http::Uri::from_static("/models?connected=1");
        if let Some(key) = key {
            request.extensions_mut().insert(AuthenticatedApiKey(key));
        }
        return outward(busbar_chat::model_list::models_handler(State(state.chat.clone()), request).await);
    }
    let scoped = state.scoped(key.as_ref());
    let memo = scoped.chat.request_memo();
    match offered(&scoped, kind) {
        Ok(ids) => {
            let data: Vec<Value> = ids
                .into_iter()
                .filter(|id| model_access_denied(&scoped, &memo, key.as_ref(), kind, id).is_none())
                .map(|id| json!({"id": id}))
                .collect();
            outward(Json(json!({"data": data})).into_response())
        }
        Err(error) => listing_failed(error),
    }
}
