use busbar_auth::client_routes::Principal;
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

use crate::ApiState;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderItem {
    id: String,
    name: String,
}

pub(super) fn dashboard_routes() -> Router<ApiState> {
    Router::new().route("/api/usage/providers", get(usage_providers))
}

async fn usage_providers(State(state): State<ApiState>, principal: Principal) -> Response {
    let connections = match crate::providers::visible_connections(&state, &principal) {
        Ok(rows) => rows,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":error.to_string()})),
            )
                .into_response();
        }
    };
    let mut seen = BTreeSet::new();
    let mut counts = BTreeMap::<String, usize>::new();
    let mut providers = Vec::new();
    for connection in connections {
        if connection.provider.is_empty() {
            continue;
        }
        let canonical = busbar_providers::registry::resolve_alias(&connection.provider);
        if busbar_providers::registry::get_metadata(canonical).is_some_and(|meta| meta.hidden) {
            continue;
        }
        if seen.insert(connection.provider.clone()) {
            providers.push(ProviderItem {
                id: connection.provider.clone(),
                name: connection.provider.clone(),
            });
        }
        if connection.is_active == 1 {
            *counts.entry(connection.provider).or_default() += 1;
        }
    }
    let top = providers
        .iter()
        .filter_map(|provider| counts.get(&provider.id).map(|count| (&provider.id, *count)))
        .fold(None, |best: Option<(&String, usize)>, current| match best {
            None => Some(current),
            Some(old) if current.1 > old.1 => Some(current),
            Some(old) => Some(old),
        });
    let mut payload = json!({"providers":providers});
    if let Some((provider, count)) = top {
        payload["mostKeysProvider"] = json!({"provider":provider,"activeKeys":count});
    }
    Json(payload).into_response()
}
