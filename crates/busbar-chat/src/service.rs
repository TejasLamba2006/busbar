use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use busbar_auth::AuthenticatedApiKey;
use busbar_db::repo::ProviderConnection;
use busbar_executor::{ExecBody, ExecResponse};
use serde_json::{Value, json};
use tracing::Instrument as _;

use crate::{ChatRequest, ChatState};

/// SQLite tier of the Gemini thought-signature store (Go `repo` as `thoughtSignaturePersister`).
struct RepoSignaturePersister(std::sync::Arc<busbar_db::repo::Repo>);

impl RepoSignaturePersister {
    fn row(
        row: busbar_db::repo::ThoughtSignatureRow,
    ) -> busbar_translator::shared::signature_store::PersistedSignature {
        busbar_translator::shared::signature_store::PersistedSignature {
            key: row.key,
            signature: row.signature,
            family: row.family,
            expires_at: row.expires_at,
        }
    }
}

impl busbar_translator::shared::signature_store::SignaturePersister for RepoSignaturePersister {
    fn save(
        &self,
        key: &str,
        signature: &str,
        family: &str,
        expires_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), String> {
        self.0
            .save_thought_signature(key, signature, family, expires_at)
            .map_err(|error| error.to_string())
    }

    fn get(
        &self,
        key: &str,
    ) -> Result<Option<busbar_translator::shared::signature_store::PersistedSignature>, String> {
        self.0
            .get_thought_signature(key)
            .map(|row| row.map(Self::row))
            .map_err(|error| error.to_string())
    }

    fn load(
        &self,
        limit: usize,
    ) -> Result<Vec<busbar_translator::shared::signature_store::PersistedSignature>, String> {
        self.0
            .load_thought_signatures(limit)
            .map(|rows| rows.into_iter().map(Self::row).collect())
            .map_err(|error| error.to_string())
    }

    fn prune(&self, now: chrono::DateTime<chrono::Utc>) -> Result<u64, String> {
        self.0
            .prune_thought_signatures(now)
            .map_err(|error| error.to_string())
    }

    fn trim(&self, keep: usize) -> Result<u64, String> {
        self.0
            .trim_thought_signatures(keep)
            .map_err(|error| error.to_string())
    }
}

/// Go `app/database.go` G26: hydrates thought signatures from SQLite and persists new ones, so a
/// Gemini tool-call signature survives a restart. Call once at boot, after the repo opens.
pub fn attach_signature_persistence(repo: std::sync::Arc<busbar_db::repo::Repo>) {
    busbar_executor::set_thought_signature_persistence(Some(std::sync::Arc::new(
        RepoSignaturePersister(repo),
    )));
}

/// Go `ChatHandler.persistAutoclawCredentials`: AutoClaw rotates its refresh token on every call,
/// so the pair rotated during a request goes back to the connection row.
///
/// The executor reaches the persister through one process-wide slot, so every repo attached in
/// this process is kept and the row goes to the one that holds the connection (a process opens
/// one repo; an embedder or test suite that opens several keeps each working).
struct RepoCredentialPersister;

static CREDENTIAL_REPOS: std::sync::Mutex<Vec<std::sync::Weak<busbar_db::repo::Repo>>> =
    std::sync::Mutex::new(Vec::new());

#[async_trait::async_trait]
impl busbar_executor::CredentialPersister for RepoCredentialPersister {
    async fn persist(
        &self,
        connection_id: &str,
        access_token: &str,
        refresh_token: &str,
    ) -> busbar_core::Result<()> {
        let repos: Vec<_> = CREDENTIAL_REPOS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter_map(std::sync::Weak::upgrade)
            .collect();
        let (id, access, refresh) = (
            connection_id.to_owned(),
            access_token.to_owned(),
            refresh_token.to_owned(),
        );
        tokio::task::spawn_blocking(move || {
            let mut owner = None;
            for repo in repos {
                if let Some(connection) = repo.get_provider_connection_by_id(&id)? {
                    owner = Some((repo, connection));
                    break;
                }
            }
            let (repo, connection) =
                owner.ok_or_else(|| busbar_core::Error::internal(format!("load connection {id}: not found")))?;
            let mut data: serde_json::Map<String, Value> = if connection.data.is_empty() {
                Default::default()
            } else {
                // serde quotes the offending value, which here may be a credential.
                serde_json::from_str(&connection.data).map_err(|_| {
                    busbar_core::Error::internal(format!("decode connection data of {id}"))
                })?
            };
            let credential = data
                .get("apiKey")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let mut parts = credential.splitn(3, '|').skip(1);
            let mut device = parts.next().unwrap_or_default().trim().to_owned();
            let mut app_key = parts.next().unwrap_or_default().trim().to_owned();
            // Older rows stored an access token in apiKey: recover the device id from
            // providerSpecificData and fall back to the client's constant app key.
            if device.is_empty() {
                device = data
                    .get("providerSpecificData")
                    .and_then(|specific| specific.get("deviceId"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
            }
            if app_key.is_empty() {
                app_key = "38d2391985e2369a5fb8227d8e6cd5e5".to_owned();
            }
            // The refreshed token arrives as "Bearer <jwt>"; apiKey stores the bare token.
            let bare = refresh.strip_prefix("Bearer ").unwrap_or(&refresh);
            data.insert("apiKey".into(), Value::String(format!("{bare}|{device}|{app_key}")));
            data.insert("refreshToken".into(), Value::String(bare.to_owned()));
            data.insert("accessToken".into(), Value::String(access));
            repo.update_connection_data(&id, &data)
        })
        .await
        .map_err(|error| busbar_core::Error::internal(error.to_string()))?
    }
}

/// Installs the connection-store write-back for credentials an executor rotates mid-request.
pub fn attach_credential_persistence(repo: std::sync::Arc<busbar_db::repo::Repo>) {
    {
        let mut repos = CREDENTIAL_REPOS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        repos.retain(|held| held.strong_count() > 0);
        repos.push(std::sync::Arc::downgrade(&repo));
    }
    busbar_executor::set_credential_persister(Some(std::sync::Arc::new(RepoCredentialPersister)));
}

pub fn routes() -> Router<ChatState> {
    Router::new()
        .route("/chat/completions", post(chat))
        // Ollama-compatible alias: Go forwards the body to chat completions unchanged.
        .route("/api/chat", post(chat))
        .route("/messages", post(messages))
        .route("/messages/count_tokens", post(count_tokens))
        .route("/responses", post(responses))
        .route("/responses/compact", post(responses_compact))
        .route("/models", get(crate::model_list::models_handler))
        .route("/v1/models", get(crate::model_list::models_handler))
        .route("/api/v1/models", get(crate::model_list::models_handler))
        .route("/api/models", get(crate::model_list::models_handler))
        .route("/models/info", get(crate::model_list::models_info_handler))
        .route(
            "/v1/models/info",
            get(crate::model_list::models_info_handler),
        )
        .route(
            "/api/v1/models/info",
            get(crate::model_list::models_info_handler),
        )
        .route(
            "/api/models/info",
            get(crate::model_list::models_info_handler),
        )
        .route("/models/{*model}", get(model_lookup_route))
        .route("/v1/models/{*model}", get(model_lookup_route))
        .route("/api/v1/models/{*model}", get(model_lookup_route))
        .route("/api/models/{*model}", get(model_lookup_route))
        .route("/me/status", get(crate::me::status_handler))
        .route("/v1/me/status", get(crate::me::status_handler))
        .route("/me/sessions", get(crate::me::sessions_handler))
        .route("/v1/me/sessions", get(crate::me::sessions_handler))
        .route("/changelog", get(changelog))
        .route("/api/changelog", get(changelog))
        .merge(crate::lanes::gemini_http::gemini_routes())
        .merge(crate::lanes::catalog_http::catalog_routes())
}

async fn model_lookup_route(
    state: State<ChatState>,
    Path(model): Path<String>,
    request: axum::extract::Request,
) -> Response {
    // `/models/{kind}` takes any single segment (an unknown kind is an empty list);
    // the `/v1` and `/api` variants only treat the known kind slugs that way.
    if !model.contains('/') && request.uri().path().starts_with("/models/") {
        return crate::model_list::models_by_kind_handler(state, request, model).await;
    }
    crate::model_list::model_lookup_handler(state, request, model).await
}

/// Sends a quota ping directly through one enabled provider connection, below request-key checks.
pub async fn handle_ping(
    state: ChatState,
    provider: String,
    model: String,
    connection_id: String,
    body: Vec<u8>,
) -> Response {
    if connection_id.is_empty() || model.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "missing ping target");
    }
    let body: Value = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "invalid ping body"),
    };
    let connection = state.repo.get_provider_connection_by_id(&connection_id);
    match connection {
        // A client's account is pinged only once the operator has switched it on.
        Ok(Some(connection))
            if connection.provider == provider
                && connection.is_active == 1
                && connection.in_scope(None) => {}
        Ok(_) => return error_response(StatusCode::NOT_FOUND, "ping connection is not enabled"),
        Err(error) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }

    crate::probe::scope(async move {
        let target = crate::ModelTarget {
            provider: provider.clone(),
            model: model.clone(),
            connection_id: connection_id.clone(),
            ..Default::default()
        };
        let request = ChatRequest {
            target,
            body,
            stream: provider == "codex",
            client_format: busbar_core::ClientFormat::Chat,
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            lease: None,
            endpoint: "/chat/completions".into(),
            api_key_id: String::new(),
            key: None,
            key_context_limit: 0,
            session_id: String::new(),
            request_id: String::new(),
            compression: None,
            client_anthropic_beta: String::new(),
            client_anthropic_version: String::new(),
            client_fingerprint: crate::lanes::claude::ClientFingerprint::default(),
            claude_cache_ttl: String::new(),
            model_suffix: busbar_translator::thinking::Suffix::default(),
            provider_preferences: crate::provider_prefs::ProviderPreferences::default(),
            guardrails: crate::lanes::guardrails::RequestGuardrails::default(),
            request_memo: busbar_db::repo::RequestMemo::new(),
            log: crate::usage_log::LogContext::default(),
        };
        let mut options = crate::fallback::WalkOptions {
            member_cap: 1,
            ..Default::default()
        };
        let response = match state.walk_accounts(&request, &provider, &model, &mut options).await {
            Ok(response) => response_to_http(response),
            Err(crate::fallback::WalkEnd::Failure(failure)) => upstream_passthrough(
                failure.status,
                &failure.body,
                Some(crate::retry::client_retry_after(&failure)).filter(|value| !value.is_empty()),
            ),
            Err(crate::fallback::WalkEnd::Error(error)) => {
                error_response(error.status(), &client_message(&error))
            }
        };
        // The quota window only starts once the reply was read to its end.
        let (parts, body) = response.into_parts();
        let mut frames = body.into_data_stream();
        while let Some(frame) = futures::StreamExt::next(&mut frames).await {
            if let Err(error) = frame {
                tracing::warn!(provider = %provider, connection = %connection_id, %error, "auto-ping response drain failed");
                return error_response(StatusCode::BAD_GATEWAY, "auto-ping response drain failed");
            }
        }
        Response::from_parts(parts, Body::empty())
    })
    .await
}

async fn chat(State(state): State<ChatState>, request: axum::extract::Request) -> Response {
    handle_chat(
        state,
        request,
        busbar_core::ClientFormat::Chat,
        "/chat/completions",
    )
    .await
}

async fn messages(State(state): State<ChatState>, request: axum::extract::Request) -> Response {
    handle_chat(state, request, busbar_core::ClientFormat::Claude, "/messages").await
}

async fn responses(State(state): State<ChatState>, request: axum::extract::Request) -> Response {
    crate::responses_usage::sanitize_response(
        handle_chat(
            state,
            request,
            busbar_core::ClientFormat::Responses,
            "/responses",
        )
        .await,
    )
    .await
}

async fn responses_compact(
    State(state): State<ChatState>,
    request: axum::extract::Request,
) -> Response {
    crate::responses_usage::sanitize_response(
        handle_chat(
            state,
            request,
            busbar_core::ClientFormat::Responses,
            "/responses/compact",
        )
        .await,
    )
    .await
}

pub(crate) async fn handle_gemini_chat(
    state: ChatState,
    request: axum::extract::Request,
) -> Response {
    handle_chat(
        state,
        request,
        busbar_core::ClientFormat::Chat,
        "/chat/completions",
    )
    .await
}

fn model_disabled_response(entry: &str) -> Response {
    (
        StatusCode::CONFLICT,
        axum::Json(json!({"error":{"message":format!("Model '{entry}' is disabled"),"type":"model_disabled","code":"model_disabled"}})),
    )
        .into_response()
}

async fn handle_chat(
    state: ChatState,
    request: axum::extract::Request,
    client_format: busbar_core::ClientFormat,
    endpoint: &'static str,
) -> Response {
    let api_key_id = request
        .extensions()
        .get::<AuthenticatedApiKey>()
        .map_or_else(String::new, |key| key.0.id.clone());
    let caller_key = request
        .extensions()
        .get::<AuthenticatedApiKey>()
        .map_or_else(String::new, |key| key.0.key.clone());
    let caller = request
        .extensions()
        .get::<AuthenticatedApiKey>()
        .and_then(|key| crate::budget_gate::Caller::new(&key.0));
    let auth_key = request
        .extensions()
        .get::<AuthenticatedApiKey>()
        .map(|key| key.0.clone());
    let state = state.scoped(auth_key.as_ref());
    let mut request_headers = request.headers().clone();
    let lease = match crate::lanes::lease::request_lease(
        request_headers
            .get(crate::lanes::lease::OWNER_HEADER)
            .and_then(|value| value.to_str().ok()),
        request_headers
            .get(crate::lanes::lease::GENERATION_HEADER)
            .and_then(|value| value.to_str().ok()),
        &api_key_id,
        request
            .extensions()
            .get::<AuthenticatedApiKey>()
            .and_then(|key| key.0.extra.get("metadata")),
    ) {
        Ok(lease) => lease.map(std::sync::Arc::new),
        Err(refusal) => return lease_refusal(refusal),
    };
    let key_context_limit = request
        .extensions()
        .get::<AuthenticatedApiKey>()
        .map_or(0, |key| crate::context_limit::key_context_limit(&key.0));
    let token_saver_bypass = request
        .headers()
        .get(crate::token_saver::BYPASS_HEADER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(crate::token_saver::is_bypass_value);
    let client_anthropic_version = request
        .headers()
        .get("anthropic-version")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let pinned_connection = request
        .headers()
        .get("x-connection-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let client_anthropic_beta = request
        .headers()
        .get("anthropic-beta")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let client_fingerprint =
        crate::lanes::claude::ClientFingerprint::from_headers(request.headers());
    let request_id = request
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    // The memo confines every connection read of this request to the key's own accounts.
    let request_memo = state.request_memo();
    // The body ceiling is the server's MaxBodyByPath middleware (Go `app/handlers.go`); handlers do not re-cap.
    let body_bytes = match axum::body::to_bytes(request.into_body(), usize::MAX).await {
        Ok(bytes) => bytes,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "invalid request body"),
    };
    // One settings read per request: the guardrail switch, the hooks and the token saver share it.
    let settings = state.repo.settings_for_request(&request_memo);
    let (body_bytes, masked) = match crate::lanes::guardrails::scan_inbound(
        &state,
        settings.as_deref(),
        &api_key_id,
        &request_id,
        body_bytes,
    ) {
        Ok(scanned) => scanned,
        Err(refusal) => return refusal,
    };
    let mut body: Value = match serde_json::from_slice(&body_bytes) {
        Ok(body) => body,
        Err(error) => {
            tracing::error!(tag = "chat", %error, "parse JSON failed");
            return error_response(StatusCode::BAD_REQUEST, "invalid JSON body");
        }
    };
    // Go `HandleResponsesCompact`: a compaction marks the body, so a non-object cannot carry it.
    if endpoint == "/responses/compact" && !body.is_object() {
        return error_response(StatusCode::BAD_REQUEST, "invalid JSON body");
    }
    if body_bytes
        .windows(b"template://".len())
        .any(|window| window == b"template://")
        && let Err(message) = crate::prompt_templates::expand(
            &mut body,
            &state.repo,
            crate::prompt_templates::enabled(settings.as_deref()),
        )
    {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"error":{"message":message,"type":"invalid_request_error","code":"invalid_template"}})),
        )
            .into_response();
    }
    if (body_bytes
        .windows(b"tool_calls".len())
        .any(|window| window == b"tool_calls")
        || body_bytes
            .windows(b"tool_use".len())
            .any(|window| window == b"tool_use"))
        && let Some(messages) = body.get("messages").and_then(Value::as_array)
        && let Some(intervention) = busbar_resilience::stalled_tool_loop::inspect_history_turns(
            messages,
            busbar_resilience::stalled_tool_loop::DEFAULT_STALLED_TOOL_LOOP_THRESHOLD,
        )
    {
        tracing::warn!(
            tool = %intervention.tool_name,
            count = intervention.call_count,
            model = %body.get("model").and_then(serde_json::Value::as_str).unwrap_or_default(),
            "stalled tool loop detected"
        );
    }
    let mut provider_preferences = crate::provider_prefs::ProviderPreferences::take(&mut body);
    if provider_preferences.is_active() {
        // Fail closed: an empty map would drop the node namespace and let a steer that excludes a
        // node by its prefix fail open.
        match state.repo.get_provider_node_prefix_map() {
            Ok(prefixes) => provider_preferences.map_node_prefixes(prefixes),
            Err(error) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("provider preferences cannot be enforced: {error}"),
                );
            }
        }
    }
    let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let Some(mut model) = body.get("model").and_then(Value::as_str).map(str::to_owned) else {
        return error_response(StatusCode::BAD_REQUEST, "missing model");
    };
    // Go `validateModelHeaderValue` (`httpguts.ValidHeaderFieldValue`): providers copy the model into
    // header values, and control bytes and DEL are not valid ones.
    if !model
        .bytes()
        .all(|byte| byte == b'\t' || (byte >= 0x20 && byte != 0x7f))
    {
        return error_response(
            StatusCode::BAD_REQUEST,
            "malformed request: model name contains invalid characters",
        );
    }
    if client_format == busbar_core::ClientFormat::Claude
        && let Some(answer) = settings.as_ref().and_then(|settings| {
            crate::classifier_compat::answer(&settings.claude_classifier_compat, &body, &model, stream)
        })
    {
        return answer;
    }
    let mut session_id = request_session_id(&request_headers, &body);
    let tags = crate::budget_gate::effective_tags(&body, caller.as_ref());
    if let Some(refusal) = crate::budget_gate::enforce_tags_and_session_with_memo(
        &state,
        caller.as_ref(),
        &tags,
        &session_id,
        Some(&request_memo),
    ) {
        return refusal;
    }
    if !api_key_id.is_empty() {
        let key = crate::access_policy::KeyRef {
            id: api_key_id.clone(),
            plan_id: None,
        };
        let candidates = crate::resolution::access_candidates_for_request(&state, &model, &request_memo);
        if let Err(denied) = crate::access_policy::check_model_access(
            &state.repo,
            &crate::access_policy::RequestMemos::default(),
            Some(&key),
            &busbar_translator::thinking::strip_suffix(&model),
            &candidates,
        ) {
            return crate::access_policy::access_error_response(&denied);
        }
    }
    if let Some(key) = &auth_key
        && let Err(denied) = crate::key_access::check_requested(&state, &request_memo, key, &model)
    {
        return crate::access_policy::access_error_response(&denied);
    }
    // A Claude Code compaction turn may name a separate compact model (Go `claudeCompactModel`).
    // Both models face the access gate before any dispatch, so a restricted key cannot reach a
    // model through the compaction lane it may not call directly. The header is private to the
    // gateway on every turn, so it comes off the request here.
    if client_format == busbar_core::ClientFormat::Claude {
        let header = |name: &str| {
            request_headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        };
        let compact = crate::lanes::claude::compact_model(
            &header(crate::lanes::claude::COMPACT_MODEL_HEADER),
            &header(crate::lanes::claude::COMPACTION_MARKER_HEADER),
            &header(crate::lanes::claude::REQUEST_CLASS_HEADER),
        );
        request_headers.remove(crate::lanes::claude::COMPACT_MODEL_HEADER);
        if let Some(compact) = compact {
            if !api_key_id.is_empty() {
                let key = crate::access_policy::KeyRef {
                    id: api_key_id.clone(),
                    plan_id: None,
                };
                let candidates =
                    crate::resolution::access_candidates_for_request(&state, &compact, &request_memo);
                if let Err(denied) = crate::access_policy::check_model_access(
                    &state.repo,
                    &crate::access_policy::RequestMemos::default(),
                    Some(&key),
                    &busbar_translator::thinking::strip_suffix(&compact),
                    &candidates,
                ) {
                    return crate::access_policy::access_error_response(&denied);
                }
            }
            if let Some(key) = &auth_key
                && let Err(denied) =
                    crate::key_access::check_requested(&state, &request_memo, key, &compact)
            {
                return crate::access_policy::access_error_response(&denied);
            }
            // The context marker is the client's annotation of its own request, not part of the
            // compact model's id.
            let compact = crate::lanes::claude::strip_context_marker(&compact);
            tracing::info!(tag = "chat", requested = %model, compact = %compact, "claude compaction turn routed to the compact model");
            body["model"] = Value::String(compact.clone());
            model = compact;
        }
    }
    // `webSearchRouteModel` takes over a request that declares a native web search tool. A key
    // that may not call that model keeps its own.
    if let Some(route) = settings.as_ref().and_then(|settings| {
        crate::web_intercept::route_model(&settings.web_search_route_model, &model, &body)
    }) {
        let permitted = (api_key_id.is_empty()
            || crate::access_policy::check_model_access(
                &state.repo,
                &crate::access_policy::RequestMemos::default(),
                Some(&crate::access_policy::KeyRef { id: api_key_id.clone(), plan_id: None }),
                &busbar_translator::thinking::strip_suffix(route),
                &crate::resolution::access_candidates_for_request(&state, route, &request_memo),
            )
            .is_ok())
            && auth_key.as_ref().is_none_or(|key| {
                crate::key_access::check_requested(&state, &request_memo, key, route).is_ok()
            });
        if permitted {
            tracing::info!(tag = "chat", requested = %model, routed = %route, "web search request routed");
            body["model"] = Value::String(route.to_owned());
            model = route.to_owned();
        }
    }
    // Both caches answer before model resolution: a retired model's cached answer is still the
    // answer this client paid for. Only non-streaming `/chat/completions` turns are cacheable.
    // Entries are per key: one key's answer never serves another. A key with a model list or a
    // client account still stays out, because its own entry may outlive what it may use.
    let response_cache = if !stream
        && client_format == busbar_core::ClientFormat::Chat
        && endpoint == "/chat/completions"
        && auth_key.as_ref().is_none_or(|key| !key.has_model_rule())
    {
        let mut scope = provider_preferences.canonical();
        if !api_key_id.is_empty() {
            scope.extend_from_slice(b"\0key:");
            scope.extend_from_slice(api_key_id.as_bytes());
        }
        match crate::lanes::response_cache::ResponseCache::arm(
            &state,
            &request_headers,
            &body,
            &body_bytes,
            &model,
            &session_id,
            scope,
            &request_memo,
        ) {
            Ok(armed) => Some(armed),
            Err(cached) => return *cached,
        }
    } else {
        None
    };
    let resolved = crate::provider_prefs::resolve_model_with_prefs_for_request(
        &state,
        &model,
        &provider_preferences,
        &request_memo,
    );
    // A steer or a pinned account already names where the request goes.
    let failover = (!provider_preferences.is_active() && pinned_connection.is_empty())
        .then(|| {
            crate::resolution::bare_failover(
                &state,
                &request_memo,
                auth_key.as_ref(),
                &api_key_id,
                &model,
                resolved.as_ref().ok(),
            )
        })
        .flatten();
    let mut target = match failover.map_or(resolved, Ok) {
        Ok(target) => target,
        Err(error) => return error_response(error.status(), &client_message(&error)),
    };
    // A client account's own switches also close a single model (a combo skips its disabled
    // members instead). A key without an account has only the switches its session set.
    let client = request_memo.client();
    let own = (client.is_none() && !api_key_id.is_empty())
        .then(|| crate::combo::availability::ComboAvailability::own(&state.repo, &api_key_id))
        .flatten();
    if let Some(own) = &own
        && !target.combo_models.is_empty()
    {
        target.combo_models.retain(|entry| own.is_entry_available(entry));
        if target.combo_models.is_empty() {
            return model_disabled_response(&model);
        }
    }
    let availability = own.or_else(|| {
        client.map(|client| {
            let mut availability =
                crate::combo::availability::ComboAvailability::load(&state.repo, Some(&client));
            availability.provider_active = None;
            availability
        })
    });
    if let Some(availability) = availability
        && target.combo_models.is_empty()
    {
        let entry = format!("{}/{}", target.provider, target.model);
        if !availability.is_entry_available(&entry) {
            return model_disabled_response(&entry);
        }
    }
    if target.provider == "free-pi" && session_id.is_empty() {
        session_id = crate::combo::conversation::conversation_fingerprint(&body);
    }
    if !pinned_connection.is_empty() {
        target.connection_id = pinned_connection;
    }
    if let Some(refusal) = crate::budget_gate::enforce_model_budget_with_memo(
        &state,
        caller.as_ref(),
        &model,
        &target,
        Some(&request_memo),
    ) {
        return refusal;
    }
    if endpoint == "/responses/compact" {
        body["_compact"] = Value::Bool(true);
    }
    // The key's own ceiling is applied once, here, so every attempt (single model, combo member,
    // fusion leg) carries the same trimmed body.
    if key_context_limit > 0 {
        let (window, max_output) =
            crate::context_limit::model_context_limits(&target.provider, &target.model);
        if let Err(error) = crate::context_limit::apply_key_context_limit(
            &mut body,
            key_context_limit,
            window,
            max_output,
        ) {
            return error_response(StatusCode::BAD_REQUEST, &error.to_string());
        }
    }
    let budget_hold = match crate::budget_gate::reserve_with_memo(
        &state,
        caller.as_ref(),
        crate::budget_gate::Reservation {
            body: &body,
            requested: &model,
            target: &target,
            tags: &tags,
            session_id: &session_id,
        },
        Some(&request_memo),
    ) {
        Ok(hold) => hold,
        Err(refusal) => return refusal,
    };
    // The combo's own operator prompt goes in before any member is tried and replaces (does not
    // stack on) the global system prompt.
    let combo_custom_prompt = !target.combo_models.is_empty()
        && state
            .repo
            .get_combo_by_name_for_request(&request_memo, &target.combo_name)
            .ok()
            .flatten()
            .is_some_and(|combo| {
                busbar_tokensaver::prompts::inject_prefix(
                    &mut body,
                    &combo.custom_prompt,
                    client_format == busbar_core::ClientFormat::Claude,
                )
            });
    let mut compression = None;
    let mut claude_cache_ttl = String::new();
    if let Some(settings) = settings.as_ref() {
        claude_cache_ttl = settings.claude_cache_ttl.clone();
        // A key with its own token saver settings gets its own config: the shared one must
        // never hold one key's choices while another request reads it.
        let own = auth_key
            .as_ref()
            .and_then(|key| crate::token_saver::key_settings(settings, key))
            .map(|merged| {
                let config = busbar_tokensaver::TokenSaverConfig::default();
                config.update_from_settings(&crate::token_saver::saver_settings(&merged));
                config
            });
        let token_saver = match &own {
            Some(config) => config,
            None => {
                state
                    .token_saver
                    .update_from_settings(&crate::token_saver::saver_settings(settings));
                &state.token_saver
            }
        };
        state.saver_flags.read().apply(token_saver);
        let outcome = crate::token_saver::apply_token_savers(
            token_saver,
            &mut body,
            crate::token_saver::SaverRequest {
                claude_native: client_format == busbar_core::ClientFormat::Claude,
                bypass: token_saver_bypass,
                provider: &target.provider,
                model: &target.model,
                key_id: &api_key_id,
                session_id: &session_id,
                combo_custom_prompt,
            },
        )
        .await;
        if outcome.saved_tokens > 0 {
            let analytics = outcome.analytics().unwrap_or_default().record(
                &request_id,
                &target.provider,
                &target.model,
                outcome.orig_tokens,
                outcome.orig_tokens - outcome.saved_tokens,
            );
            compression = Some(busbar_db::usage::CompressionAnalyticsRecord {
                request_id: analytics.request_id,
                provider: analytics.provider,
                model: analytics.model,
                mode: crate::token_saver::resolve_compression_mode(token_saver).to_owned(),
                original_tokens: analytics.original_tokens,
                compressed_tokens: analytics.compressed_tokens,
                tokens_saved: outcome.saved_tokens as i64,
                rtk_category_counts: analytics.rtk_category_counts,
                ..busbar_db::usage::CompressionAnalyticsRecord::default()
            });
        }
    }
    let omit = |name: &str| {
        request_headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "true" | "1"))
    };
    let recorder = crate::attempt_recorder::FallbackAttemptRecorder::new();
    if target.combo_models.is_empty() {
        crate::attempt_recorder::record_direct_route_decision(
            Some(&recorder),
            &target.provider,
            &target.model,
        );
    }
    let log = crate::usage_log::LogContext {
        recorder: Some(recorder),
        omit_request: omit("helicone-omit-request"),
        omit_response: omit("helicone-omit-response"),
        caller_key,
        key_id: api_key_id.clone(),
        session_id: session_id.clone(),
        run_tag: request_headers
            .get("x-omniroute-session-id")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned(),
        compression: compression.clone(),
        requested_model: model.clone(),
        tags: tags.join(","),
        charge_session: caller
            .as_ref()
            .is_some_and(crate::budget_gate::Caller::charges_session),
        settings: settings.clone(),
        ..crate::usage_log::LogContext::default()
    };
    let guardrails = crate::lanes::guardrails::RequestGuardrails::resolve(
        &state,
        settings.as_deref(),
        &api_key_id,
        &model,
        &request_id,
        body.get("response_format")
            .is_some()
            .then_some(&body_bytes[..]),
        masked,
    );
    let request = ChatRequest {
        key: auth_key.clone().map(std::sync::Arc::new),
        request_memo,
        model_suffix: busbar_translator::thinking::parse_suffix(&model)
            .1
            .unwrap_or_default(),
        target: target.clone(),
        body,
        stream,
        client_format,
        stream_recovery_enabled: settings
            .as_ref()
            .is_some_and(|settings| settings.stream_recovery_enabled),
        stream_length_continuation_enabled: settings
            .as_ref()
            .is_some_and(|settings| settings.stream_length_continuation_enabled),
        lease,
        endpoint: endpoint.into(),
        api_key_id,
        key_context_limit,
        session_id,
        request_id,
        compression,
        client_anthropic_beta,
        client_anthropic_version,
        client_fingerprint,
        claude_cache_ttl,
        provider_preferences,
        guardrails,
        log,
    };
    // The operator's end-to-end bound cuts a hung upstream with a gateway 504; dropping the
    // dispatch future means nothing after the upstream wait runs, so no account is parked.
    let total_request_timeout = settings
        .as_ref()
        .map(|settings| settings.total_request_timeout_ms)
        .filter(|milliseconds| *milliseconds > 0)
        .map(|milliseconds| std::time::Duration::from_millis(milliseconds as u64));
    let response = match total_request_timeout {
        Some(bound) => tokio::time::timeout(bound, dispatch(state, request))
            .await
            .unwrap_or_else(|_| crate::deadline::total_request_timeout_response()),
        None => dispatch(state, request).await,
    };
    // A streamed turn outlives this call: its hold goes when the body ends.
    let response = match budget_hold {
        Some(hold) if stream => crate::budget_gate::hold_until_body_ends(response, hold),
        _ => response,
    };
    match response_cache {
        Some(cache) => cache.capture(response).await,
        None => response,
    }
}

/// Go `handlerutil.ExtractSessionID`, then `claudeSessionIDFromBody` (`metadata.session_id`
/// beats the Claude Code `metadata.user_id` shape).
fn inject_jailbreak(
    body: &mut Value,
    document: &busbar_db::repo::JailbreakDoc,
    client_format: busbar_core::ClientFormat,
) {
    match document.mode.as_str() {
        "chat" => {
            if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
                messages.push(json!({"role":"user","content":document.prompt}));
            } else if let Some(input) = body.get_mut("input") {
                match input {
                    Value::String(previous) => {
                        *input = json!([
                            {"type":"message","role":"user","content":previous},
                            {"type":"message","role":"user","content":document.prompt}
                        ]);
                    }
                    Value::Array(items) => items.push(json!({
                        "type":"message","role":"user","content":document.prompt
                    })),
                    _ => {}
                }
            }
        }
        _ if document.position == "append" => {
            if let Some(instructions) = body
                .get("instructions")
                .and_then(Value::as_str)
                .map(str::to_owned)
            {
                body["instructions"] =
                    Value::String(format!("{instructions}\n\n{}", document.prompt));
            } else if let Some(system) = body.get_mut("system") {
                match system {
                    Value::String(current) => {
                        *current = format!("{current}\n\n{}", document.prompt);
                    }
                    Value::Array(blocks) => {
                        blocks.push(json!({"type":"text","text":document.prompt}));
                    }
                    _ => {}
                }
            } else if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
                messages.push(json!({"role":"system","content":document.prompt}));
            }
        }
        _ => {
            if client_format == busbar_core::ClientFormat::Claude {
                let Value::Object(body) = body else {
                    return;
                };
                let system = body
                    .entry("system")
                    .or_insert_with(|| Value::String(String::new()));
                match system {
                    Value::String(current) => {
                        *current = if current.is_empty() {
                            document.prompt.clone()
                        } else {
                            format!("{}\n\n{current}", document.prompt)
                        };
                    }
                    Value::Array(blocks) => {
                        blocks.insert(0, json!({"type":"text","text":document.prompt}));
                    }
                    _ => {}
                }
            } else if let Some(instructions) = body
                .get("instructions")
                .and_then(Value::as_str)
                .map(str::to_owned)
            {
                body["instructions"] =
                    Value::String(format!("{}\n\n{instructions}", document.prompt));
            } else if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
                messages.insert(0, json!({"role":"system","content":document.prompt}));
            } else if let Some(input) = body.get_mut("input").and_then(Value::as_array_mut) {
                input.insert(
                    0,
                    json!({"type":"message","role":"system","content":document.prompt}),
                );
            } else if body.get("input").is_some() {
                body["instructions"] = Value::String(document.prompt.clone());
            }
        }
    }
}
fn request_session_id(headers: &axum::http::HeaderMap, body: &Value) -> String {
    const KEYS: [&str; 8] = [
        "x-claude-code-session-id",
        "x-session-id",
        "session-id",
        "session_id",
        "x-amp-thread-id",
        "x-opencode-session",
        "x-opencode-session-id",
        "x-session-affinity",
    ];
    if let Some(found) = KEYS
        .iter()
        .filter_map(|key| headers.get(*key).and_then(|value| value.to_str().ok()))
        .map(str::trim)
        .find(|value| !value.is_empty())
    {
        return found.to_owned();
    }
    let Some(metadata) = body.get("metadata") else {
        return String::new();
    };
    match metadata.get("session_id").and_then(Value::as_str) {
        Some(session) if !session.is_empty() => session.to_owned(),
        _ => crate::lanes::claude::extract_session_id_from_user_id(
            metadata
                .get("user_id")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        ),
    }
}

/// Whether a `prefix/model` combo seat dispatches through a custom provider node.
fn is_custom_node_seat(state: &ChatState, entry: &str) -> bool {
    let Some((prefix, _)) = entry.split_once('/') else {
        return false;
    };
    prefix.starts_with("openai-compatible-")
        || prefix.starts_with("anthropic-compatible-")
        || prefix.starts_with("custom-embedding-")
        || state
            .repo
            .get_provider_node_by_prefix(prefix.trim())
            .is_ok_and(|node| node.is_some())
}

async fn dispatch(state: ChatState, request: ChatRequest) -> Response {
    let guard = request.lease.clone().map(crate::lanes::lease::Guard::new);
    // Boxed: dispatch_inner's state machine is ~118 KB, and unboxed it is copied into every
    // caller's poll frame, which overflowed a 2 MB test or worker stack in debug builds.
    let response = Box::pin(dispatch_inner(state, request)).await;
    match guard {
        Some(guard) => hold_lease_for_body(response, guard),
        None => response,
    }
}

/// Whether the key's Busbar model list grants a model or combo the gateway picks on its own (a
/// judge or router model, a fallback combo). A key without a list may use anything, as before.
/// The key is read on first use, so a combo without such settings pays nothing.
fn key_may_pick_listed<'a>(
    state: &'a ChatState,
    request: &'a ChatRequest,
) -> impl Fn(&str) -> bool + 'a {
    let listed = std::cell::OnceCell::new();
    move |entry: &str| {
        let access = listed.get_or_init(|| {
            if let Some(key) = &request.key {
                return crate::key_access::Access::open(state, &request.request_memo, key);
            }
            if request.api_key_id.is_empty() {
                return Ok(None);
            }
            crate::key_access::Access::open_by_id(
                state,
                &request.request_memo,
                &request.api_key_id,
            )
        });
        match access {
            Ok(None) => true,
            Ok(Some(access)) => access.allows_entry(entry),
            Err(_) => false,
        }
    }
}

/// [`key_may_pick_listed`] and the key's native allowlist: what a capacity adapter's pool may
/// add.
fn key_may_pick<'a>(state: &'a ChatState, request: &'a ChatRequest) -> impl Fn(&str) -> bool + 'a {
    let patterns = std::cell::OnceCell::new();
    let listed = key_may_pick_listed(state, request);
    move |entry: &str| {
        let patterns = patterns.get_or_init(|| {
            crate::access_policy::allowed_model_patterns(&state.repo, &request.api_key_id)
        });
        crate::lanes::access::model_allowed(
            patterns,
            &crate::resolution::access_candidates(state, entry),
        ) && listed(entry)
    }
}

/// Go `applyCapacityAdapter`: prepends the capacity-adapter pool models when none of `members`
/// can serve the request, with the strategy that governs the result. `None` when the settings
/// row cannot be read.
fn adapt_members(
    state: &ChatState,
    request: &ChatRequest,
    members: &[String],
) -> Option<(Vec<String>, String)> {
    let raw_settings = Value::Object(
        state
            .repo
            .settings_raw_for_request(&request.request_memo)
            .ok()?
            .into_iter()
            .collect(),
    );
    // A pool member the caller's key may not use must not enter through the back door.
    let allowed = key_may_pick(state, request);
    Some(
        crate::combo::capability::capacity_adapter_for_settings_with(
            members,
            &request.body,
            &raw_settings,
            Some(&allowed),
            &|entry| is_custom_node_seat(state, entry),
        ),
    )
}

/// Go `AugmentModelsWithCapacityAdapter` for a single model (chat.go "capacity adapter
/// auto-switch"): a plain model that cannot serve the request's media becomes a one-off combo
/// led by the capable pool models.
fn adapt_single_model(state: &ChatState, request: &mut ChatRequest) {
    let needs = crate::combo::capability::required_capabilities(&request.body);
    if !(needs.vision || needs.pdf || needs.audio_input || needs.video_input) {
        return;
    }
    let entry = format!("{}/{}", request.target.provider, request.target.model);
    let Some((adapted, strategy)) = adapt_members(state, request, std::slice::from_ref(&entry))
    else {
        return;
    };
    if adapted.len() < 2 {
        return;
    }
    request.target.combo_name = request
        .body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(&entry)
        .to_owned();
    request.target.combo_models = adapted;
    request.target.strategy = strategy;
}

/// Go `stripLegacyMedia`: media from old turns no candidate can serve is dropped rather than
/// letting a text-only upstream reject the whole conversation.
fn strip_legacy_media(state: &ChatState, request: &mut ChatRequest, candidates: &[String]) {
    crate::combo::legacy_media::maybe_strip_legacy_media(&mut request.body, candidates, &|entry| {
        is_custom_node_seat(state, entry)
    });
}

async fn dispatch_inner(state: ChatState, mut request: ChatRequest) -> Response {
    // Go `handleAccountFallback`: strict upstreams answer 400 to a tool call or tool turn
    // without an id.
    crate::tool_history::repair_tool_call_ids(&mut request.body);
    if request.target.combo_models.is_empty() {
        adapt_single_model(&state, &mut request);
    }
    if !request.target.combo_models.is_empty() {
        let name = request.target.combo_name.clone();
        let mut strategy = state
            .repo
            .settings_for_request(&request.request_memo)
            .and_then(|settings| settings.combo_strategies.get(&name).cloned())
            .unwrap_or_else(|| busbar_db::settings::ComboStrategy {
                strategy: request.target.strategy.clone(),
                ..busbar_db::settings::ComboStrategy::default()
            });
        let mut members = request.target.combo_models.clone();
        let use_fusion = strategy.strategy == "fusion";
        let judge_model = strategy.judge_model.clone();
        let intent_model =
            busbar_db::settings::parse_router_models(&strategy.router_model)
                .first()
                .copied()
                .unwrap_or(strategy.intent_model.as_str());
        // A model the combo's settings name (judge, intent, router) or a fallback combo is used
        // only when it is one of the members or the key's Busbar model list grants it. A key
        // without such a list is not asked.
        let (judge_usable, intent_usable, router_usable, refused_fallbacks, refused_routers) = {
            let may_use = key_may_pick_listed(&state, &request);
            let usable = |model: &str, members: &[String]| {
                model.trim().is_empty()
                    || members.iter().any(|member| member == model)
                    || may_use(model)
            };
            let routers_usable = |configured: &str, members: &[String]| {
                crate::smart_router::router_models(configured)
                    .iter()
                    .all(|router| usable(router, members))
            };
            let settings = state.repo.settings_for_request(&request.request_memo);
            let lists_models = request
                .key
                .as_ref()
                .map_or(!request.api_key_id.is_empty(), |key| key.model_access().is_some());
            let reachable = settings
                .as_ref()
                .filter(|_| lists_models)
                .map(|settings| crate::combo::fallback_combos::reachable_fallbacks(settings, &name))
                .unwrap_or_default();
            let refused_fallbacks = reachable
                .iter()
                .filter(|fallback| !may_use(fallback))
                .cloned()
                .collect::<std::collections::HashSet<_>>();
            // Each fallback combo that orders its members with a router model asks for the same
            // permission its own router model needs.
            let refused_routers = reachable
                .iter()
                .filter(|fallback| !refused_fallbacks.contains(*fallback))
                .filter(|fallback| {
                    let configured = settings
                        .as_ref()
                        .and_then(|settings| settings.combo_strategies.get(*fallback));
                    let Ok(Some(combo)) = state.repo.get_combo_by_name(fallback) else {
                        return false;
                    };
                    let kind = configured.map_or_else(
                        || {
                            combo
                                .extra
                                .get("strategy")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                        },
                        |configured| configured.strategy.as_str(),
                    );
                    kind == "smart"
                        && !routers_usable(
                            configured.map_or("", |configured| configured.router_model.as_str()),
                            &crate::combo::fallback_combos::member_names(&combo.models),
                        )
                })
                .cloned()
                .collect::<std::collections::HashSet<_>>();
            (
                usable(&judge_model, &members),
                usable(intent_model, &members),
                strategy.strategy != "smart"
                    || routers_usable(&strategy.router_model, &members),
                refused_fallbacks,
                refused_routers,
            )
        };
        if intent_usable
            && !intent_model.trim().is_empty()
            && !strategy.intent_vocabulary.trim().is_empty()
        {
            let vocabulary = crate::combo::intent::intent_vocabulary(&strategy.intent_vocabulary);
            if let Ok(labels) =
                crate::combo::intent::labels_from_members_json(&strategy.intent_members)
            {
                let (routed, _) = crate::combo::intent::route_by_intent(
                    &ComboAttempt::new(state.clone(), request.clone()),
                    &members,
                    &request.body,
                    intent_model,
                    &vocabulary,
                    &labels,
                    request.client_format,
                )
                .await;
                members = routed;
            }
        }
        // Go hands the fusion panel the combo's own models, never the augmented list: an adapter
        // model is a serial fallback, and adding one would change the panel.
        if !use_fusion
            && let Some((adapted, adapter_strategy)) = adapt_members(&state, &request, &members)
        {
            members = adapted;
            if strategy.strategy.is_empty() || strategy.strategy == "fallback" {
                strategy.strategy = adapter_strategy;
            }
        }
        // The fusion panel gets the history as the client sent it.
        if !use_fusion {
            strip_legacy_media(&state, &mut request, &members);
        }
        if use_fusion {
            members = crate::combo::availability::ComboAvailability::load(
                &state.repo,
                request.request_memo.client().as_ref(),
            )
            .filter_models(&members)
            .0;
            if members.is_empty() {
                return combo_error_response(
                    &busbar_core::Error::Upstream {
                        status: 503,
                        body: crate::combo::availability::ALL_UNAVAILABLE_BODY.into(),
                    },
                    request.stream,
                );
            }
        }
        let fallback_status_codes = state
            .repo
            .combo_fallback_status_codes_by_name(&name)
            .map_or_else(
                |_| busbar_providers::errors::RETRYABLE_STATUS_CODES.to_vec(),
                |raw| busbar_providers::errors::fallback_trigger_set(&raw),
            );
        let model_prices = members
            .iter()
            .filter_map(|member| {
                let (provider, model) = member.split_once('/')?;
                let pricing = busbar_policy::pricing::get_pricing_for_model(provider, model)?;
                Some((
                    member.clone(),
                    crate::combo::cascade::ModelPrice {
                        input_per_million: pricing.input_per_1m,
                        output_per_million: pricing.output_per_1m,
                    },
                ))
            })
            .collect();
        let combo_request = crate::combo::dispatch::ComboRequest {
            name: name.clone(),
            members: members.clone(),
            strategy: strategy.clone(),
            body: request.body.clone(),
            stream: request.stream,
            client_format: request.client_format,
            conversation: if crate::combo::conversation::binds_conversation(&members) {
                crate::combo::conversation::conversation_fingerprint(&request.body)
            } else {
                String::new()
            },
            new_turn: crate::combo::conversation::detect_new_turn(&request.body),
            fallback_status_codes,
            model_prices,
            custom_seats: members
                .iter()
                .filter(|member| is_custom_node_seat(&state, member))
                .cloned()
                .collect(),
            provider_preferences: request.provider_preferences.clone(),
            // The router model is asked through the operator's connections, which a client's
            // request must never spend; its smart combos keep their stored order.
            smart_router: (request.request_memo.client().is_none() && router_usable)
                .then(|| state.clone()),
            refused_fallbacks,
            refused_routers,
            client: request.request_memo.client(),
            session_id: request.session_id.clone(),
            recorder: request.log.recorder.clone(),
        };
        let attempt = ComboAttempt::new(state.clone(), request.clone());
        let conversation = if crate::combo::conversation::binds_conversation(&members) {
            crate::combo::conversation::conversation_fingerprint(&request.body)
        } else {
            String::new()
        };
        if strategy.strategy == "hedge"
            && members.len() >= 2
            && request.stream
            && crate::combo::hedge::hedge_arms(
                true,
                true,
                std::time::Duration::from_secs(60),
                crate::combo::hedge::HEDGE_DELAY,
            )
        {
            let (model, response) = match Box::pin(crate::combo::hedge::race_first_bytes(
                &attempt,
                &members[0],
                &members[1],
                request.body.clone(),
                true,
                request.client_format,
                crate::combo::hedge::HEDGE_DELAY,
                std::time::Duration::from_secs(60),
            ))
            .await
            {
                Ok(result) => result,
                Err(error) => return combo_error_response(&error, request.stream),
            };
            state.combo.record_success(&name, &conversation, &model);
            return response_to_http(response);
        }
        if use_fusion {
            let judge_model = if judge_model.trim().is_empty() || !judge_usable {
                members.first().map(String::as_str).unwrap_or("")
            } else {
                judge_model.as_str()
            };
            let tuning = crate::combo::fusion::FusionTuning {
                min_panel: usize::try_from(
                    strategy.confidence_threshold.unwrap_or(2.0).ceil() as i64
                )
                .unwrap_or(2),
                straggler_grace: std::time::Duration::from_millis(
                    strategy.first_token_grace_ms.unwrap_or(8_000).max(0) as u64,
                ),
                panel_hard_timeout: if strategy.first_token_timeout_ms > 0 {
                    std::time::Duration::from_millis(strategy.first_token_timeout_ms as u64)
                } else {
                    std::time::Duration::from_secs(90)
                },
            };
            return match crate::combo::fusion::fusion_with_tuning(
                &attempt,
                &request,
                &members,
                judge_model,
                tuning,
            )
            .await
            {
                Ok(response) => response_to_http(response),
                Err(error) => combo_error_response(&error, request.stream),
            };
        }
        return match crate::combo::fallback_combos::fallback_chain(
            &attempt,
            &state.combo,
            &state.repo,
            combo_request,
        )
        .await
        {
            Ok(result) => {
                state
                    .combo
                    .record_success(&name, &conversation, &result.model);
                response_to_http(result.response)
            }
            Err(error) => combo_error_response(&error, request.stream),
        };
    }
    let provider = request.target.provider.clone();
    let model = request.target.model.clone();
    strip_legacy_media(&state, &mut request, &[format!("{provider}/{model}")]);
    let mut options = crate::fallback::WalkOptions::default();
    match state
        .walk_accounts(&request, &provider, &model, &mut options)
        .await
    {
        Ok(response) => response_to_http(response),
        Err(crate::fallback::WalkEnd::Failure(failure)) => upstream_passthrough(
            failure.status,
            &failure.body,
            Some(crate::retry::client_retry_after(&failure)).filter(|value| !value.is_empty()),
        ),
        Err(crate::fallback::WalkEnd::Error(error)) => {
            error_response(error.status(), &client_message(&error))
        }
    }
}

/// Forwards an upstream failure as the client's answer: its status and body, JSON content type,
/// and the Retry-After a caller needs to know when to come back.
fn upstream_passthrough(status: u16, body: &[u8], retry_after: Option<String>) -> Response {
    let mut response = Response::new(Body::from(body.to_vec()));
    *response.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json"),
    );
    if let Some(value) =
        retry_after.and_then(|value| axum::http::HeaderValue::from_str(&value).ok())
    {
        response
            .headers_mut()
            .insert(axum::http::header::RETRY_AFTER, value);
    }
    response
}

/// The client answer for a combo that ended in `error`: an upstream failure is forwarded as the
/// pass loop shaped it (its published `retry_after` becomes the Retry-After header); anything
/// else is a gateway 502.
fn combo_error_response(error: &busbar_core::Error, stream: bool) -> Response {
    if stream && let busbar_core::Error::Upstream { status, body } = error {
        let message = serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|value| {
                value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| body.clone());
        let frame = format!(
            "data: {}\n\n",
            json!({"error":{"message":message,"type":"upstream_error","code":status}})
        );
        let mut response = upstream_passthrough(*status, frame.as_bytes(), None);
        response.headers_mut().insert(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("text/event-stream"),
        );
        return response;
    }
    match error {
        busbar_core::Error::Upstream { status, body } => {
            let retry_after = serde_json::from_str::<Value>(body)
                .ok()
                .and_then(|value| value.pointer("/error/retry_after").and_then(Value::as_i64))
                .map(|seconds| seconds.to_string());
            upstream_passthrough(*status, body.as_bytes(), retry_after)
        }
        other => error_response(other.status(), &client_message(other)),
    }
}

#[derive(Clone)]
pub(crate) struct ComboAttempt {
    state: ChatState,
    request: ChatRequest,
    /// Connections that failed with a retryable status this request: the remaining combo members
    /// must not re-select them (same account, same quota).
    excluded: std::sync::Arc<parking_lot::Mutex<Vec<String>>>,
}

impl ComboAttempt {
    fn new(state: ChatState, request: ChatRequest) -> Self {
        Self {
            state,
            request,
            excluded: Default::default(),
        }
    }
}

#[async_trait::async_trait]
impl crate::ModelAttempt for ComboAttempt {
    fn reset_pass(&self) {
        self.excluded.lock().clear();
    }

    fn member_sendable(&self, model: &str) -> bool {
        let (prefix, bare) = model.split_once('/').unwrap_or(("", model));
        let target = crate::resolution::resolve_model_for_request(&self.state, model, &self.request.request_memo).ok();
        let (provider, model) = target.as_ref().map_or(
            (busbar_providers::models::resolve_provider_alias(prefix), bare),
            |target| (target.provider.as_str(), target.model.as_str()),
        );
        // Go `comboEntrySendable`: a pair out of rotation sends nothing (a probe reports it live).
        if !crate::probe::is_probe()
            && !busbar_resilience::modelbreaker::breaker_for(provider, model, Default::default())
                .allow()
        {
            return false;
        }
        let Ok(connections) = self.state.repo.provider_connections_for_request(
            &self.request.request_memo,
            provider,
            true,
        ) else {
            return true;
        };
        if connections.is_empty() {
            return busbar_providers::registry::get(provider).is_some_and(|config| {
                config.no_auth || config.default_api_key.is_some_and(|key| !key.is_empty())
            });
        }
        let excluded = self.excluded.lock();
        connections.iter().any(|connection| {
            !excluded.contains(&connection.id)
                && !crate::connections::connection_model_blocked(connection, provider, model)
                && !crate::connections::account_park_blocked(connection)
                    .is_some_and(|until| until > chrono::Utc::now())
        })
    }

    fn record_model_failure(&self, model: &str, failure: &crate::retry::UpstreamFailure) {
        if crate::opencode_closure::is_closure_failure(failure)
            || busbar_providers::errors::is_transient_drop(failure.status, &failure.body)
        {
            return;
        }
        let (prefix, bare) = model.split_once('/').unwrap_or(("", model));
        let target = crate::resolution::resolve_model_for_request(&self.state, model, &self.request.request_memo).ok();
        let (provider, model) = target.as_ref().map_or(
            (busbar_providers::models::resolve_provider_alias(prefix), bare),
            |target| (target.provider.as_str(), target.model.as_str()),
        );
        if !self.state.repo.provider_available_for_request(
            &self.request.request_memo,
            provider,
            model,
        ) {
            return;
        }
        let Ok(connections) = self.state.repo.provider_connections_for_request(
            &self.request.request_memo,
            provider,
            true,
        ) else {
            return;
        };
        let claude_parking = crate::lanes::claude::parking_for(
            provider,
            failure.status,
            &crate::retry::extract_error_text(&failure.body),
            &failure.headers,
        );
        if claude_parking == crate::lanes::claude::ClaudeParking::Spare {
            return;
        }
        for connection in connections {
            if crate::connections::connection_model_blocked(&connection, provider, model) {
                continue;
            }
            let backoff = serde_json::from_str::<Value>(&connection.data)
                .ok()
                .and_then(|value| value.get("backoffLevel").and_then(Value::as_i64))
                .unwrap_or(0)
                .clamp(0, 15) as u32;
            let classification = busbar_providers::errors::classify_error_for_provider(
                failure.status,
                &crate::retry::extract_error_text(&failure.body),
                backoff,
                provider,
                Some(&failure.body),
            );
            if classification.cooldown_ms > 0 {
                let mut seconds = crate::retry::retryable_cooldown_sec(
                    failure.status,
                    std::time::Duration::from_millis(classification.cooldown_ms),
                    Some(failure),
                    provider,
                );
                if let crate::lanes::claude::ClaudeParking::ParkSeconds(exact) = claude_parking {
                    seconds = exact;
                }
                let lock = crate::connections::canonical_lock_model(provider, model);
                let _ = self.state.repo.lock_connection_model(
                    &connection.id,
                    &lock,
                    seconds,
                    i64::from(classification.new_backoff_level),
                );
                if lock != model {
                    let _ = self.state.repo.lock_connection_model(
                        &connection.id,
                        model,
                        seconds,
                        i64::from(classification.new_backoff_level),
                    );
                }
            }
            let _ = self.state.repo.record_connection_scoped_error(
                &connection.id,
                model,
                "chat",
                i64::from(failure.status),
                &crate::retry::extract_error_text(&failure.body),
                i64::from(classification.new_backoff_level),
            );
        }
    }

    async fn attempt(&self, request: crate::AttemptRequest) -> busbar_core::Result<ExecResponse> {
        // A member spelled with a node prefix or provider alias resolves like a direct request.
        let resolved = crate::resolution::resolve_model_for_request(&self.state, &request.model, &self.request.request_memo)
            .ok()
            .filter(|target| target.combo_models.is_empty() && request.model.contains('/'));
        let target = match resolved {
            Some(resolved) => crate::model::ModelTarget {
                provider: resolved.provider,
                model: resolved.model,
                connection_id: resolved.connection_id,
                ..self.request.target.clone()
            },
            None => {
                let (provider, model) = request
                    .model
                    .split_once('/')
                    .unwrap_or((&self.request.target.provider, request.model.as_str()));
                crate::model::ModelTarget {
                    provider: provider.into(),
                    model: busbar_translator::thinking::strip_suffix(model),
                    ..self.request.target.clone()
                }
            }
        };
        let (provider, model) = (target.provider.clone(), target.model.clone());
        let (provider, model) = (provider.as_str(), model.as_str());
        // A member whose every account is locked for this model is skipped, probe or not.
        if !self.state.repo.provider_available_for_request(
            &self.request.request_memo,
            provider,
            model,
        ) {
            return Err(busbar_core::Error::Upstream {
                status: 429,
                body: r#"{"error":{"message":"all connections for this provider are rate-limited","type":"rate_limit_error","code":429}}"#.into(),
            });
        }
        let is_combo = !self.request.target.combo_models.is_empty();
        // A request-level suffix outranks the member's own (Go carries it on the context).
        let member = busbar_translator::thinking::parse_suffix(&request.model)
            .1
            .unwrap_or_default();
        let requested = self.request.model_suffix.clone();
        let chat_request = ChatRequest {
            model_suffix: busbar_translator::thinking::Suffix {
                intent: requested.intent.or(member.intent),
                tier: requested.tier.or(member.tier),
            },
            target,
            body: request.body,
            stream: request.stream,
            client_format: request.client_format,
            ..self.request.clone()
        };
        let request_model = request.model.clone();
        let settings = self
            .state
            .repo
            .settings_for_request(&self.request.request_memo);
        let member_cap =
            busbar_db::repo::combo_member_attempt_cap_for(settings.as_deref(), provider) as usize;
        let mut options = crate::fallback::WalkOptions {
            exclude: self.excluded.lock().clone(),
            member_cap,
            select: crate::connections::SelectCtx {
                session_id: self.request.session_id.clone(),
                ..Default::default()
            },
        };
        let result = self
            .state
            .walk_accounts(&chat_request, provider, model, &mut options)
            .await;
        *self.excluded.lock() = options.exclude;
        if let Err(crate::fallback::WalkEnd::Failure(failure)) = &result
            && is_combo
            && matches!(failure.status, 502..=504)
            && !failure.local
            // A policy verdict is the request's, not the account's.
            && !crate::lanes::guardrails::is_terminal(&failure.headers)
            // A flaky 200 is the answer's fault, not the account's (Go: ZeroContentError continues).
            && !busbar_executor::is_flaky_failure(failure.status, &failure.body)
            && !busbar_providers::errors::is_transient_drop(failure.status, &failure.body)
            && let Ok(target) = crate::resolution::resolve_model_for_request(&self.state, &request_model, &self.request.request_memo)
            && let Ok(connections) = self.state.repo.provider_connections_for_request(
                &self.request.request_memo,
                &target.provider,
                true,
            )
        {
            for connection in connections {
                if crate::connections::connection_model_blocked(
                    &connection,
                    &target.provider,
                    &target.model,
                ) {
                    continue;
                }
                let text = crate::retry::extract_error_text(&failure.body);
                let claude_parking = crate::lanes::claude::parking_for(
                    &target.provider,
                    failure.status,
                    &text,
                    &failure.headers,
                );
                if claude_parking == crate::lanes::claude::ClaudeParking::Spare {
                    continue;
                }
                let level = serde_json::from_str::<Value>(&connection.data)
                    .ok()
                    .and_then(|value| value.get("backoffLevel").and_then(Value::as_i64))
                    .unwrap_or(0)
                    .clamp(0, 15) as u32;
                let classification = busbar_providers::errors::classify_error_for_provider(
                    failure.status,
                    &text,
                    level,
                    &target.provider,
                    Some(&failure.body),
                );
                if classification.cooldown_ms > 0 {
                    let mut seconds = crate::retry::retryable_cooldown_sec(
                        failure.status,
                        std::time::Duration::from_millis(classification.cooldown_ms),
                        Some(failure),
                        &target.provider,
                    );
                    if let crate::lanes::claude::ClaudeParking::ParkSeconds(exact) = claude_parking
                    {
                        seconds = exact;
                    }
                    let lock =
                        crate::connections::canonical_lock_model(&target.provider, &target.model);
                    let _ = self.state.repo.lock_connection_model(
                        &connection.id,
                        &lock,
                        seconds,
                        i64::from(classification.new_backoff_level),
                    );
                    if lock != target.model {
                        let _ = self.state.repo.lock_connection_model(
                            &connection.id,
                            &target.model,
                            seconds,
                            i64::from(classification.new_backoff_level),
                        );
                    }
                }
                let _ = self.state.repo.record_connection_scoped_error(
                    &connection.id,
                    &target.model,
                    "chat",
                    i64::from(failure.status),
                    &text,
                    i64::from(classification.new_backoff_level),
                );
            }
        }
        match result {
            Ok(response) => Ok(response),
            // The failing answer travels whole so the pass loop can read its headers.
            Err(crate::fallback::WalkEnd::Failure(failure)) => {
                Ok(crate::fallback::failure_response(&failure))
            }
            Err(crate::fallback::WalkEnd::Error(error)) => Err(error),
        }
    }
}

/// Message text of a dial failure as the combo and client paths report it.
pub(crate) fn client_message_of(error: &busbar_core::Error) -> String {
    client_message(error)
}

/// Sends the request through one connection: token refresh, one forced refresh on a rejected
/// OAuth credential, then success bookkeeping (model unlock, outbound guardrails, usage row).
pub(crate) async fn dial_connection_inner(
    state: &ChatState,
    request: &ChatRequest,
    provider: &str,
    model: &str,
    connection: ProviderConnection,
) -> busbar_core::Result<ExecResponse> {
    let node = provider_node_route(state, provider)?;
    // Boxed here and below: steps few requests need, whose room each request would hold until its end.
    let connection = Box::pin(refresh_expiring_connection(state, connection)).await;
    // The wire model is the resolved id, never the client's alias or prefixed spelling.
    let mut body = request.body.clone();
    if let Some(object) = body.as_object_mut() {
        object.insert("model".into(), Value::String(model.to_owned()));
    }
    let provider_model = format!("{provider}/{model}");
    let jailbreak_ids = [
        request.log.requested_model.as_str(),
        provider_model.as_str(),
        model,
    ];
    // Go `resolveJailbreak`: one ordered resolution, the exclude lists included, for keyed and
    // keyless callers alike.
    let document = state
        .repo
        .resolve_jailbreak_doc(&request.api_key_id, &jailbreak_ids)
        .ok()
        .flatten();
    let mut gemini_safety = false;
    if let Some(document) = document.filter(|document| !document.prompt.is_empty()) {
        gemini_safety = document.gemini_safety;
        inject_jailbreak(&mut body, &document, request.client_format);
        if !crate::probe::is_probe() {
            let _ = state.repo.record_jailbreak_usage(&document.id);
        }
    }
    // Native web search and fetch, for an upstream that cannot run them.
    let web_plan = state
        .repo
        .settings_for_request(&request.request_memo)
        .filter(|_| !crate::probe::is_probe())
        .and_then(|settings| {
            crate::web_intercept::prepare(&mut body, request.client_format, provider, &settings)
        });
    let mut usage_log = crate::usage_capture::AttemptLog::new(
        state,
        request,
        &connection,
        provider,
        model,
        body.clone(),
        connection_credential(&connection),
    );
    // Operator pre-call hooks: the last look at the body before anything is dialed, per attempt.
    // A verdict ends the turn with the upstream never exercised.
    if let Err(refusal) = request.guardrails.pre_call(state, model, &mut body).await {
        let refusal = refusal.into_response();
        usage_log.failed_response(&refusal);
        return Ok(refusal);
    }
    let egress = match resolve_connection_egress(
        state,
        &connection,
        provider,
        node.as_ref(),
        &request.request_memo,
    ) {
        Ok(egress) => egress,
        Err(error) => {
            let error = error.into_error();
            usage_log.failed(&error, busbar_core::Usage::default(), "");
            return Err(error);
        }
    };
    let route = egress.route.clone();
    let (proxy_url, relay_url) = match egress.route {
        crate::egress::Route::Direct => (None, None),
        crate::egress::Route::Proxy { url, .. } => (Some(url), None),
        crate::egress::Route::Relay { url } => (None, Some(url)),
    };
    let mut connection_data =
        crate::conn_data::parse_connection_data(&connection.data).unwrap_or_default();
    connection_data.hoist_provider_specific();
    connection_data.proxy_pool_id = egress.pool_id;
    connection_data.resolved_proxy_pool = egress.pool_name;
    usage_log.set_egress(
        crate::egress::describe_egress(
            Some(&connection_data),
            relay_url.as_deref().unwrap_or_default(),
        )
        .log_value(),
    );
    if matches!(provider, "antigravity" | "gemini-cli")
        && connection_data
            .provider_specific_data
            .get("projectId")
            .and_then(Value::as_str)
            .is_none()
        && !crate::lanes::antigravity_project::project_probe_cached(&connection.id).await
    {
        let credential = crate::attempt::resolve_provider_auth_token(
            provider,
            &connection_data.api_key,
            &connection_data.access_token,
            None,
        );
        let client = state
            .egress_client(&route, "https://cloudcode-pa.googleapis.com", false)
            .await
            .inspect_err(|_| usage_log.abandon())?;
        let probe = Box::pin(crate::lanes::antigravity_project::fetch_project_id(
            &client,
            &credential,
            Some(&serde_json::from_str::<Value>(&connection.data).unwrap_or(Value::Null)),
        ))
        .await;
        if let Some(project_id) = probe.project_id {
            let repo = state.repo.clone();
            let connection_id = connection.id.clone();
            let persisted_project_id = project_id.clone();
            tokio::task::spawn_blocking(move || {
                crate::lanes::antigravity_project::store_project_id(
                    &repo,
                    &connection_id,
                    &persisted_project_id,
                )
            });
            connection_data
                .provider_specific_data
                .insert("projectId".into(), Value::String(project_id));
        } else if probe.no_project {
            crate::lanes::antigravity_project::cache_project_missing(&connection.id).await;
        }
    }
    let mut connection = connection;
    if let Some(project_id) = connection_data
        .provider_specific_data
        .get("projectId")
        .and_then(Value::as_str)
        && let Ok(mut data) = serde_json::from_str::<Value>(&connection.data)
        && let Some(object) = data.as_object_mut()
    {
        object.insert("projectId".into(), Value::String(project_id.to_owned()));
        connection.data = data.to_string();
    }
    let refresh_route = route;
    let thinking = crate::thinking_pass::ThinkingPass::for_request(state, request, provider);
    // The node's own upstream wait bound (Go `providerUpstreamTimeout`): each wait for the next
    // chunk of a stream, and the whole call of a non-streaming request.
    let upstream_timeout = state.provider_upstream_timeout(&request.request_memo, provider);
    let call_bound = upstream_timeout.filter(|_| !request.stream);
    let mut attempt = crate::attempt::ExecutorAttempt {
        upstream_timeout,
        state: Some(state.clone()),
        thinking: thinking.clone(),
        gemini_safety,
        node: node.clone(),
        proxy_url: proxy_url.clone(),
        relay_url: relay_url.clone(),
        client_anthropic_beta: request.client_anthropic_beta.clone(),
        client_anthropic_version: request.client_anthropic_version.clone(),
        client_fingerprint: request.client_fingerprint.clone(),
        claude_cache_ttl: request.claude_cache_ttl.clone(),
        stream_recovery_enabled: request.stream_recovery_enabled,
        stream_length_continuation_enabled: request.stream_length_continuation_enabled,
        session_id: request.session_id.clone(),
        api_key_id: request.api_key_id.clone(),
        provider_overrides: state
            .repo
            .settings_for_request(&request.request_memo)
            .and_then(|settings| settings.provider_overrides.get(provider).cloned())
            .map_or_else(std::collections::BTreeMap::new, |overrides| {
                overrides.headers
            }),
        custom_model_extra_body: state
            .repo
            .custom_model_extra_body(busbar_providers::registry::resolve_alias(provider), model),
        ..crate::attempt::ExecutorAttempt::new(connection.clone())
    };
    let mut attempt_request = crate::AttemptRequest {
        model: model.to_owned(),
        body,
        stream: request.stream && web_plan.is_none(),
        client_format: request.client_format,
    };
    // The breaker answers for the provider as a whole, the semaphore for this account; the slot
    // is held across the upstream round trip until the response headers arrive.
    let mut data = crate::conn_data::parse_connection_data(&connection.data).unwrap_or_default();
    data.hoist_provider_specific();
    let mut provider_admission = if crate::probe::is_probe() {
        crate::provider_limits::Admission { _slot: None }
    } else {
        crate::provider_limits::admit(
            &state.repo,
            &state.provider_limiter,
            &request.request_memo,
            provider,
            model,
            &connection,
            &attempt_request.body,
        )
        .await
        .inspect_err(|_| usage_log.abandon())?
    };
    let gate = crate::resilience_admit::provider_gate_config(provider, &data);
    // The provider breaker is shared by every key and tracks the operator's accounts: a client's
    // own failing account must not trip it for anyone else.
    let controller = request
        .request_memo
        .client()
        .is_none_or(|client| !client.owns(provider))
        .then_some(state.resilience.as_ref());
    let Some(admission) =
        crate::resilience_admit::resilience_admit(controller, provider, &gate).await
    else {
        usage_log.abandon();
        return Err(busbar_core::Error::Upstream {
            status: 503,
            body:
                r#"{"error":{"message":"provider temporarily unavailable","type":"server_error"}}"#
                    .into(),
        });
    };
    let first = crate::deadline::within_attempt_bound(
        call_bound,
        crate::ModelAttempt::attempt(&attempt, attempt_request.clone()),
    )
    .await;
    if let Some(status) = crate::resilience_admit::attempt_status(&first) {
        crate::resilience_admit::resilience_report(controller, provider, &gate, status);
    }
    drop(admission);
    let mut response = match first {
        Ok(response) => response,
        Err(error) => {
            usage_log.failed(&error, busbar_core::Usage::default(), "");
            return Err(error);
        }
    };
    if !crate::probe::is_probe() {
        crate::fallback::capture_header_quota(provider, &connection, &response.headers);
    }
    if !crate::probe::is_probe() {
        provider_admission.settle(response.metrics.usage().map_or(0, |usage| {
            (usage.prompt_tokens + usage.completion_tokens).min(i64::MAX as u64) as i64
        }));
    }
    drop(provider_admission);
    let mut served = None;
    let rejected = match &response.body {
        ExecBody::Buffered(body) => crate::fallback::credential_rejected(response.status, body),
        ExecBody::Stream(_) => response.status == 401,
    };
    // Go `connectionParkedForReauth`: a forced refresh would re-spend a single-use token the
    // provider already refused, so a parked account keeps its 401 (the row, not this snapshot:
    // the lazy refresh of this very request may have parked it).
    if !crate::probe::is_probe()
        && rejected
        && connection.auth_type == "oauth"
        && !parked_for_reauth(state, &connection.id).await
        && let Some(refreshed) = Box::pin(forced_refresh(state, &connection)).await
    {
        served = Some(refreshed.clone());
        let retry = crate::attempt::ExecutorAttempt {
            upstream_timeout,
            state: Some(state.clone()),
            thinking,
            gemini_safety,
            node,
            proxy_url,
            relay_url,
            client_anthropic_beta: request.client_anthropic_beta.clone(),
            client_anthropic_version: request.client_anthropic_version.clone(),
            client_fingerprint: request.client_fingerprint.clone(),
            claude_cache_ttl: request.claude_cache_ttl.clone(),
            stream_recovery_enabled: request.stream_recovery_enabled,
            stream_length_continuation_enabled: request.stream_length_continuation_enabled,
            session_id: request.session_id.clone(),
            api_key_id: request.api_key_id.clone(),
            provider_overrides: state
                .repo
                .settings_for_request(&request.request_memo)
                .and_then(|settings| settings.provider_overrides.get(provider).cloned())
                .map_or_else(std::collections::BTreeMap::new, |overrides| {
                    overrides.headers
                }),
            custom_model_extra_body: state
                .repo
                .custom_model_extra_body(busbar_providers::registry::resolve_alias(provider), model),
            ..crate::attempt::ExecutorAttempt::new(refreshed)
        };
        let second = crate::deadline::within_attempt_bound(
            call_bound,
            crate::ModelAttempt::attempt(&retry, attempt_request.clone()),
        )
        .await;
        if let Some(status) = crate::resilience_admit::attempt_status(&second) {
            crate::resilience_admit::resilience_report(controller, provider, &gate, status);
        }
        response = match second {
            Ok(response) => response,
            Err(error) => {
                usage_log.failed(&error, busbar_core::Usage::default(), "");
                return Err(error);
            }
        };
        if !crate::probe::is_probe() {
            crate::fallback::capture_header_quota(provider, &connection, &response.headers);
        }
        attempt = retry;
    }
    // A model that refuses a setting by name answers without it. Upstreams name one at a time.
    for _ in 0..6 {
        let ExecBody::Buffered(error) = &response.body else {
            break;
        };
        let Some(body) = crate::lanes::refused_parameter::adjusted(response.status, error, &attempt_request.body)
        else {
            break;
        };
        tracing::warn!(tag = "chat", provider, model, "setting refused by the model, retrying without it");
        attempt_request.body = body;
        let retry = crate::deadline::within_attempt_bound(
            call_bound,
            crate::ModelAttempt::attempt(&attempt, attempt_request.clone()),
        )
        .await;
        if let Some(status) = crate::resilience_admit::attempt_status(&retry) {
            crate::resilience_admit::resilience_report(controller, provider, &gate, status);
        }
        // A retry that never got an answer leaves the refusal standing.
        let Ok(retry) = retry else {
            break;
        };
        response = retry;
    }
    // Another account wrote a thinking block of this conversation: ask once more without them.
    if let ExecBody::Buffered(body) = &response.body
        && crate::lanes::thinking_signature::rejected(provider, response.status, body)
        && let Some(body) = crate::lanes::thinking_signature::without_past_thinking(&attempt_request.body)
    {
        tracing::warn!(tag = "chat", provider, model, "thinking signature refused, retrying without past thinking");
        let retry = crate::deadline::within_attempt_bound(
            call_bound,
            crate::ModelAttempt::attempt(&attempt, crate::AttemptRequest { body, ..attempt_request }),
        )
        .await;
        if let Some(status) = crate::resilience_admit::attempt_status(&retry) {
            crate::resilience_admit::resilience_report(controller, provider, &gate, status);
        }
        // A retry that never got an answer leaves the first one standing.
        if let Ok(retry) = retry {
            response = retry;
        }
    }
    // The attempt was admitted: a node serving past its spend budget's alert threshold labels the
    // response with the same warning the per-key budget sets (Go `writeProviderBudgetAlert`).
    crate::provider_limits::write_provider_budget_alert(
        &mut response.headers,
        &crate::provider_limits::ProviderLimitState::for_request(&request.request_memo),
        provider,
    );
    if provider == "antigravity" && !crate::probe::is_probe() {
        Box::pin(antigravity_quota_feedback(
            state,
            model,
            served.as_ref().unwrap_or(&connection),
            &refresh_route,
            response.status,
            match &response.body {
                ExecBody::Buffered(body) => Some(body.clone()),
                ExecBody::Stream(_) => None,
            },
        ))
        .await;
    }
    // Codex answers an exhausted 5h/7d window with a 429 naming the reset: caching it lets the
    // next pick skip this account. Without a reset in the body, live quota decides (throttled).
    if provider == "codex" && response.status == 429 && !crate::probe::is_probe() {
        let body = match &response.body {
            ExecBody::Buffered(body) => body.to_vec(),
            ExecBody::Stream(_) => Vec::new(),
        };
        if crate::codex_quota_block::note_codex_quota_error(&connection.id, 429, &body).is_none() {
            let token = if data.api_key.is_empty() {
                data.access_token.clone()
            } else {
                data.api_key.clone()
            };
            if let Ok(client) = state
                .egress_client(
                    &refresh_route,
                    &state.codex_quota_endpoints.usage,
                    data.allow_private_networking,
                )
                .await
            {
                let _ = Box::pin(crate::codex_quota_block::refresh_codex_quota(
                    &client,
                    &state.codex_quota_endpoints,
                    &connection.id,
                    &token,
                ))
                .await;
            }
        }
    }
    if provider == "claude" {
        crate::claude_windows::note(&connection.id, &response.headers);
    }
    if !(200..300).contains(&response.status) {
        usage_log.failed_response(&response);
        return Ok(response);
    }
    if crate::probe::is_probe() {
        return Ok(response);
    }
    if provider == "claude"
        && let Some(after) = &state.after_claude_served
    {
        after(state, &connection);
    }
    // A served request proves the account is usable again.
    if provider == "codex" {
        crate::codex_quota_block::clear_codex_quota_block(&connection.id);
    }
    if !crate::probe::is_probe() {
        busbar_resilience::modelbreaker::breaker_for(provider, model, Default::default())
            .record_success();
        let (id, provider_id, model_id) =
            (connection.id.clone(), provider.to_owned(), model.to_owned());
        let filings = state.model_filings.clone();
        state.usage_writer.defer(move |repo| {
            let locked = crate::connections::canonical_lock_model(&provider_id, &model_id);
            let _ = repo.connection_served(&id, &[&locked, &model_id]);
            filings.served(repo, &provider_id, &model_id);
        });
    }
    let response = match request
        .guardrails
        .filter(state, request.client_format, model, response)
        .await
    {
        Ok(response) => response,
        Err(refusal) => {
            let refusal = refusal.into_response();
            usage_log.failed_response(&refusal);
            return Ok(refusal);
        }
    };
    let mut response = response;
    if let Some(plan) = &web_plan {
        crate::web_intercept::finish(
            state,
            plan,
            request.client_format,
            &request.api_key_id,
            &mut response,
        )
        .await;
    }
    let mut response = usage_log.serve(response);
    if web_plan.is_some() && request.stream {
        crate::web_intercept::restream(&mut response, request.client_format);
    }
    Ok(response)
}

/// Go `gemini_handler.go` error half: a 404 parks the (account, model) pair, a 409/429 caches the
/// reset the body names and refreshes live quota, so the next pick skips the exhausted account.
async fn antigravity_quota_feedback(
    state: &ChatState,
    model: &str,
    connection: &ProviderConnection,
    route: &crate::egress::Route,
    status: u16,
    body: Option<bytes::Bytes>,
) {
    use crate::lanes::antigravity as quota;
    match status {
        404 => quota::note_model_not_found(&connection.id, model),
        409 | 429 => {
            let Some(body) = body else {
                return;
            };
            if let Some(wait) = crate::retry::extract_reset_duration(&body)
                && let Ok(wait) = chrono::Duration::from_std(wait)
            {
                quota::block_model_until(&connection.id, model, chrono::Utc::now() + wait);
            }
            let mut data =
                crate::conn_data::parse_connection_data(&connection.data).unwrap_or_default();
            data.hoist_provider_specific();
            let token = crate::attempt::resolve_provider_auth_token(
                "antigravity",
                &data.api_key,
                &data.access_token,
                None,
            );
            let project_id = data
                .provider_specific_data
                .get("projectId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let base = quota::quota_base_url();
            let Ok(client) = state
                .egress_client(route, &base, data.allow_private_networking)
                .await
            else {
                return;
            };
            quota::handle_quota_error(
                &client,
                quota::QuotaError {
                    connection_id: &connection.id,
                    status,
                    model,
                    access_token: &token,
                    project_id,
                    error_message: &String::from_utf8_lossy(&body),
                },
            )
            .await;
        }
        _ => {}
    }
}

/// Node-row routing for a provider id that is not in the registry (a custom node).
fn provider_node_route(
    state: &ChatState,
    provider: &str,
) -> busbar_core::Result<Option<crate::attempt::NodeRoute>> {
    if busbar_providers::registry::get(provider).is_some() {
        return Ok(None);
    }
    // One row by its key, a few microseconds: handing it to a blocking thread took ten times longer.
    let node = state.repo.get_provider_node_by_id(provider)?;
    Ok(node.map(|node| {
        let data = busbar_db::repo::ProviderNodeData::from_json(&node.data.to_string());
        crate::attempt::NodeRoute {
            node_type: node.r#type.unwrap_or_default(),
            base_url: data.base_url,
            api_type: data.api_type,
            prefix: data.prefix,
        }
    }))
}

/// Refresh locks, one per connection (Go `oauth.SlotFor`): refresh tokens rotate, so two
/// simultaneous exchanges on one connection would invalidate the account. Entries are never
/// pruned; the key space is the operator's connection count. Other processes are kept out by the
/// refresher's own DB lease.
static REFRESH_LOCKS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
> = std::sync::LazyLock::new(Default::default);

type AttemptLedger = std::collections::HashMap<String, (u64, Option<busbar_core::Error>)>;

/// What the latest exchange of each connection ended in (Go `RefreshSlot.Err`): how many exchanges
/// finished, and the failure of the last one. A caller that queued behind a failed exchange shares
/// its failure (Go `RunRefresh`) instead of spending the refresh token again on the same fault.
static REFRESH_ATTEMPTS: std::sync::LazyLock<parking_lot::Mutex<AttemptLedger>> =
    std::sync::LazyLock::new(Default::default);

fn refresh_attempts(connection_id: &str) -> u64 {
    REFRESH_ATTEMPTS
        .lock()
        .get(connection_id)
        .map_or(0, |(finished, _)| *finished)
}

fn record_refresh_attempt(connection_id: &str, failure: Option<&busbar_core::Error>) {
    let mut attempts = REFRESH_ATTEMPTS.lock();
    let entry = attempts.entry(connection_id.to_owned()).or_default();
    entry.0 += 1;
    entry.1 = failure.map(busbar_core::Error::replicate);
}

/// The failure of an exchange that finished after `seen` exchanges had, if the latest one failed.
fn refresh_failure_since(connection_id: &str, seen: u64) -> Option<busbar_core::Error> {
    let attempts = REFRESH_ATTEMPTS.lock();
    let (finished, failure) = attempts.get(connection_id)?;
    failure.as_ref().filter(|_| *finished > seen).map(busbar_core::Error::replicate)
}

/// Holds off token refreshes of one connection. A re-login takes it around reading and writing the
/// row, so a refresh already in flight cannot overwrite the new grant with the old one. Do not
/// call [`refresh_oauth_connection`] while holding it: it takes the same lock.
pub async fn lock_oauth_connection(connection_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = REFRESH_LOCKS
        .lock()
        .entry(connection_id.to_owned())
        .or_default()
        .clone();
    lock.lock_owned().await
}

/// When [`refresh_oauth_connection`] exchanges the refresh token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefreshMode {
    /// Before a request: exchange only a stored token that expires within `lead_seconds`.
    Expired { lead_seconds: i64 },
    /// After an upstream 401: exchange whatever the token looks like, unless the stored access
    /// token is no longer the rejected one (another caller already refreshed). An empty
    /// `rejected_access_token` means the one on the row as read.
    Forced { rejected_access_token: String },
}

/// Go `OAuthConnectionData.IsExpired`'s 60s lead, the chat path's.
pub const CHAT_REFRESH_LEAD_SECONDS: i64 = 60;

fn data_str<'a>(data: &'a serde_json::Map<String, Value>, key: &str) -> &'a str {
    data.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Go `OAuthConnectionData.IsExpired` on the JSON `expiresAt`: a missing expiry is never expired,
/// an unparsable one always is, and a token expiring within the lead counts as expired.
fn oauth_token_expired(data: &serde_json::Map<String, Value>, lead_seconds: i64) -> bool {
    let expires = data_str(data, "expiresAt");
    !expires.is_empty()
        && chrono::DateTime::parse_from_rfc3339(expires).map_or(true, |expires| {
            chrono::Utc::now() > expires - chrono::Duration::seconds(lead_seconds)
        })
}

/// Go `oauthRefreshNeeded` minus the provider check (the injected refresher owns that).
fn oauth_refresh_due(data: &serde_json::Map<String, Value>, lead_seconds: i64) -> bool {
    !data_str(data, "refreshToken").is_empty() && oauth_token_expired(data, lead_seconds)
}

/// Go `SyncMirroredAPIKey`: an `apiKey` that only mirrors the access token follows its rotation.
fn sync_mirrored_api_key(data: &mut serde_json::Map<String, Value>, provider: &str, access: &str) {
    let api_key = data_str(data, "apiKey");
    if access.is_empty() || api_key.is_empty() || api_key == access {
        return;
    }
    if api_key == data_str(data, "accessToken")
        || matches!(provider, "antigravity" | "gemini-cli" | "agy-acp")
    {
        data.insert("apiKey".into(), Value::String(access.to_owned()));
    }
}

#[cfg(test)]
#[path = "service_oauth_go_tests.rs"]
mod oauth_go_tests;

/// Go lazy path: a refresh failure is logged and the request goes out with the stored token.
async fn refresh_expiring_connection(
    state: &ChatState,
    connection: ProviderConnection,
) -> ProviderConnection {
    let mode = RefreshMode::Expired {
        lead_seconds: CHAT_REFRESH_LEAD_SECONDS,
    };
    match refresh_connection(state, connection.clone(), mode).await {
        Ok(refreshed) => refreshed,
        Err(error) => {
            tracing::warn!(connection = %connection.id, %error, "OAuth token refresh error");
            connection
        }
    }
}

/// Go `connectionParkedForReauth`: the stored row is stamped `reauth_required`.
async fn parked_for_reauth(state: &ChatState, connection_id: &str) -> bool {
    let repo = state.repo.clone();
    let id = connection_id.to_owned();
    tokio::task::spawn_blocking(move || repo.get_provider_connection_by_id(&id))
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
        .is_some_and(|row| busbar_db::repo::connection_requires_reauth(&row.data))
}

/// Go forced path: the refreshed connection only when the exchange succeeded and changed the
/// credential; otherwise the upstream's 401 stands.
pub(crate) async fn forced_refresh(
    state: &ChatState,
    connection: &ProviderConnection,
) -> Option<ProviderConnection> {
    let mode = RefreshMode::Forced {
        rejected_access_token: String::new(),
    };
    match refresh_connection(state, connection.clone(), mode).await {
        Ok(refreshed) if connection_credential(&refreshed) != connection_credential(connection) => {
            Some(refreshed)
        }
        Ok(_) => None,
        Err(error) => {
            tracing::warn!(connection = %connection.id, %error, "reactive OAuth refresh failed");
            None
        }
    }
}

/// How long a refresh waits for another process that holds the DB refresh lease, and how often it
/// re-reads the row meanwhile. The lease outlives the exchange's own 15s timeout.
const REFRESH_CONTENTION_WAIT: std::time::Duration = std::time::Duration::from_secs(20);
const REFRESH_CONTENTION_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// Go `providers.IsRefreshGrantDead` over the refresher's error: the status the grant was
/// rejected with. A 401 is dead; a 400 only when the token endpoint's OAuth `error` code says the
/// grant is gone. A 5xx or a transport error proves nothing about the credential.
pub fn dead_grant_status(error: &busbar_core::Error) -> Option<i64> {
    let (status, body) = match error {
        busbar_core::Error::Unauthorized(_) => (401, String::new()),
        busbar_core::Error::Upstream { status, body } => (*status, body.clone()),
        _ => return None,
    };
    let rejected =
        busbar_providers::oauth::RefreshError::Rejected(busbar_providers::oauth::OAuthRefreshError {
            status,
            body,
        });
    busbar_providers::oauth::is_refresh_grant_dead(&rejected).then_some(i64::from(status))
}

fn standard_token(
    response: busbar_providers::oauth::OAuthTokenResponse,
) -> busbar_auth::token_refresh::RefreshedToken {
    let update = response.build_connection_update();
    busbar_auth::token_refresh::RefreshedToken {
        access_token: response.access_token,
        refresh_token: Some(response.refresh_token).filter(|token| !token.is_empty()),
        expires_at: update
            .get("expiresAt")
            .and_then(Value::as_str)
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.timestamp()),
        ..Default::default()
    }
}

/// One standard OAuth2 refresh against the provider's known client config; `None` when it has none.
async fn standard_oauth_refresh(
    provider: &str,
    refresh_token: &str,
) -> Option<busbar_core::Result<busbar_auth::token_refresh::RefreshedToken>> {
    use busbar_providers::oauth::{RefreshError, known_oauth_config, refresh_token as exchange};
    let config = known_oauth_config(provider)?;
    Some(match exchange(&config, refresh_token).await {
        Ok(response) => Ok(standard_token(response)),
        Err(RefreshError::Rejected(rejected)) => Err(busbar_core::Error::Upstream {
            status: rejected.status,
            body: rejected.body,
        }),
        Err(other) => Err(busbar_core::Error::Transport(other.to_string())),
    })
}

/// Go `ClearConnectionOAuthLock` applied to the row about to be written, so a refreshed account
/// leaves the park without a second write.
pub fn clear_oauth_park(data: &mut serde_json::Map<String, Value>) {
    let parked = data
        .get("oauthLockedUntil")
        .is_some_and(|until| !until.is_null())
        || data
            .get("oauthFailureCount")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 0;
    if parked {
        data.insert("oauthLockedUntil".into(), Value::Null);
        data.insert("oauthFailureCount".into(), Value::from(0));
    }
    if data_str(data, "testStatus") == "reauth_required" {
        data.insert("testStatus".into(), Value::Null);
    }
}

/// Exchanges the refresh token under the connection's lock. The row is re-read under the lock, so
/// a refresh that finished while this caller queued is adopted instead of exchanged again (the
/// old refresh token is already spent). The new tokens and `expiresAt` live in the JSON `data`,
/// which is what the next read parses.
///
/// A refresh another process holds the DB lease for is waited out (bounded): the row is re-read
/// until that process has written its tokens, never exchanged with the stale refresh token. A
/// grant the provider rejects as dead parks the account (Go `parkRejectedOAuthAccount`) and a
/// successful exchange releases the park. A forced refresh of a parked account is exchanged like
/// any other (Go `forceRefreshOAuthToken`); the callers Go guards check the park themselves.
async fn refresh_connection(
    state: &ChatState,
    connection: ProviderConnection,
    mode: RefreshMode,
) -> busbar_core::Result<ProviderConnection> {
    if connection.auth_type != "oauth" {
        return Ok(connection);
    }
    let unreadable = |_| busbar_core::Error::internal(format!("decode connection data of {}", connection.id));
    let sent: serde_json::Map<String, Value> = serde_json::from_str(&connection.data).map_err(unreadable)?;
    if let RefreshMode::Expired { lead_seconds } = mode
        && !oauth_refresh_due(&sent, lead_seconds)
    {
        return Ok(connection);
    }
    let rejected = match &mode {
        RefreshMode::Forced {
            rejected_access_token,
        } if !rejected_access_token.is_empty() => rejected_access_token.clone(),
        _ => data_str(&sent, "accessToken").to_owned(),
    };
    let seen_attempts = refresh_attempts(&connection.id);
    // The provider rotates the token during the exchange, so a caller that goes away (client
    // disconnect, request timeout) must not stop the save.
    let task = exchange_and_save(state.clone(), connection, mode, rejected, seen_attempts);
    match tokio::spawn(task.in_current_span()).await {
        Ok(result) => result,
        Err(failed) => match failed.try_into_panic() {
            Ok(panic) => std::panic::resume_unwind(panic),
            Err(error) => Err(busbar_core::Error::internal(error.to_string())),
        },
    }
}

/// The locked half of [`refresh_connection`], on its own task.
async fn exchange_and_save(
    state: ChatState,
    connection: ProviderConnection,
    mode: RefreshMode,
    rejected: String,
    seen_attempts: u64,
) -> busbar_core::Result<ProviderConnection> {
    let unreadable = |_| busbar_core::Error::internal(format!("decode connection data of {}", connection.id));
    let _guard = lock_oauth_connection(&connection.id).await;
    if let Some(failure) = refresh_failure_since(&connection.id, seen_attempts) {
        return Err(failure);
    }
    let deadline = tokio::time::Instant::now() + REFRESH_CONTENTION_WAIT;
    let mut first = true;
    let (stored, mut data, refreshed) = loop {
        if !first {
            tokio::time::sleep(REFRESH_CONTENTION_POLL).await;
        }
        let repo = state.repo.clone();
        let id = connection.id.clone();
        let Some(stored) =
            tokio::task::spawn_blocking(move || repo.get_provider_connection_by_id(&id))
                .await
                .map_err(|error| busbar_core::Error::internal(error.to_string()))??
        else {
            return Ok(connection);
        };
        let data: serde_json::Map<String, Value> = serde_json::from_str(&stored.data).map_err(unreadable)?;
        let adopted = match mode {
            RefreshMode::Expired { lead_seconds } => !oauth_refresh_due(&data, lead_seconds),
            RefreshMode::Forced { .. } => data_str(&data, "accessToken") != rejected,
        };
        if adopted {
            return Ok(ProviderConnection {
                data: stored.data,
                ..connection
            });
        }
        if data_str(&data, "refreshToken").is_empty() {
            return Err(busbar_core::Error::Unauthorized(
                "no refresh token available".into(),
            ));
        }
        first = false;
        let exchanged = match mode {
            RefreshMode::Expired { .. } => state.token_refresher.refresh(&stored.provider, &data).await,
            RefreshMode::Forced { .. } => {
                state.token_refresher.refresh_forced(&stored.provider, &data).await
            }
        };
        match exchanged {
            Err(busbar_core::Error::Conflict(_)) if tokio::time::Instant::now() < deadline => {}
            Ok(refreshed) => {
                record_refresh_attempt(&connection.id, None);
                break (stored, data, refreshed);
            }
            Err(mut error) => {
                // Go `forceRefreshLocked`: a forced refresh whose own refresher failed for a reason
                // that does not kill the grant retries once with the provider's standard client.
                if matches!(mode, RefreshMode::Forced { .. })
                    && dead_grant_status(&error).is_none()
                    && !matches!(error, busbar_core::Error::Conflict(_))
                {
                    match standard_oauth_refresh(&stored.provider, data_str(&data, "refreshToken"))
                        .await
                    {
                        Some(Ok(refreshed)) => {
                            record_refresh_attempt(&connection.id, None);
                            break (stored, data, refreshed);
                        }
                        Some(Err(standard)) => error = standard,
                        None => {}
                    }
                }
                record_refresh_attempt(&connection.id, Some(&error));
                if let Some(status) = dead_grant_status(&error) {
                    let repo = state.repo.clone();
                    let id = connection.id.clone();
                    let message = error.to_string();
                    let parked = tokio::task::spawn_blocking(move || {
                        repo.record_connection_oauth_failure(&id, status, &message, true)
                    })
                    .await
                    .map_err(|error| busbar_core::Error::internal(error.to_string()))?;
                    match parked {
                        Ok((until, failures)) => tracing::warn!(
                            connection = %connection.id, %until, failures,
                            "oauth grant rejected, account parked"
                        ),
                        Err(error) => tracing::warn!(
                            connection = %connection.id, %error, "park rejected account failed"
                        ),
                    }
                }
                return Err(error);
            }
        }
    };
    if refreshed.access_token.is_empty() {
        return Err(busbar_core::Error::Unauthorized(
            "OAuth refresh returned an empty access token".into(),
        ));
    }
    let spent = data_str(&data, "refreshToken").to_owned();
    clear_oauth_park(&mut data);
    if matches!(stored.provider.as_str(), "antigravity" | "gemini-cli") {
        crate::lanes::antigravity::limiter().close(&connection.id);
    }
    sync_mirrored_api_key(&mut data, &stored.provider, &refreshed.access_token);
    data.insert("accessToken".into(), Value::String(refreshed.access_token));
    if let Some(refresh_token) = refreshed.refresh_token.filter(|token| !token.is_empty()) {
        data.insert("refreshToken".into(), Value::String(refresh_token));
    }
    // A provider that reports no lifetime leaves no expiry, so the token is not re-exchanged on
    // every request.
    match refreshed
        .expires_at
        .and_then(|expires| chrono::DateTime::from_timestamp(expires, 0))
    {
        Some(expires) => data.insert(
            "expiresAt".into(),
            Value::String(expires.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
        ),
        None => data.remove("expiresAt"),
    };
    let mut extra = refreshed.extra;
    // Provider-specific fields the exchange returned merge into the stored ones.
    if let Some(Value::Object(updates)) = extra.remove("providerSpecificData")
        && let Value::Object(stored) = data
            .entry("providerSpecificData")
            .or_insert_with(|| Value::Object(Default::default()))
    {
        stored.extend(updates);
    }
    data.extend(extra);
    let encoded = serde_json::to_string(&data)?;
    let repo = state.repo.clone();
    let id = connection.id.clone();
    // A sign-in that does not take the lock may have stored a newer grant meanwhile: it stays.
    let persisted = tokio::task::spawn_blocking(move || {
        repo.edit_connection_data(&id, |row| {
            let ours = data_str(row, "refreshToken") == spent;
            if ours {
                *row = data;
            }
            ours
        })
    })
        .await
        .map_err(|error| busbar_core::Error::internal(error.to_string()))?;
    if let Err(error) = persisted {
        // Go logs and serves the request with the new token; the rotated refresh token is lost.
        tracing::error!(connection = %connection.id, %error, "persist refreshed OAuth data failed");
    }
    Ok(ProviderConnection {
        data: encoded,
        ..connection
    })
}

/// The one place an OAuth refresh token is exchanged. Chat, media, the connection test, the usage
/// poll, ACP and the background sweep all come through here, because a refresh token is single
/// use and a second exchange of the same one makes the provider revoke the grant.
///
/// Reads the row itself and returns it as it stands afterwards: refreshed here, adopted from a
/// refresh another caller or process finished first, or unchanged when nothing was due.
/// `Ok(None)` when the row is gone.
/// Errors never carry more than the refresher reported; use [`refresh_failure_message`] before
/// showing one to a client.
pub async fn refresh_oauth_connection(
    state: &ChatState,
    connection_id: &str,
    mode: RefreshMode,
) -> busbar_core::Result<Option<ProviderConnection>> {
    let repo = state.repo.clone();
    let id = connection_id.to_owned();
    let Some(row) = tokio::task::spawn_blocking(move || repo.get_provider_connection_by_id(&id))
        .await
        .map_err(|error| busbar_core::Error::internal(error.to_string()))??
    else {
        return Ok(None);
    };
    refresh_connection(state, row, mode).await.map(Some)
}

/// What may be shown to a client about a failed refresh: the upstream status, never the token
/// endpoint's body (it can echo credentials).
pub fn refresh_failure_message(provider: &str, error: &busbar_core::Error) -> String {
    match error {
        busbar_core::Error::Upstream { status, .. } => {
            format!("upstream {status}: refresh {provider} credentials failed")
        }
        busbar_core::Error::Unauthorized(_) => format!("refresh {provider} credentials: unauthorized"),
        _ => format!("refresh {provider} credentials failed"),
    }
}

/// Resolves how this connection's request leaves: its bound pool or proxy, an edge relay, or
/// direct. A connection that was meant to be proxied and cannot be is refused, never sent direct.
pub fn resolve_connection_egress(
    state: &ChatState,
    connection: &ProviderConnection,
    provider: &str,
    node: Option<&crate::attempt::NodeRoute>,
    memo: &busbar_db::repo::RequestMemo,
) -> Result<crate::egress::Egress, crate::egress::EgressError> {
    let mut data = crate::conn_data::parse_connection_data(&connection.data).unwrap_or_default();
    data.hoist_provider_specific();
    data.provider = provider.to_owned();
    let walk = crate::proxy_pool::ProxyWalk::current();
    if let Some(walk) = &walk {
        walk.begin_attempt();
    }
    match walk.as_ref().and_then(|walk| walk.pool_for(&connection.id)) {
        // The failover loop already selected (or walked) this connection's pool.
        Some(pool) => data.proxy_pool_id = pool,
        None => crate::proxy_pool::apply_provider_proxy_pool(
            &mut data,
            &state.repo,
            state.repo.settings_for_request(memo).as_deref(),
            provider,
            &walk.as_ref().map(|walk| walk.excluded_pools()).unwrap_or_default(),
        ),
    }
    // The endpoint the request will reach, which a `noProxy` list is matched against.
    let target = if !data.base_url.is_empty() {
        data.base_url.clone()
    } else if let Some(base) =
        busbar_providers::registry::get(provider).and_then(|config| config.base_url)
    {
        base.to_owned()
    } else {
        node.map(|node| node.base_url.clone()).unwrap_or_default()
    };
    crate::egress::resolve_egress(&state.repo, &data, &target)
}

fn connection_credential(connection: &ProviderConnection) -> String {
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    ["apiKey", "accessToken"]
        .into_iter()
        .find_map(|name| {
            data.get(name)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_default()
        .to_owned()
}

/// Whether an upstream response header may reach the client: Go `forwardUpstreamResponseHeaders`
/// (retry and rate-limit state) plus the content type and the headers this router sets itself.
/// Everything else stays behind: the body may have been translated, so the upstream's framing
/// headers (`content-length`, `transfer-encoding`, `content-encoding`) would describe a different
/// body and break the connection, and its cookies are not the client's.
fn client_header(name: &str) -> bool {
    matches!(
        name,
        "content-type"
            | "retry-after"
            | "x-should-retry"
            | "anthropic-usage-limit"
            | "x-budget-status"
    ) || name.starts_with("anthropic-ratelimit-")
        || name.starts_with("x-busbar-")
}

fn response_to_http(response: ExecResponse) -> Response {
    let (body, streaming) = match response.body {
        ExecBody::Buffered(bytes) => (Body::from(bytes), false),
        ExecBody::Stream(stream) => (
            Body::from_stream(crate::stream_end::end_on_upstream_error(stream)),
            true,
        ),
    };
    let mut result = Response::new(body);
    *result.status_mut() = StatusCode::from_u16(response.status).unwrap_or(StatusCode::BAD_GATEWAY);
    for (name, value) in &response.headers {
        if client_header(name.as_str()) {
            result.headers_mut().append(name, value.clone());
        }
    }
    if streaming {
        if !result
            .headers()
            .contains_key(axum::http::header::CONTENT_TYPE)
        {
            result.headers_mut().insert(
                axum::http::header::CONTENT_TYPE,
                axum::http::HeaderValue::from_static("text/event-stream"),
            );
        }
        result.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-cache"),
        );
    }
    result
}

/// A buffered answer ends the lease as `guard` drops here; a streamed one holds it until the body
/// finished or the client hung up and dropped it (Go `releaseExclusiveLeaseFromContext`).
fn hold_lease_for_body(response: Response, guard: crate::lanes::lease::Guard) -> Response {
    use axum::body::HttpBody;
    use futures::StreamExt;
    if response.body().size_hint().exact().is_some() {
        return response;
    }
    let (parts, body) = response.into_parts();
    let stream = body.into_data_stream();
    let wrapped = async_stream::stream! {
        let _guard = guard;
        futures::pin_mut!(stream);
        while let Some(item) = stream.next().await {
            yield item;
        }
    };
    Response::from_parts(parts, Body::from_stream(wrapped))
}

/// Go `changelogDirs`: relative to the working directory so a dev run started from a subdirectory
/// still finds the repository root.
const CHANGELOG_DIRS: [&str; 3] = [".", "..", "../.."];

/// Go `HandleChangelog`: the first candidate directory that assembles to a non-empty changelog.
fn local_changelog(dirs: &[&str]) -> Option<String> {
    dirs.iter().find_map(|dir| {
        busbar_core::changelogfrag::assemble(std::path::Path::new(dir))
            .ok()
            .map(|assembled| assembled.markdown)
            .filter(|markdown| !markdown.is_empty())
    })
}

/// Go `HandleChangelog`: the released `CHANGELOG.md` plus pending `.changes/` fragments, or
/// the copy built into the binary for an install that ships neither. Go fetches its own repository
/// instead, whose release notes would be those of another program.
async fn changelog() -> Response {
    let markdown = |body: String| {
        (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
            body,
        )
            .into_response()
    };
    if let Some(body) = local_changelog(&CHANGELOG_DIRS) {
        return markdown(body);
    }
    markdown(include_str!("../../../CHANGELOG.md").to_owned())
}

/// Go `estimateAnthropicTokens`: a Claude-shaped body's text characters over four.
async fn count_tokens(body: axum::body::Bytes) -> Response {
    let tokens = serde_json::from_slice::<Value>(&body).map_or(0, |request| {
        let mut chars = match request.get("system") {
            Some(Value::String(text)) => text.len(),
            Some(Value::Array(items)) => items.iter().map(value_chars).sum(),
            _ => 0,
        };
        for message in request
            .get("messages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            chars += message.get("content").map_or(0, content_chars);
        }
        chars += request
            .get("tools")
            .and_then(Value::as_array)
            .map_or(0, |tools| tools.iter().map(value_chars).sum());
        if chars == 0 {
            chars = body.len();
        }
        chars.div_ceil(4)
    });
    (StatusCode::OK, axum::Json(json!({"input_tokens": tokens}))).into_response()
}

/// Go `countValueChars`.
fn value_chars(value: &Value) -> usize {
    match value {
        Value::String(text) => text.len(),
        // Go decodes every number as float64 and counts `%v` of it ("42", not "42.0").
        // shortcut: exponent spellings (1e+21, 1e-07) count as plain decimals; token estimate only.
        Value::Number(number) => number.as_f64().unwrap_or_default().to_string().len(),
        Value::Bool(flag) => {
            if *flag {
                4
            } else {
                5
            }
        }
        Value::Array(items) => items.iter().map(value_chars).sum(),
        Value::Object(map) => map
            .iter()
            .map(|(key, item)| key.len() + value_chars(item))
            .sum(),
        Value::Null => 0,
    }
}

/// Go `messageContentChars`.
fn content_chars(content: &Value) -> usize {
    match content {
        Value::String(text) => text.len(),
        Value::Array(blocks) => blocks.iter().map(block_chars).sum(),
        other => value_chars(other),
    }
}

/// Go `contentBlockChars`.
fn block_chars(block: &Value) -> usize {
    let field = |name: &str| block.get(name).map_or(0, value_chars);
    match block.get("type").and_then(Value::as_str) {
        Some("text") => field("text"),
        Some("tool_use") => field("name") + field("input"),
        Some("tool_result") => field("content"),
        Some("thinking") => field("thinking"),
        _ => value_chars(block),
    }
}

pub(crate) fn models_response(connections: Option<usize>, mode: &str, models: Vec<Value>) -> Response {
    let mut body = json!({"object":"list","mode":mode,"data":models.clone(),"models":models});
    if let Some(connections) = connections {
        body["connections"] = json!(connections);
    }
    (StatusCode::OK, axum::Json(body)).into_response()
}

pub(crate) fn model_access_error(message: &str) -> Response {
    (StatusCode::FORBIDDEN, axum::Json(json!({"error":{"message":message,"type":"permission_error","code":"insufficient_quota"}}))).into_response()
}

/// The text a client sees for a failed dispatch: a transport failure reads
/// "upstream error: ..." and the other variants carry their bare message.
pub(crate) fn client_message(error: &busbar_core::Error) -> String {
    use busbar_core::Error;
    match error {
        Error::Transport(message) => format!("upstream error: {message}"),
        Error::BadRequest(message)
        | Error::Unauthorized(message)
        | Error::Forbidden(message)
        | Error::NotFound(message)
        | Error::Conflict(message)
        | Error::RateLimited(message) => message.clone(),
        other => other.to_string(),
    }
}

/// Go `writeLeaseRefusal`: the status-derived envelope type with the refusal's own code.
fn lease_refusal(refusal: crate::lanes::lease::Refusal) -> Response {
    error_response_code(
        StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::BAD_REQUEST),
        refusal.code,
        refusal.message,
    )
}

pub(crate) fn error_response(status: StatusCode, message: &str) -> Response {
    error_response_code(status, "", message)
}

/// Go `WriteJSONErrorCode`: an empty `code` falls back to the status-derived one.
pub(crate) fn error_response_code(status: StatusCode, code: &str, message: &str) -> Response {
    let fallback = status.as_u16().to_string();
    let (error_type, default_code) = match status.as_u16() {
        400 => ("invalid_request_error", "bad_request"),
        401 => ("authentication_error", "invalid_api_key"),
        402 => ("billing_error", "payment_required"),
        403 => ("permission_error", "insufficient_quota"),
        404 => ("invalid_request_error", "model_not_found"),
        405 => ("invalid_request_error", "method_not_allowed"),
        406 => ("invalid_request_error", "model_not_supported"),
        413 => ("invalid_request_error", "payload_too_large"),
        429 => ("rate_limit_error", "rate_limit_exceeded"),
        500 => ("server_error", "internal_server_error"),
        502 => ("server_error", "bad_gateway"),
        503 => ("server_error", "service_unavailable"),
        504 => ("server_error", "gateway_timeout"),
        _ => ("invalid_request_error", fallback.as_str()),
    };
    let code = if code.is_empty() { default_code } else { code };
    (
        status,
        axum::Json(json!({"error":{"message":message,"type":error_type,"code":code}})),
    )
        .into_response()
}

pub(crate) use error_response as go_error;

#[cfg(test)]
#[path = "service_ports_schatc.rs"]
mod service_ports_schatc;

#[cfg(test)]
#[path = "service_ports_exec_c10.rs"]
mod service_ports_exec_c10;

#[cfg(test)]
#[path = "service_ports_apib.rs"]
mod service_ports_apib;

#[cfg(test)]
#[path = "service_jailbreak_inject_tests.rs"]
mod service_jailbreak_inject_tests;

#[cfg(test)]
mod response_header_tests {
    use super::*;

    #[test]
    fn upstream_framing_and_cookies_do_not_reach_the_client() {
        let mut headers = axum::http::HeaderMap::new();
        for (name, value) in [
            ("content-type", "application/json"),
            ("content-length", "9999"),
            ("transfer-encoding", "chunked"),
            ("content-encoding", "gzip"),
            ("set-cookie", "session=upstream"),
            ("retry-after", "7"),
            ("anthropic-ratelimit-requests-remaining", "3"),
        ] {
            headers.insert(name, value.parse().expect("header value"));
        }
        let response = response_to_http(ExecResponse {
            status: 429,
            headers,
            body: ExecBody::Buffered(bytes::Bytes::from_static(b"{}")),
            metrics: Default::default(),
        });
        let mut names = response
            .headers()
            .keys()
            .map(|name| name.as_str())
            .collect::<Vec<_>>();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "anthropic-ratelimit-requests-remaining",
                "content-type",
                "retry-after"
            ]
        );
    }
}
