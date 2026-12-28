//! Dashboard routes that drive the Codex (1455) and ChatGPT SIWC (1456) loopback listeners
//! (Go `codex_proxy.go` handlers and `chatgpt_proxy.go`).

use super::{
    loopback::{ExchangeFn, LoopbackProxy, ReauthorizeFn, Session},
    pkce_core::{
        CHATGPT_PROXY_PORT, CODEX_PROXY_PORT, PkceExchange, chatgpt_authorize_url, chatgpt_nonce,
        complete_pkce_exchange, exchange_fail, pkce_lookup, pkce_verifier,
        retained_chatgpt_client_id, sha256_base64,
    },
    redirect::{CHATGPT_REDIRECT_URI, CODEX_REDIRECT_URI},
};
use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use busbar_api::ApiState;
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

static CODEX: LazyLock<Arc<LoopbackProxy>> = LazyLock::new(|| LoopbackProxy::new(CODEX_PROXY_PORT));
static CHATGPT: LazyLock<Arc<LoopbackProxy>> =
    LazyLock::new(|| LoopbackProxy::new(CHATGPT_PROXY_PORT));

#[cfg(test)]
pub(crate) fn chatgpt_proxy() -> Arc<LoopbackProxy> {
    Arc::clone(&CHATGPT)
}
pub(crate) fn routes(state: ApiState) -> Router {
    Router::new()
        .route("/api/oauth/codex/start-proxy", get(codex_start))
        .route("/api/oauth/codex/poll-status", get(codex_poll))
        .route("/api/oauth/codex/stop-proxy", get(codex_stop))
        .route("/api/oauth/chatgpt/start-proxy", get(chatgpt_start))
        .route("/api/oauth/chatgpt/poll-status", get(chatgpt_poll))
        .route("/api/oauth/chatgpt/stop-proxy", get(chatgpt_stop))
        .with_state(state)
}

type Params = Query<HashMap<String, String>>;

fn error(message: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": message}))).into_response()
}

fn param<'a>(query: &'a HashMap<String, String>, key: &str) -> &'a str {
    query.get(key).map(String::as_str).unwrap_or_default()
}

/// Starts the fixed-port listener and registers the pending login. Failing to bind answers 200
/// with `success:false` and a reason the dashboard can act on.
// Four endpoint values stay explicit to match the loopback proxy's provider config.
#[allow(clippy::too_many_arguments, reason = "provider-specific proxy startup needs all endpoint settings")]
async fn start_proxy(
    proxy: &Arc<LoopbackProxy>,
    query: &HashMap<String, String>,
    fixed_redirect: &str,
    label: &str,
    exchange: ExchangeFn,
    reauthorize: Option<ReauthorizeFn>,
    nonce: &str,
    port: u16,
) -> Response {
    let app_port = param(query, "app_port");
    if app_port.is_empty() {
        return error("missing app_port");
    }
    let state = param(query, "state");
    let verifier = param(query, "code_verifier");
    if state.is_empty() || verifier.is_empty() {
        return error("missing state or code_verifier");
    }
    // The registered redirect URI is the only value OpenAI accepts; honouring anything else would
    // just move the invalid_authorize_request failure to the token step.
    if param(query, "redirect_uri") != fixed_redirect {
        return error(&format!("{label} redirect_uri must be {fixed_redirect}"));
    }
    if let Err(error) = proxy.start(app_port, exchange, reauthorize).await {
        let reason = if error.kind() == std::io::ErrorKind::AddrInUse {
            "port_busy"
        } else {
            "start_failed"
        };
        return Json(json!({"success": false, "reason": reason})).into_response();
    }
    proxy.register_nonce(state, verifier, fixed_redirect, param(query, "name"), nonce);
    Json(json!({"success": true, "serverSide": true, "port": port})).into_response()
}

/// Reports how the pending login is progressing. A finished or failed session is dropped on
/// read, so a reload never resurrects a stale result.
fn poll_status(proxy: &LoopbackProxy, query: &HashMap<String, String>) -> Response {
    let state = param(query, "state");
    if state.is_empty() {
        return error("missing state");
    }
    let Some(session) = proxy.lookup(state) else {
        return Json(json!({"status": "unknown"})).into_response();
    };
    if session.status != "done" && session.status != "error" {
        return Json(json!({"status": session.status})).into_response();
    }
    proxy.clear(state);
    Json(json!({
        "status": session.status,
        "connectionId": session.connection_id,
        "email": session.email,
        "error": session.err_msg,
    }))
    .into_response()
}

fn stop(proxy: &LoopbackProxy) -> Response {
    proxy.stop();
    Json(json!({"success": true})).into_response()
}

pub(crate) fn codex_exchange_fn(state: ApiState, oauth_state: String) -> ExchangeFn {
    Arc::new(move |code: String, session: Session| {
        let state = state.clone();
        let oauth_state = oauth_state.clone();
        Box::pin(async move {
            let cfg = pkce_lookup("codex").ok_or_else(|| {
                exchange_fail(StatusCode::INTERNAL_SERVER_ERROR, "codex unavailable")
            })?;
            let mut exchange = PkceExchange::new(cfg, "codex");
            exchange.code = code;
            exchange.code_verifier = session.code_verifier;
            exchange.state = oauth_state;
            exchange.name = session.name;
            exchange.redirect_uri = session.redirect_uri;
            complete_pkce_exchange(&state, &exchange).await
        })
    })
}

/// The client id comes from the callback redirect; the retained registration is the fallback.
pub(crate) fn chatgpt_exchange_fn(state: ApiState, oauth_state: String) -> ExchangeFn {
    Arc::new(move |code: String, session: Session| {
        let state = state.clone();
        let oauth_state = oauth_state.clone();
        Box::pin(async move {
            let client_id = if session.client_id.is_empty() {
                retained_chatgpt_client_id(&state)
            } else {
                session.client_id
            };
            if client_id.is_empty() {
                return Err(exchange_fail(
                    StatusCode::BAD_REQUEST,
                    "ChatGPT did not return an issued client id; start sign-in again",
                ));
            }
            let cfg = pkce_lookup("chatgpt").ok_or_else(|| {
                exchange_fail(StatusCode::INTERNAL_SERVER_ERROR, "chatgpt unavailable")
            })?;
            let mut exchange = PkceExchange::new(cfg, "chatgpt");
            exchange.code = code;
            exchange.code_verifier = session.code_verifier;
            exchange.state = oauth_state;
            exchange.name = session.name;
            exchange.redirect_uri = session.redirect_uri;
            exchange.client_id = client_id;
            exchange.nonce = session.nonce;
            complete_pkce_exchange(&state, &exchange).await
        })
    })
}

/// Renews one spent attempt: a fresh verifier and nonce on the same state and registration.
pub(crate) fn chatgpt_reauthorize_fn() -> ReauthorizeFn {
    Arc::new(|session: &mut Session| {
        let cfg = pkce_lookup("chatgpt").ok_or_else(|| "chatgpt unavailable".to_owned())?;
        let verifier = pkce_verifier();
        let nonce = chatgpt_nonce();
        let url = chatgpt_authorize_url(
            &cfg.authorize_url,
            &session.client_id,
            &session.redirect_uri,
            &session.state,
            &sha256_base64(&verifier),
            &nonce,
            &cfg.scope,
            cfg.exchange_resource,
        );
        session.code_verifier = verifier;
        session.nonce = nonce;
        Ok(url)
    })
}

async fn codex_start(State(state): State<ApiState>, Query(query): Params) -> Response {
    let oauth_state = param(&query, "state").to_owned();
    start_proxy(
        &CODEX,
        &query,
        CODEX_REDIRECT_URI,
        "codex",
        codex_exchange_fn(state, oauth_state),
        None,
        "",
        CODEX_PROXY_PORT,
    )
    .await
}

async fn codex_poll(Query(query): Params) -> Response {
    poll_status(&CODEX, &query)
}

async fn codex_stop() -> Response {
    stop(&CODEX)
}

async fn chatgpt_start(State(state): State<ApiState>, Query(query): Params) -> Response {
    let oauth_state = param(&query, "state").to_owned();
    let nonce = param(&query, "nonce").to_owned();
    start_proxy(
        &CHATGPT,
        &query,
        CHATGPT_REDIRECT_URI,
        "chatgpt",
        chatgpt_exchange_fn(state, oauth_state),
        Some(chatgpt_reauthorize_fn()),
        &nonce,
        CHATGPT_PROXY_PORT,
    )
    .await
}

async fn chatgpt_poll(Query(query): Params) -> Response {
    poll_status(&CHATGPT, &query)
}

async fn chatgpt_stop() -> Response {
    stop(&CHATGPT)
}
