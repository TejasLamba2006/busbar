use std::sync::Arc;

use axum::{
    body::Body,
    http::Request,
};
use busbar_policy::audit::{NewEvent, Recorder, action_for_route, outcome_for_status, parse_traceparent};
use sha2::{Digest, Sha256};

use crate::ApiState;

/// Request context copied before a handler consumes its body.
#[derive(Clone)]
pub struct RequestContext {
    client_ip: String,
    user_agent: String,
    method: String,
    request_id: String,
    trace_id: String,
    span_id: String,
    actor_id: String,
    forwarded_for: String,
}

pub fn context(request: &Request<Body>) -> RequestContext {
    let headers = request.headers();
    let actor_id = headers
        .get(axum::http::header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|cookies| {
            cookies.split(';').find_map(|cookie| {
                let (name, value) = cookie.trim().split_once('=')?;
                (name == busbar_auth::COOKIE_NAME && !value.is_empty()).then_some(value)
            })
        })
        .map(session_actor)
        .unwrap_or_default();
    let (trace_id, span_id) = parse_traceparent(
        headers
            .get("traceparent")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default(),
    );
    RequestContext {
        client_ip: busbar_auth::login_client_ip(request),
        user_agent: headers
            .get(axum::http::header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned(),
        method: request.method().as_str().to_owned(),
        request_id: headers
            .get("x-request-id")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned(),
        trace_id,
        span_id,
        actor_id,
        forwarded_for: headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .char_indices()
            .take_while(|(index, _)| *index < 256)
            .map(|(_, ch)| ch)
            .collect(),
    }
}

/// Record one dashboard mutation with request-derived context.
pub fn record(
    state: &ApiState,
    context: RequestContext,
    route: &str,
    target: &str,
    status: u16,
    fields: &str,
) {
    let Some(recorder) = state.repo.audit_writer() else {
        return;
    };
    record_with(&recorder, context, route, target, status, fields);
}

/// A client session in a login event: its email and the sentence the activity log shows.
pub struct ClientActor<'a> {
    pub email: &'a str,
    pub summary: &'static str,
}

/// Record a login/logout event while preserving the same request-derived fields.
#[allow(clippy::too_many_arguments)]
pub fn record_auth(
    state: &ApiState,
    context: RequestContext,
    action: &str,
    status: u16,
    session_token: Option<&str>,
    route: &str,
    client: Option<ClientActor<'_>>,
) {
    if action == "auth.login" {
        record_login_activity(state, status, client.as_ref());
    }
    let Some(recorder) = state.repo.audit_writer() else {
        return;
    };
    let mut event = event(context, action, "auth", "", status, "", route);
    if action != "auth.logout" {
        event.actor_id = session_token.map(session_actor).unwrap_or_default();
    }
    if let Some(client) = client {
        event.details.insert("role".into(), "client".into());
        event.details.insert("email".into(), client.email.to_owned());
    }
    recorder.record(event);
}

/// The login rows Busbar's activity log shows.
fn record_login_activity(state: &ApiState, status: u16, client: Option<&ClientActor<'_>>) {
    let ok = status < 300;
    let (actor, summary, role) = match client {
        _ if !ok => ("unknown", "Failed dashboard login attempt", None),
        Some(client) => (client.email, client.summary, Some("client")),
        None => ("master", "Master signed in", Some("master")),
    };
    let event = busbar_db::usage::NewActivity {
        kind: if ok { "auth.login" } else { "auth.login_failed" },
        actor: actor.to_owned().into(),
        target: None,
        summary: summary.into(),
        meta: role.map(|role| serde_json::json!({"role": role})),
    };
    state.chat.usage_writer.defer(move |repo| {
        if let Err(error) = repo.insert_activity(&event) {
            tracing::warn!(%error, "activity write failed");
        }
    });
}

fn record_with(
    recorder: &Arc<Recorder>,
    context: RequestContext,
    route: &str,
    target: &str,
    status: u16,
    fields: &str,
) {
    let (action, resource_type) = action_for_route(&context.method, route);
    recorder.record(event(
        context,
        &action,
        &resource_type,
        target,
        status,
        fields,
        route,
    ));
}

fn event(
    context: RequestContext,
    action: &str,
    resource_type: &str,
    target: &str,
    status: u16,
    fields: &str,
    route: &str,
) -> NewEvent {
    let mut details = std::collections::BTreeMap::new();
    if !context.forwarded_for.is_empty() {
        details.insert("forwarded_for".into(), context.forwarded_for);
    }
    if !fields.is_empty() {
        details.insert("fields".into(), fields.to_owned());
    }
    NewEvent {
        tenant_id: busbar_db::repo::AUDIT_TENANT.into(),
        action: action.to_owned(),
        outcome: outcome_for_status(status).into(),
        actor_type: "dashboard".into(),
        actor_id: context.actor_id,
        client_ip: context.client_ip,
        user_agent: context.user_agent,
        method: context.method,
        route: route.to_owned(),
        status_code: status,
        resource_type: resource_type.to_owned(),
        resource_id: target.to_owned(),
        request_id: context.request_id,
        trace_id: context.trace_id,
        span_id: context.span_id,
        details,
        ..Default::default()
    }
}

pub async fn decode_json_with_fields(
    body: Body,
) -> Result<(serde_json::Value, String), axum::response::Response> {
    let bytes = axum::body::to_bytes(body, 2 * 1024 * 1024)
        .await
        .map_err(|_| crate::media::error_json::json_error(axum::http::StatusCode::BAD_REQUEST, "failed to read body"))?;
    let fields = field_names(&bytes);
    let value = serde_json::from_slice(&bytes)
        .map_err(|_| crate::media::error_json::json_error(axum::http::StatusCode::BAD_REQUEST, "invalid JSON"))?;
    Ok((value, fields))
}

/// Sorted top-level JSON field names, truncated to the Go audit limit.
pub fn stats(state: &ApiState) -> busbar_policy::audit::RecorderStats {
    state
        .repo
        .audit_writer()
        .map(|recorder| recorder.stats())
        .unwrap_or_default()
}

pub fn field_names(body: &[u8]) -> String {
    if body.len() > 64 * 1024 {
        return String::new();
    }
    let Ok(serde_json::Value::Object(fields)) = serde_json::from_slice(body) else {
        return String::new();
    };
    let mut keys = fields
        .keys()
        .filter(|key| {
            !matches!(
                key.to_ascii_lowercase().as_str(),
                "key" | "apikey" | "accesstoken" | "refreshtoken" | "authtoken" | "password" | "secret" | "webhooksecret" | "oidcclientsecret" | "samlcert" | "clientsecret" | "authorization" | "token"
            )
        })
        .cloned()
        .collect::<Vec<_>>();
    keys.sort();
    keys.join(",")
        .chars()
        .take(512)
        .collect()
}

fn session_actor(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    format!("session:{}", hex::encode(&digest[..6]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_names_audit_metadata_contains_no_values() {
        let value = br#"{"key":"a-secret","theme":"dark","webhookSecret":"another-secret"}"#;
        assert_eq!(field_names(value), "theme");
        assert!(!field_names(value).contains("secret"));
    }
}
