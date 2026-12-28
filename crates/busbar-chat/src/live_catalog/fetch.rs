//! The network half of every live resolver (Go `fetch*LiveCatalog`). Each fetcher answers the
//! provider's catalogue as [`LiveModel`]s, or an empty list on any failure so the caller keeps the
//! static registry.

use std::time::Duration;

use busbar_providers::registry::{GROK_CLI_USER_AGENT, GROK_CLI_VERSION};
use busbar_tokensaver::headroom_process::is_loopback_url;
use serde_json::Value;

use super::{
    FAST_HTTP, KIRO_HTTP, LiveCapabilities, LiveModel, Source, Target, minimax,
    parse::{
        first_non_empty_string, kiro_region, parse_anthropic_live_models,
        parse_codex_live_models, parse_commandcode_live_models, parse_grok_cli_live_models,
        parse_kiro_live_models, parse_models_feed_live_models, parse_opencode_live_models,
    },
};
use crate::ChatState;

const MAX_BODY: usize = 4 << 20;

/// One GET: where, with which headers, how long, and how much body is read.
pub(super) struct Request {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub timeout: Duration,
    pub limit: usize,
    pub follow_redirects: bool,
}

impl Request {
    fn new(url: String, headers: Vec<(String, String)>) -> Self {
        Self {
            url,
            headers,
            timeout: FAST_HTTP,
            limit: MAX_BODY,
            follow_redirects: true,
        }
    }
}

/// Operators can run fully offline: with this set, only loopback and explicitly private targets
/// are dialled.
fn public_feeds_off() -> bool {
    std::env::var_os("NINEROUTER_NO_PUBLIC_MODEL_FEEDS").is_some()
}

fn allow_private(target: &Target, url: &str) -> bool {
    target.data.allow_private_networking || is_loopback_url(url)
}

/// A 200 body no larger than the request's limit; anything else is a failed fetch.
pub(super) async fn get(state: &ChatState, target: &Target, request: Request) -> Option<Vec<u8>> {
    let private = allow_private(target, &request.url);
    if !private && public_feeds_off() {
        return None;
    }
    let pool = &state.http_pool;
    let client = if request.follow_redirects {
        pool.client(None, "", &request.url, private).await
    } else {
        pool.client_without_redirects(&request.url, private).await
    }
    .ok()?;
    let mut builder = client.get(&request.url).timeout(request.timeout);
    for (name, value) in &request.headers {
        builder = builder.header(name, value);
    }
    let mut response = match builder.send().await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(provider = %target.provider_id, conn = %target.conn.id, %error, "live catalog fetch failed");
            return None;
        }
    };
    if response.status() != reqwest::StatusCode::OK {
        tracing::warn!(provider = %target.provider_id, conn = %target.conn.id, status = response.status().as_u16(), "live catalog rejected");
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > request.limit {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}

/// Go `handlerutil.WithDefaultUserAgent`: edge WAFs read a missing User-Agent as a bot.
fn with_default_user_agent(headers: &mut Vec<(String, String)>) {
    if !headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
    {
        headers.push((
            "User-Agent".into(),
            busbar_policy::constants::DEFAULT_CLIENT_USER_AGENT.into(),
        ));
    }
}

fn header(name: &str, value: impl Into<String>) -> (String, String) {
    (name.to_owned(), value.into())
}

pub(super) async fn run(state: &ChatState, target: &Target, token: &str) -> Vec<LiveModel> {
    match target.source {
        Source::Kiro => kiro(state, target, token).await,
        Source::GrokCli => grok_cli(state, target, token).await,
        Source::Zed => zed(state, target, token).await,
        Source::Codex => codex(state, target, token).await,
        Source::Commandcode => commandcode(state, target, token).await,
        Source::Compatible => compatible_node(state, target).await,
        Source::OpenCode => opencode(state, target).await,
        Source::MiniMax => minimax::fetch(state, target, token).await,
        Source::Anthropic => anthropic(state, target, token, false).await,
        Source::Claude => anthropic(state, target, token, true).await,
        Source::Qoder => qoder(state, target, token).await,
        Source::ModelsFeed => models_feed(state, target, token).await,
    }
}

fn psd_text<'a>(target: &'a Target, key: &str) -> &'a str {
    target
        .data
        .provider_specific_data
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

// ---- Kiro (AWS CodeWhisperer ListAvailableModels) ----

/// Go `providers.KiroTokenType`: API-key connections announce `API_KEY`, enterprise IdP tokens
/// `EXTERNAL_IDP`, everything else sends no TokenType.
fn kiro_token_type(auth_method: &str) -> Option<&'static str> {
    match auth_method {
        "api_key" => Some("API_KEY"),
        "external_idp" => Some("EXTERNAL_IDP"),
        _ => None,
    }
}

/// Go `providers.KiroSendsProfileArn`: an account-bound credential carries an ARN that belongs to
/// another account, which CodeWhisperer answers with 400 Invalid profileArn.
fn kiro_sends_profile_arn(auth_method: &str) -> bool {
    !matches!(auth_method, "api_key" | "idc" | "external_idp")
}

async fn kiro(state: &ChatState, target: &Target, token: &str) -> Vec<LiveModel> {
    let profile_arn = psd_text(target, "profileArn");
    let auth_method = psd_text(target, "authMethod");
    let seed = [
        psd_text(target, "clientId"),
        target.refresh_token.as_str(),
        profile_arn,
        token,
    ]
    .into_iter()
    .find(|seed| !seed.is_empty())
    .unwrap_or("kiro-anonymous");

    let mut query = String::from("origin=AI_EDITOR");
    // An account-bound credential must not send a stored profileArn: it belongs to another
    // account and the connection would silently fall back to the static catalog.
    let arn = profile_arn.trim();
    if !arn.is_empty() && kiro_sends_profile_arn(auth_method) {
        query.push_str("&profileArn=");
        query.extend(url::form_urlencoded::byte_serialize(arn.as_bytes()));
    }
    let base = state
        .live_catalog
        .config
        .endpoints
        .kiro
        .as_deref()
        .unwrap_or(super::KIRO_URL);
    let url = format!(
        "{}/ListAvailableModels?{}",
        base.replace("%s", kiro_region(profile_arn)),
        query
    );
    // The shared identity the refresh and usage paths use: Kiro's client-version gate rejects a
    // stale one.
    let (user_agent, amz_user_agent) = busbar_executor::kiro_identity_headers(seed, "runtime");
    let mut headers = vec![
        header("User-Agent", user_agent),
        header("x-amz-user-agent", amz_user_agent),
        header("x-amzn-kiro-agent-mode", "vibe"),
        header("x-amzn-codewhisperer-optout", "true"),
        header("amz-sdk-request", "attempt=1; max=1"),
        header("amz-sdk-invocation-id", uuid::Uuid::new_v4().to_string()),
        header("Accept", "application/json"),
        header("Authorization", format!("Bearer {token}")),
    ];
    if let Some(token_type) = kiro_token_type(auth_method) {
        headers.push(header("TokenType", token_type));
    }
    let request = Request {
        timeout: KIRO_HTTP,
        limit: 1 << 20,
        ..Request::new(url, headers)
    };
    let Some(body) = get(state, target, request).await else {
        return Vec::new();
    };
    parse_kiro_live_models(&body).unwrap_or_default()
}

// ---- Grok CLI ----

async fn grok_cli(state: &ChatState, target: &Target, token: &str) -> Vec<LiveModel> {
    let url = state
        .live_catalog
        .config
        .endpoints
        .grok_cli
        .clone()
        .unwrap_or_else(|| super::GROK_CLI_URL.to_owned());
    let mut headers = vec![
        header("Authorization", format!("Bearer {token}")),
        header("Accept", "application/json"),
        header("User-Agent", GROK_CLI_USER_AGENT),
        header("x-xai-token-auth", "xai-grok-cli"),
        header("x-grok-client-version", GROK_CLI_VERSION),
        header("x-grok-client-identifier", "grok-shell"),
        header("x-grok-client-mode", "headless"),
    ];
    let email = psd_text(target, "email");
    if !email.is_empty() {
        headers.push(header("x-email", email));
    }
    let user_id = [psd_text(target, "userId"), psd_text(target, "principalId")]
        .into_iter()
        .find(|id| !id.is_empty());
    if let Some(user_id) = user_id {
        headers.push(header("x-userid", user_id));
    }
    get(state, target, Request::new(url, headers))
        .await
        .map(|body| parse_grok_cli_live_models(&body))
        .unwrap_or_default()
}

// ---- Codex ----

async fn codex(state: &ChatState, target: &Target, token: &str) -> Vec<LiveModel> {
    let base = state
        .live_catalog
        .config
        .endpoints
        .codex
        .as_deref()
        .unwrap_or(super::CODEX_URL);
    let Ok(mut url) = url::Url::parse(base) else {
        return Vec::new();
    };
    // Model discovery identifies as the same CLI version as inference; the backend rejects a
    // request without client_version.
    url.query_pairs_mut()
        .append_pair("client_version", &crate::lanes::codex_version::current());
    let mut headers = vec![
        header("Accept", "application/json"),
        header("Authorization", format!("Bearer {token}")),
        header("originator", "codex_cli_rs"),
    ];
    let (user_agent, version) = crate::lanes::codex_version::identity_headers();
    headers.push(header("User-Agent", user_agent));
    headers.push(header("version", version));
    get(state, target, Request::new(url.to_string(), headers))
        .await
        .map(|body| parse_codex_live_models(&body))
        .unwrap_or_default()
}

// ---- Command Code ----

async fn commandcode(state: &ChatState, target: &Target, token: &str) -> Vec<LiveModel> {
    let url = state
        .live_catalog
        .config
        .endpoints
        .commandcode
        .clone()
        .unwrap_or_else(|| {
            format!(
                "{}?view=client",
                busbar_providers::models_list::models_list_url("commandcode")
            )
        });
    // The feed validates CLI identity, not the key: the registry's commandcode entry is the same
    // header set the chat lane dials with.
    let mut headers = busbar_providers::registry::get("commandcode")
        .map(|config| {
            config
                .static_headers
                .iter()
                .map(|(name, value)| header(name, *value))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    headers.push(header("Accept", "application/json"));
    if !token.is_empty() {
        headers.push(header("Authorization", format!("Bearer {token}")));
    }
    get(state, target, Request::new(url, headers))
        .await
        .map(|body| parse_commandcode_live_models(&body))
        .unwrap_or_default()
}

// ---- compatible nodes ----

/// Go `CompatibleNodeModelsURL`: a compatible node's catalogue endpoint, derived from the same
/// completed chat route a request uses so both sit on the prefix the operator configured.
pub fn compatible_node_models_url(base_url: &str) -> String {
    let completed = crate::lanes::compat::chat_completions_url(base_url);
    match completed.strip_suffix("/chat/completions") {
        Some(route) => format!("{route}/models"),
        None => format!("{}/models", completed.trim_end_matches('/')),
    }
}

/// Go `fetchCompatibleNodeModels`: a custom node is asked directly (`GET <baseUrl>/models`).
async fn compatible_node(state: &ChatState, target: &Target) -> Vec<LiveModel> {
    let api_key = [
        target.data.api_key.as_str(),
        target.data.access_token.as_str(),
    ]
    .into_iter()
    .find(|key| !key.is_empty())
    .unwrap_or_default();
    let mut base = target.data.base_url.trim().to_owned();
    if base.is_empty() {
        // A compatible node keeps its endpoint on the node row, not on every connection.
        base = state
            .repo
            .get_provider_node_by_id(&target.provider_id)
            .ok()
            .flatten()
            .map(|node| {
                busbar_db::repo::ProviderNodeData::from_json(&node.data.to_string())
                    .base_url
                    .trim()
                    .to_owned()
            })
            .unwrap_or_default();
    }
    let base = base.trim_end_matches('/');
    if api_key.is_empty() || base.is_empty() {
        return Vec::new();
    }
    let mut headers = vec![header("Content-Type", "application/json")];
    let url = if target.provider_id.starts_with("openai-compatible-") {
        headers.push(header("Authorization", format!("Bearer {api_key}")));
        compatible_node_models_url(base)
    } else if target.provider_id.starts_with("anthropic-compatible-") {
        let base = base.strip_suffix("/messages/models").unwrap_or(base);
        headers.push(header("x-api-key", api_key));
        headers.push(header("anthropic-version", "2023-06-01"));
        headers.push(header("Authorization", format!("Bearer {api_key}")));
        match base.strip_suffix("/messages") {
            Some(root) => format!("{root}/models"),
            None => format!("{base}/models"),
        }
    } else {
        return Vec::new();
    };
    with_default_user_agent(&mut headers);
    get(state, target, Request::new(url, headers))
        .await
        .map(|body| parse_models_feed_live_models(&body))
        .unwrap_or_default()
}

// ---- OpenCode ----

async fn opencode(state: &ChatState, target: &Target) -> Vec<LiveModel> {
    let url = state
        .live_catalog
        .config
        .endpoints
        .opencode
        .clone()
        .unwrap_or_else(|| super::OPENCODE_URL.to_owned());
    let headers = vec![
        header("x-opencode-client", "desktop"),
        header("User-Agent", "curl/7.68.0"),
    ];
    get(state, target, Request::new(url, headers))
        .await
        .map(|body| parse_opencode_live_models(&body))
        .unwrap_or_default()
}

// ---- Anthropic ----

/// Go `fetchAnthropicLiveCatalog` / `fetchClaudeLiveCatalog`. The API-key lane sends `x-api-key`;
/// the Claude Code OAuth token (`sk-ant-oat`) is a bearer that must carry the `oauth-2025-04-20`
/// beta header, and the `x-api-key` spelling answers 401 for it.
async fn anthropic(state: &ChatState, target: &Target, token: &str, oauth: bool) -> Vec<LiveModel> {
    if token.is_empty() {
        return Vec::new();
    }
    let url = state
        .live_catalog
        .config
        .endpoints
        .anthropic
        .clone()
        .unwrap_or_else(|| super::ANTHROPIC_URL.to_owned());
    let mut headers = if oauth {
        vec![
            header("Authorization", format!("Bearer {token}")),
            header("anthropic-version", "2023-06-01"),
            header("anthropic-beta", "oauth-2025-04-20"),
        ]
    } else {
        vec![
            header("x-api-key", token),
            header("anthropic-version", "2023-06-01"),
        ]
    };
    headers.push(header("Accept", "application/json"));
    with_default_user_agent(&mut headers);
    get(state, target, Request::new(url, headers))
        .await
        .map(|body| parse_anthropic_live_models(&body))
        .unwrap_or_default()
}

// ---- generic models feed ----

/// Go `modelsFeedCatalogURL`: the connection's own baseUrl first (a custom endpoint states its
/// own limits), then the registry's models-list URL, then its `modelsFetcher` feed.
fn models_feed_url(target: &Target) -> String {
    let base = target.data.base_url.trim();
    if !base.is_empty() {
        return compatible_node_models_url(base);
    }
    let listed = busbar_providers::models_list::models_list_url(&target.provider_id);
    if !listed.is_empty() {
        return listed.to_owned();
    }
    busbar_providers::registry::get_metadata(&target.provider_id)
        .and_then(|meta| meta.models_fetcher)
        .map(|fetcher| fetcher.url.to_owned())
        .unwrap_or_default()
}

async fn models_feed(state: &ChatState, target: &Target, token: &str) -> Vec<LiveModel> {
    let url = models_feed_url(target);
    if url.is_empty() || token.is_empty() {
        return Vec::new();
    }
    let mut headers = vec![
        header("Authorization", format!("Bearer {token}")),
        header("Content-Type", "application/json"),
    ];
    for (name, value) in busbar_providers::models_list::models_list_headers(&target.provider_id) {
        headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        headers.push(header(name, *value));
    }
    with_default_user_agent(&mut headers);
    // A gateway-shaped feed carries both `data` and `models` arrays (~4.6 MB decoded), so the
    // generic cap would truncate it and fail the parse after the whole upstream latency.
    let request = Request {
        limit: 32 << 20,
        ..Request::new(url, headers)
    };
    get(state, target, request)
        .await
        .map(|body| parse_models_feed_live_models(&body))
        .unwrap_or_default()
}

// ---- Zed ----

async fn zed(state: &ChatState, target: &Target, token: &str) -> Vec<LiveModel> {
    let user_id = psd_text(target, "userId");
    if token.is_empty() || user_id.is_empty() {
        return Vec::new();
    }
    let base = state
        .live_catalog
        .config
        .endpoints
        .zed
        .as_deref()
        .unwrap_or_else(|| psd_text(target, "zedBaseUrl"));
    let private = allow_private(target, base);
    if public_feeds_off() && (base.is_empty() || !private) {
        return Vec::new();
    }
    let fetched = tokio::time::timeout(
        FAST_HTTP,
        busbar_executor::fetch_zed_models(
            base,
            token,
            user_id,
            psd_text(target, "organizationId"),
            psd_text(target, "systemId"),
            None,
            private,
        ),
    )
    .await;
    let catalog = match fetched {
        Ok(Ok(catalog)) => catalog,
        Ok(Err(error)) => {
            tracing::warn!(conn = %target.conn.id, %error, "zed catalog fetch failed");
            return Vec::new();
        }
        Err(_) => return Vec::new(),
    };
    catalog
        .into_iter()
        .filter(|model| !model.is_disabled && !model.id.is_empty())
        .map(|model| {
            let name = if model.display_name.is_empty() {
                model.id.clone()
            } else {
                model.display_name.clone()
            };
            // Everything Zed states is published, so a client never has to override a window,
            // an effort level or a capability the provider already described.
            LiveModel {
                id: model.id,
                name,
                context_length: model.max_token_count,
                max_output: model.max_output_tokens,
                capabilities: Some(LiveCapabilities {
                    thinking: model.supports_thinking,
                    agentic: model.supports_tools,
                    vision: model.supports_images,
                    context_window: model.max_token_count,
                    max_output: model.max_output_tokens,
                    thinking_levels: model.effort_levels,
                    thinking_default: model.effort_default,
                    thinking_can_disable: model.supports_disabling_thinking,
                }),
                limits_authoritative: model.max_token_count > 0 || model.max_output_tokens > 0,
                ..LiveModel::default()
            }
        })
        .collect()
}

// ---- Qoder ----

/// Go `qoderLiveIntOr`.
fn positive_or(value: Option<&Value>, fallback: i64) -> i64 {
    value
        .and_then(Value::as_f64)
        .filter(|number| *number > 0.0)
        .map_or(fallback, |number| number as i64)
}

/// Go `fetchQoderLiveCatalog`: the account's own signed model list, every key published —
/// `enable:false` ones included, which the IDE hides but the chat endpoint still routes.
async fn qoder(state: &ChatState, target: &Target, token: &str) -> Vec<LiveModel> {
    if token.is_empty() {
        return Vec::new();
    }
    let user_id = ["userId", "user_id", "id"]
        .into_iter()
        .map(|key| psd_text(target, key))
        .find(|id| !id.is_empty())
        .unwrap_or_default();
    let machine_id = ["machineId", "machine_id"]
        .into_iter()
        .map(|key| psd_text(target, key))
        .find(|id| !id.is_empty())
        .unwrap_or_default();
    let origin = state.live_catalog.config.endpoints.qoder.as_deref();
    let dialled = origin.unwrap_or_else(|| busbar_executor::qoder_model_list_url(&target.conn.provider, token));
    let private = allow_private(target, dialled);
    if !private && public_feeds_off() {
        return Vec::new();
    }
    let Ok(client) = state.http_pool.client(None, "", dialled, private).await else {
        return Vec::new();
    };
    let fetched = tokio::time::timeout(
        FAST_HTTP * 3,
        busbar_executor::fetch_qoder_account_models(
            &client,
            &target.conn.provider,
            token,
            user_id,
            machine_id,
            origin,
        ),
    )
    .await;
    let Ok(Some(entries)) = fetched else {
        return Vec::new();
    };

    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(entries.len() + 2);
    let mut add = |id: &str, name: &str, context: i64, max_output: i64, vision: bool, reasoning: bool| {
        if id.is_empty() || !seen.insert(id.to_owned()) {
            return;
        }
        out.push(LiveModel {
            id: id.to_owned(),
            name: (if name.is_empty() { id } else { name }).to_owned(),
            context_length: context,
            max_output,
            capabilities: Some(LiveCapabilities {
                vision,
                context_window: context,
                max_output,
                thinking_levels: if reasoning { vec!["high".into()] } else { Vec::new() },
                ..LiveCapabilities::default()
            }),
            limits_authoritative: context > 0 && max_output > 0,
            ..LiveModel::default()
        });
    };
    for entry in &entries {
        add(
            &first_non_empty_string(entry, &["key"]),
            entry
                .get("display_name")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            positive_or(entry.get("max_input_tokens"), 131_072),
            positive_or(entry.get("max_output_tokens"), 0),
            entry.get("is_vl").and_then(Value::as_bool).unwrap_or(false),
            entry
                .get("is_reasoning")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        );
    }
    // Upstream keeps these two aliases routable even when the account's catalog omits them.
    add("smodel", "Sonus", 131_072, 0, false, false);
    add("cmodel", "Cantus", 131_072, 0, false, false);
    out
}
