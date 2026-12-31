use async_trait::async_trait;
use busbar_core::{ClientFormat, Error, Result};

use std::time::Instant;

use busbar_db::repo::ProviderConnection;
pub use busbar_executor::ExecBody;
use busbar_executor::{
    ClaudeExecutor, ExecRequest, ExecResponse, OpenAiExecutor, Upstream, executor_for,
};
use busbar_providers::registry::{self, AuthScheme, ProviderFormat};

use crate::lanes::compat;
use serde_json::{Map, Value};

/// Whether a URL names this machine: `localhost` or a loopback address.
fn dials_loopback(url: &str) -> bool {
    use url::Host;
    match url::Url::parse(url).ok().as_ref().and_then(url::Url::host) {
        Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.to_canonical().is_loopback(),
        None => false,
    }
}

/// Whether the client's own wire (Messages, Responses) goes to the provider's endpoint for it.
/// AgentRouter is left out: its executor picks the endpoint per model, so a GPT model reaches
/// `/responses` and a Claude model `/messages` whatever the client speaks.
fn client_wire_lanes(
    provider: &str,
    overridden: bool,
    client: ClientFormat,
    config: Option<&registry::ProviderConfig>,
) -> (bool, bool) {
    let own = !overridden && provider != "agentrouter";
    (
        own && client == ClientFormat::Claude
            && config.is_some_and(|config| config.claude_messages_url.is_some()),
        own && client == ClientFormat::Responses
            && config.is_some_and(|config| config.responses_url.is_some()),
    )
}

/// Adds the request's cost to the usage of an answer an executor translated to Claude Messages.
/// Streams carry it already: the stream translator is seeded with the prices.
fn stamp_translated_claude_usage_cost(response: &mut ExecResponse, provider: &str, model: &str) {
    let Some(usage) = response.metrics.usage() else { return };
    let ExecBody::Buffered(body) = &mut response.body else { return };
    let Ok(mut translated) = serde_json::from_slice::<Value>(body) else { return };
    let Some(wire_usage) = translated.get_mut("usage") else { return };
    let before = wire_usage.clone();
    let pricing = busbar_translator::claude::PricingSeed::new(
        provider,
        model,
        std::sync::Arc::new(busbar_policy::pricing::WireCostEstimator),
    );
    pricing.stamp_wire_usage(&usage, wire_usage);
    if before != *wire_usage {
        *body = bytes::Bytes::from(translated.to_string());
    }
}

fn restore_fitted_tool_names(response: &mut ExecResponse, names: std::collections::HashMap<String, String>) {
    if names.is_empty() {
        return;
    }
    match std::mem::replace(&mut response.body, ExecBody::Buffered(bytes::Bytes::new())) {
        ExecBody::Buffered(body) => {
            response.body = ExecBody::Buffered(bytes::Bytes::from(
                busbar_translator::shared::fingerprint::restore_tool_names_in_payload(&body, &names),
            ));
        }
        ExecBody::Stream(stream) => {
            response.body = ExecBody::Stream(Box::pin(async_stream::try_stream! {
                let mut stream = stream;
                let mut carry = Vec::new();
                while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
                    carry.extend_from_slice(&chunk?);
                    while let Some(end) = carry.iter().position(|byte| *byte == b'\n') {
                        let line: Vec<u8> = carry.drain(..=end).collect();
                        yield bytes::Bytes::from(
                            busbar_translator::shared::fingerprint::restore_tool_names_in_payload(&line, &names),
                        );
                    }
                }
                if !carry.is_empty() {
                    yield bytes::Bytes::from(
                        busbar_translator::shared::fingerprint::restore_tool_names_in_payload(&carry, &names),
                    );
                }
            }));
        }
    }
}

#[derive(Debug, Clone)]
pub struct AttemptRequest {
    pub model: String,
    pub body: Value,
    pub stream: bool,
    pub client_format: ClientFormat,
}

#[async_trait]
pub trait ModelAttempt: Send + Sync {
    async fn attempt(&self, request: AttemptRequest) -> Result<ExecResponse>;

    /// A fresh combo pass starts: the previous pass's exclusions do not carry over.
    fn reset_pass(&self) {}

    /// Whether this combo member can still reach an account this pass.
    fn member_sendable(&self, _model: &str) -> bool {
        true
    }

    /// Persist a gateway failure scoped to this member, not sibling models.
    fn record_model_failure(&self, _model: &str, _failure: &crate::retry::UpstreamFailure) {}
}

/// A custom provider node row's routing data, used when the connection carries no baseUrl.
#[derive(Debug, Clone, Default)]
pub struct NodeRoute {
    /// The node row's `type` ("openai-compatible", "anthropic-compatible", ...).
    pub node_type: String,
    pub base_url: String,
    pub api_type: String,
    /// The node's display prefix; the gateway behind it never sees `<prefix>/`.
    pub prefix: String,
}

/// The id the compat wire tables key on. A node whose id carries no type prefix is keyed by its
/// stored node type, so an arbitrary id still picks its lane and wire.
fn node_wire_id<'a>(
    provider: &'a str,
    node: Option<&NodeRoute>,
) -> std::borrow::Cow<'a, str> {
    let Some(node) = node.filter(|node| {
        compat::NODE_WIRES
            .iter()
            .any(|wire| wire.node_type == node.node_type)
    }) else {
        return provider.into();
    };
    if registry::get(provider).is_some() || compat::is_compatible_node_provider(provider) {
        return provider.into();
    }
    format!("{}-{provider}", node.node_type).into()
}

pub struct ExecutorAttempt {
    pub connection: ProviderConnection,
    pub state: Option<crate::ChatState>,
    pub proxy_url: Option<String>,
    /// An edge relay the request is dialed through; the real URL rides in `x-relay-*` headers.
    pub relay_url: Option<String>,
    pub session_id: String,
    pub api_key_id: String,
    pub node: Option<NodeRoute>,
    /// The caller's `anthropic-beta` flags, merged into Anthropic Messages upstreams.
    pub client_anthropic_beta: String,
    /// The caller's `anthropic-version`, forwarded to Anthropic's own provider ids.
    pub client_anthropic_version: String,
    /// The caller headers the Claude Code detection and fingerprint read.
    pub client_fingerprint: crate::lanes::claude::ClientFingerprint,
    /// The `claudeCacheTTL` setting ("1h" or anything else for 5m) the prompt-cache anchors use.
    pub claude_cache_ttl: String,
    pub stream_recovery_enabled: bool,
    pub stream_length_continuation_enabled: bool,
    /// The request's jailbreak preset turns Gemini's safety filters off.
    pub gemini_safety: bool,
    pub provider_overrides: std::collections::BTreeMap<String, String>,
    pub custom_model_extra_body: Option<Map<String, Value>>,
    pub thinking: crate::thinking_pass::ThinkingPass,
    /// The custom node's own upstream wait bound: each wait for the next chunk of a stream.
    pub upstream_timeout: Option<std::time::Duration>,
}

#[async_trait]
impl ModelAttempt for ExecutorAttempt {
    async fn attempt(&self, request: AttemptRequest) -> Result<ExecResponse> {
        let mut data: Map<String, Value> =
            serde_json::from_str(&self.connection.data).map_err(Error::from)?;
        if self.gemini_safety {
            data.insert(busbar_executor::GEMINI_SAFETY_KEY.into(), Value::Bool(true));
        }
        let mut acp_credentials = None;
        if self.connection.provider == crate::lanes::acp::AGY_ACP_PROVIDER
            && let Some(state) = &self.state
        {
            let credentials = Box::pin(crate::lanes::acp::resolve_acp_credentials(
                state,
                &data,
                &self.connection.id,
            ))
            .await
            // Go `acpError`: a credential failure is a bad gateway, not a bad request.
            .map_err(|message| Error::Upstream {
                status: 502,
                body: serde_json::json!({"error":{"message":format!("agy-acp: {message}"),"type":"api_error"}})
                    .to_string(),
            })?;
            data.insert("accessToken".into(), Value::String(credentials.access_token.clone()));
            data.insert("refreshToken".into(), Value::String(credentials.refresh_token.clone()));
            acp_credentials = Some(credentials.access_token);
        }
        let provider_data = data.get("providerSpecificData").and_then(Value::as_object);
        let api_key = data
            .get("apiKey")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let access_token = data
            .get("accessToken")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let credential = acp_credentials.unwrap_or_else(|| resolve_provider_auth_token(
            &self.connection.provider,
            api_key,
            access_token,
            provider_data
                .and_then(|value| value.get("authMethod"))
                .and_then(Value::as_str),
        ));
        let credential = normalize_provider_token(&self.connection.provider, &credential);
        // Busbar stores some connections under a name that is an alias here (`qwen-cloud`).
        let provider = match self.connection.provider.as_str() {
            id if registry::get(id).is_some() => id,
            id => registry::resolve_alias(id),
        };
        // Go `tryForwardWithConnection`: nothing leaves the gateway unauthenticated.
        if credential.is_empty()
            && !crate::conn_data::parse_connection_data(&self.connection.data)
                .is_some_and(|data| crate::fallback::connection_can_authenticate(provider, &data))
        {
            return Err(Error::Upstream {
                status: 401,
                body: r#"{"error":{"message":"no API key found","type":"auth_error","code":401}}"#.into(),
            });
        }
        let wire_id = node_wire_id(provider, self.node.as_ref());
        let wire_id = wire_id.as_ref();
        let config = registry::get(provider);
        // providerSpecificData.baseUrl is where the dashboard stores a per-connection
        // endpoint override, so it backs up the top-level key.
        let override_url = data
            .get("baseUrl")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
            .or_else(|| {
                provider_data
                    .and_then(|psd| psd.get("baseUrl"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|url| !url.is_empty())
            });
        let connection_api_type = provider_data
            .and_then(|psd| psd.get("apiType"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let node_format = compat::compatible_node_format(wire_id);
        let format = config
            .and_then(|config| config.format)
            .or(node_format)
            .unwrap_or(ProviderFormat::OpenAi);
        let base_url = if let Some(url) = override_url {
            // A node's baseUrl is a prefix; any other override is completed to a
            // chat-completions route only for OpenAI-wire providers.
            if compat::is_compatible_node_provider(wire_id) {
                compat::compatible_node_lane_url(wire_id, connection_api_type, url)
            } else if format == ProviderFormat::OpenAi {
                compat::chat_completions_url(url)
            } else {
                url.to_owned()
            }
        } else if let Some(base) = config.and_then(|config| config.base_url) {
            base.to_owned()
        } else if let Some(node) = self.node.as_ref().filter(|node| !node.base_url.is_empty()) {
            compat::compatible_node_lane_url(wire_id, &node.api_type, &node.base_url)
        } else {
            return Err(Error::bad_request(format!(
                "provider {provider:?} has no baseUrl in connection data and is not in KnownProviders"
            )));
        };
        let node_api_type = if connection_api_type.is_empty() {
            self.node.as_ref().map_or("", |node| node.api_type.as_str())
        } else {
            connection_api_type
        };
        let base_url = cloudflare_account_url(
            &base_url,
            provider_data,
            std::env::var("CLOUDFLARE_ACCOUNT_ID").ok().as_deref(),
        )?;
        let format = if compat::is_compatible_node_provider(wire_id)
            && compat::compatible_node_lane(wire_id, node_api_type) == "/responses"
        {
            ProviderFormat::OpenAiResponses
        } else {
            format
        };
        // Go `isAnthropicUpstream` and the OAuth rule in `fallback_forward.go`: Anthropic's own
        // ids declare no wire in the registry, so the endpoint and the client decide. A Messages
        // client keeps its Claude body whatever the base URL is; a Chat or Responses client is
        // converted only when the endpoint is Anthropic's own API, otherwise the body goes out
        // untouched in Chat Completions.
        let anthropic_provider = matches!(provider, "claude" | "anthropic");
        let is_anthropic = anthropic_provider && is_anthropic_messages_url(&base_url);
        let oauth = is_anthropic
            && ((api_key.is_empty() && !access_token.is_empty()) || api_key.contains("sk-ant-oat"));
        // A subscription token is only good on Anthropic's Messages API, so it implies that wire
        // whatever host a gateway or relay puts in front of it.
        let subscription_token = anthropic_provider && credential.contains("sk-ant-oat");
        let format = if anthropic_provider
            && (request.client_format == ClientFormat::Claude || is_anthropic || subscription_token)
        {
            ProviderFormat::Claude
        } else {
            format
        };
        let base_url = if oauth {
            append_beta_query(&base_url)
        } else {
            base_url
        };
        let overridden = override_url.is_some();
        // A provider that declares a Messages or Responses endpoint of its own serves a client of
        // that wire on it, with the body kept in the client's wire (Go `withClaudeMessagesLane`,
        // `withResponsesLane`). A connection that replaced the host named its own chat route.
        let (claude_lane, responses_lane) =
            client_wire_lanes(provider, overridden, request.client_format, config);
        let format = if claude_lane {
            ProviderFormat::Claude
        } else if responses_lane {
            ProviderFormat::OpenAiResponses
        } else {
            format
        };
        // The reroute stays on the configured host, so the credential never leaves it.
        let tools_url = (format == ProviderFormat::OpenAi
            && (provider == "openai" || wire_id.starts_with("openai-compatible-"))
            && compat::needs_responses_for_tools(&request.model, &request.body))
        .then(|| base_url.strip_suffix("/chat/completions"))
        .flatten()
        .map(|root| format!("{root}/responses"));
        let (format, base_url) = match tools_url {
            Some(url) => (ProviderFormat::OpenAiResponses, url),
            None => (format, base_url),
        };
        let mut request = request;
        request.model = self.thinking.apply(
            &mut request.body,
            provider,
            &request.model,
            request.client_format,
            format,
        );
        let base_url = base_url.as_str();
        let (auth_header, auth_scheme) = if oauth {
            (Some("Authorization".to_owned()), AuthScheme::Bearer)
        } else if claude_lane
            && let Some(header) = config.and_then(|config| config.claude_auth_header)
        {
            // The Messages endpoint may read a different credential header than the chat lane.
            (
                Some(header.to_owned()),
                config
                    .and_then(|config| config.claude_auth_scheme.or(config.auth_scheme))
                    .unwrap_or(AuthScheme::Bearer),
            )
        } else {
            (
                config
                    .map(|config| config.auth_header.map(str::to_owned))
                    .unwrap_or_else(|| Some("Authorization".to_owned())),
                config
                    .and_then(|config| config.auth_scheme)
                    .unwrap_or(AuthScheme::Bearer),
            )
        };
        let request_client_format = request.client_format;
        let long_decode_stream = request.stream
            && self.connection.provider == "antigravity"
            && crate::lanes::gemini_continuation::wants_long_decode_stream(
                &request.model,
                &request.body,
            );
        let mut body = request.body.clone();
        if let Some(model) = body.get("model").and_then(Value::as_str)
            && let std::borrow::Cow::Owned(wire_model) =
                crate::resolution::wire_model_for_node(provider, self.node.as_ref(), model)
        {
            body["model"] = Value::String(wire_model);
        }
        // Perch maps its own ids.
        if provider != "perch"
            && let Some(model) = body.get("model").and_then(Value::as_str)
        {
            body["model"] = Value::String(busbar_providers::models::provider_model_upstream_id(provider, model));
        }
        // Strict pattern validation runs on every non-Claude wire; Gemini's OpenAI-compatible
        // endpoint also gets the structural tool-schema cleanup (Go `fallback_forward.go`).
        if request.client_format != ClientFormat::Claude && format != ProviderFormat::Claude {
            crate::lanes::body_shape::sanitize_outbound_tool_schemas(&mut body, provider);
        }
        if crate::lanes::body_shape::should_sanitize_openai_tools(config)
            && body.get("tools").is_some()
            && let Ok(sanitized) =
                busbar_translator::shared::schema::sanitize_openai_tools(&serde_json::to_vec(&body)?)
            && let Ok(sanitized) = serde_json::from_slice::<Value>(&sanitized)
        {
            body = sanitized;
        }
        // Go `fallback_forward.go` gates MCP deduplication on the incoming client wire, before
        // Claude OAuth cloaking renames declared tools.
        if request_client_format == ClientFormat::Claude {
            let encoded = serde_json::to_vec(&body)?;
            let deduped = busbar_translator::shared::dedupe_claude_mcp_tools(&encoded);
            if deduped.len() != encoded.len() {
                body = serde_json::from_slice(&deduped)?;
            }
        }
        let mut fitted_tool_names = std::collections::HashMap::new();
        // Go `fallback_forward.go`, last point before dispatch: DeepSeek answers 400 to a repeated
        // tool name and to an assistant turn that does not echo `reasoning_content`.
        busbar_translator::shared::tool_dedupe::dedupe_tools_deepseek_value(&mut body, &request.model);
        if format != ProviderFormat::Claude
            && config.is_none_or(|config| config.claude_messages_url.is_none())
            && let Some(object) = body.as_object_mut()
        {
            busbar_executor::inject_reasoning_content_into(object, provider);
        }
        // A model whose capabilities declare forcedToolChoice:false rejects every pin but
        // auto/required/none with a hard 400 (Go `fallback_forward.go`).
        if format != ProviderFormat::Claude
            && config.is_none_or(|config| config.claude_messages_url.is_none())
            && !busbar_providers::caps::get_capabilities_for_model(
                provider,
                body.get("model").and_then(Value::as_str).unwrap_or(&request.model),
            )
            .can_force_tool_choice()
        {
            // A Messages body keeps its own form: GitHub sends it to its Messages address as it is.
            if request.client_format == ClientFormat::Claude {
                crate::lanes::claude::downgrade_forced_tool_choice(&mut body);
            } else {
                busbar_executor::downgrade_forced_tool_choice(&mut body);
            }
        }
        if crate::image_inline::wants_inline_images(provider, &request.model, config) {
            crate::image_inline::inline_remote_images(&mut body).await;
        }
        if let Some(body) = body.as_object_mut() {
            let account_fast = provider_data.and_then(|psd| psd.get("codexFastMode"));
            crate::lanes::codex::apply_fast_mode(
                body,
                provider,
                self.thinking.request_suffix.tier.as_deref(),
                account_fast == Some(&Value::Bool(true)),
            );
        }
        // Go `fallback_forward.go`: the last word on a Chat-wire body. Messages and Responses
        // clients are filtered by the executor once it has converted them.
        if request.client_format == ClientFormat::Chat
            && !matches!(format, ProviderFormat::GeminiNative | ProviderFormat::GeminiCli)
            && crate::thinking_pass::target_wire(provider, &request.model, request.client_format, format)
                == "openai"
        {
            busbar_executor::filter_chat_body(provider, &request.model, &mut body)?;
        }
        if busbar_providers::registry::resolve_alias(provider) == busbar_db::repo::EXTRA_BODY_PROVIDER
            && format == ProviderFormat::OpenAi
            && let Some(extra) = &self.custom_model_extra_body
            && let Some(outgoing) = body.as_object_mut()
        {
            outgoing.extend(busbar_db::repo::filter_extra_body(extra));
        }
        let mut headers = config
            .map(|config| {
                config
                    .static_headers
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if config.is_some_and(|config| {
            config.computed_headers == Some(busbar_providers::registry::ComputedHeaders::GitHubCopilotChat)
        }) {
            headers.extend(
                busbar_providers::registry::github_copilot_chat_headers("", "")
                    .into_iter()
                    .collect::<Vec<_>>(),
            );
        }
        // The billing block and the `User-Agent` must name the same CLI version; the cached value
        // never makes a request wait for npm.
        let cli_version = (provider == "claude").then(crate::lanes::claude_version::current);
        if let Some(version) = &cli_version
            && let Some((_, agent)) = headers
                .iter_mut()
                .find(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
        {
            *agent = crate::lanes::claude_version::apply_user_agent_version(agent, version);
        }
        // Go `withCodexIdentity`: the live `codex_cli_rs` version, never below the bundled one.
        if provider == "codex" {
            let (agent, version) = crate::lanes::codex_version::identity_headers();
            for (name, value) in &mut headers {
                if name.eq_ignore_ascii_case("user-agent") {
                    value.clone_from(&agent);
                } else if name.eq_ignore_ascii_case("version") {
                    value.clone_from(&version);
                }
            }
        }
        // Go `withClineIdentity`: cline/clinepass present the 9Router client identity on every request.
        if matches!(provider, "cline" | "clinepass") {
            let configured = headers.drain(..).collect::<std::collections::BTreeMap<_, _>>();
            headers = busbar_providers::registry::cline_identity_headers(
                env!("CARGO_PKG_VERSION"),
                busbar_providers::registry::node_platform_for(std::env::consts::OS),
                "v22.0.0",
                &configured,
            )
            .into_iter()
            .collect();
        }
        if claude_lane
            && !headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("anthropic-version"))
        {
            headers.push(("anthropic-version".into(), ANTHROPIC_API_VERSION.into()));
        }
        let subscription_lane = format == ProviderFormat::Claude
            && (oauth || credential.contains("sk-ant-oat"));
        let account_uuid = if subscription_lane && is_anthropic {
            crate::lanes::claude_account::account_uuid(
                &self.connection.id,
                &credential,
                self.proxy_url.as_deref(),
                cli_version
                    .as_deref()
                    .unwrap_or(crate::lanes::claude_version::DEFAULT_CLI_VERSION),
            )
            .await
        } else {
            None
        };
        if anthropic_provider && format == ProviderFormat::Claude {
            if !headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("anthropic-version"))
            {
                headers.push(("anthropic-version".into(), ANTHROPIC_API_VERSION.into()));
            }
            // Go `fallback_forward.go`: a claude-* model on an Anthropic id carries these flags
            // when the registry names none.
            if request.model.starts_with("claude-")
                && !headers
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case("anthropic-beta"))
            {
                headers.push((
                    "Anthropic-Beta".into(),
                    "prompt-caching-scope-2026-01-05, context-management-2025-06-27".into(),
                ));
            }
        }
        // Go `chat_messages.go`: a Messages-compatible provider that wants every tool typed (MiniMax)
        // gets `type: "custom"` on the ones that carry none.
        if request.client_format == ClientFormat::Claude
            && format == ProviderFormat::Claude
            && subscription_lane
            && !anthropic_provider
        {
            let mut final_body = body.clone();
            let tool_names = crate::lanes::claude::cloak_tools(&mut final_body);
            body = final_body;
            let _ = tool_names;
        }
        if request.client_format == ClientFormat::Claude
            && format == ProviderFormat::Claude
            && config.is_some_and(|config| config.require_claude_tool_type)
        {
            body = busbar_translator::claude::default_tool_types(&body);
        }
        // Go `chat_messages.go` / `fallback_forward.go`: a Messages body going to Anthropic's ids
        // carries the prompt-cache anchors.
        if anthropic_provider
            && format == ProviderFormat::Claude
            && request.client_format == ClientFormat::Claude
        {
            let length = serde_json::to_vec(&body).map_or(0, |bytes| bytes.len());
            body = busbar_translator::claude::anchor_claude_cache(&body, length, &self.claude_cache_ttl);
        }
        // Go `fallback_forward.go`: Anthropic's own endpoint refuses a forced tool_choice under
        // thinking, `top_k`, and `top_p` next to `temperature` or low under thinking.
        if is_anthropic && request.client_format == ClientFormat::Claude {
            crate::lanes::claude::sanitize_request_params(&mut body, provider);
        }
        if let Some(object) = body.as_object_mut() {
            fitted_tool_names = busbar_translator::shared::fit_names_in_map(object, provider);
        }
        // The caller's own beta flags ride along instead of being dropped. The gate is the wire,
        // not the host (Go `fallback_forward.go`): the Claude lanes assemble the header per
        // request, every other Messages lane merges into its static list, and MiniMax Code pins
        // its own header set and takes neither.
        let client_beta = self.client_anthropic_beta.trim();
        let minimax_code = matches!(provider, "minimax-code" | "minimax-code-global");
        let upstream_claude = format == ProviderFormat::Claude
            || config.is_some_and(|config| config.claude_messages_url.is_some());
        let assemble_betas = !minimax_code && is_claude_beta_lane(wire_id, &request.model);
        if assemble_betas {
            // The subscription lane assembles it from the final body, inside the executor.
            if !subscription_lane {
                let beta = crate::lanes::claude::select_betas(
                    &request.model,
                    &body,
                    crate::lanes::claude::BetaOptions {
                        oauth: oauth || credential.contains("sk-ant-oat"),
                        first_party: provider == "claude",
                        client_beta: Some(client_beta),
                        client: Some(&self.client_fingerprint),
                    },
                );
                set_header(&mut headers, "anthropic-beta", beta);
            }
        } else if !minimax_code && !client_beta.is_empty() && upstream_claude {
            let current = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("anthropic-beta"))
                .map_or("", |(_, value)| value.as_str());
            let merged = merge_anthropic_beta(&[current, client_beta]);
            set_header(&mut headers, "anthropic-beta", merged);
        }
        // Go: the caller's own version beats the default on Anthropic's ids, whatever the host.
        let client_version = self.client_anthropic_version.trim();
        if anthropic_provider && !client_version.is_empty() {
            set_header(&mut headers, "anthropic-version", client_version.to_owned());
        }
        headers.extend(
            self.provider_overrides
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
        if let Some(custom) = data.get("headers").and_then(Value::as_object) {
            headers.extend(custom.iter().filter_map(|(key, value)| {
                value.as_str().map(|value| (key.clone(), value.to_owned()))
            }));
        }
        let finalizer: Option<busbar_executor::ClaudeFinalizer> = subscription_lane.then(|| {
            let lane = std::sync::Arc::new(crate::lanes::claude::SubscriptionLane {
                provider: provider.to_owned(),
                model: request.model.clone(),
                credential: credential.clone(),
                session_id: self.session_id.clone(),
                connection_id: self.connection.id.clone(),
                version: cli_version
                    .clone()
                    .unwrap_or_else(crate::lanes::claude_version::current),
                account_uuid,
                oauth,
                assemble_betas,
                client_beta: client_beta.to_owned(),
                client: self.client_fingerprint.clone(),
                cache_ttl: self.claude_cache_ttl.clone(),
                operator_headers: self
                    .provider_overrides
                    .keys()
                    .cloned()
                    .chain(
                        data.get("headers")
                            .and_then(Value::as_object)
                            .into_iter()
                            .flat_map(|custom| custom.keys().cloned()),
                    )
                    .collect(),
            });
            std::sync::Arc::new(move |body: &mut Value| lane.finalize(body)) as busbar_executor::ClaudeFinalizer
        });
        // A Chat or Responses client cannot mark what Claude should cache, and without marks every
        // turn pays the full price for the whole conversation again.
        let cached_provider = anthropic_provider || provider == "github";
        let finalizer = finalizer.or_else(|| {
            (cached_provider && request_client_format != ClientFormat::Claude).then(|| {
                let ttl = self.claude_cache_ttl.clone();
                std::sync::Arc::new(move |body: &mut Value| {
                    *body = busbar_translator::claude::anchor_converted_cache(body, &ttl);
                    busbar_executor::ClaudeFinish::default()
                }) as busbar_executor::ClaudeFinalizer
            })
        });
        let mut effective_headers = http::HeaderMap::new();
        for (name, value) in headers {
            let name = http::header::HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
                Error::bad_request(format!("invalid upstream header name: {error}"))
            })?;
            let value = http::header::HeaderValue::from_str(&value).map_err(|error| {
                Error::bad_request(format!("invalid upstream header value: {error}"))
            })?;
            effective_headers.insert(name, value);
        }
        let headers = effective_headers
            .into_iter()
            .filter_map(|(name, value)| {
                Some((name?.as_str().to_owned(), value.to_str().ok()?.to_owned()))
            })
            .collect::<Vec<_>>();
        let upstream = Upstream {
            url: lane_url(provider, base_url, overridden, request.client_format),
            format,
            auth_header,
            auth_scheme,
            headers,
        };
        // Go `executorFor`: a custom JSON node dispatches on the connection's stored apiType, not
        // the registry, and its executor reads the node's own configuration.
        let custom_json = provider_data.is_some_and(busbar_policy::customjson::is_connection);
        let mut conn_data = if custom_json {
            provider_data.cloned().unwrap_or_default()
        } else {
            // Go hands executors `providerSpecificData` as their connection data; keep the
            // top-level keys they already read and add the nested ones (accessKeyId,
            // freePiAutoReset, ...).
            let nested = provider_data.cloned().unwrap_or_default();
            let mut merged = data;
            for (key, value) in nested {
                merged.entry(key).or_insert(value);
            }
            merged
        };
        // Go `WithAllowLoopback`: a provider that is local by design may dial its own loopback
        // daemon even where private networking is otherwise closed.
        if registry::get(provider).is_some_and(|config| config.local_by_design)
            && dials_loopback(&upstream.url)
        {
            conn_data.insert("allowPrivateNetworking".into(), Value::Bool(true));
        }
        // Go keeps the relay on the connection's client, so the request is built for the real
        // endpoint and the relay moves the dial at send time. An operator-stored `relayUrl` in the
        // provider data is not a relay assignment.
        match &self.relay_url {
            Some(relay) => {
                conn_data.insert(busbar_executor::relay::RELAY_KEY.into(), Value::String(relay.clone()));
            }
            None => {
                conn_data.remove(busbar_executor::relay::RELAY_KEY);
            }
        }
        if provider == "codex" && self.client_fingerprint.codex_lite {
            conn_data.insert("responsesLite".into(), Value::Bool(true));
        }
        if let Some(bound) = self.upstream_timeout {
            // The executors' stall watchdog reads this key; it resets on every chunk.
            conn_data.insert("stallTimeoutMs".into(), Value::from(bound.as_millis() as u64));
        }
        // Read after the names were fitted: the answer is translated before they are restored.
        let own_tools = if request_client_format == ClientFormat::Claude {
            busbar_translator::shared::sanitize::own_schema_tools(&body)
        } else {
            Default::default()
        };
        let exec_request = ExecRequest {
            provider: provider.to_owned(),
            model: request.model.clone(),
            upstream,
            credential,
            body,
            stream: request.stream,
            client_format: request.client_format,
            stream_recovery_enabled: self.stream_recovery_enabled,
            stream_length_continuation_enabled: self.stream_length_continuation_enabled,
            connection_id: self.connection.id.clone(),
            auth_type: self.connection.auth_type.clone(),
            api_key_id: self.api_key_id.clone(),
            session_id: self.session_id.clone(),
            conn_data,
            proxy_url: self.proxy_url.clone(),
            started: Instant::now(),
        };
        let route = busbar_executor::proxy_log::route(
            self.relay_url.as_deref(),
            self.proxy_url.as_deref(),
            &exec_request.upstream.url,
        );
        // The hosted web tools of an OpenCode lane run on behalf of this request's key.
        let dispatch = Box::pin(crate::request_key::scope(self.api_key_id.clone(), async {
        if long_decode_stream {
            let initial = busbar_executor::gemini_stream_hop(exec_request.clone(), None).await?;
            let hop_request = exec_request.clone();
            Ok(crate::lanes::gemini_continuation::follow_exec_response(
                initial,
                &hop_request,
                move |token| {
                    let request = exec_request.clone();
                    async move { busbar_executor::gemini_stream_hop(request, Some(token)).await }
                },
            ))
        } else if custom_json {
            busbar_executor::Executor::execute(&busbar_executor::CustomJsonExecutor, exec_request).await
        } else if anthropic_provider {
            // Anthropic's own ids dispatch on the wire resolved above, not on the provider id.
            if format == ProviderFormat::Claude {
                let execution = busbar_executor::Executor::execute(&ClaudeExecutor, exec_request);
                match finalizer {
                    Some(finalizer) => busbar_executor::with_claude_finalizer(finalizer, execution).await,
                    None => execution.await,
                }
            } else {
                busbar_executor::Executor::execute(&OpenAiExecutor, exec_request).await
            }
        } else if claude_lane {
            busbar_executor::Executor::execute(&ClaudeExecutor, exec_request).await
        } else if config.is_none() && !compat::is_compatible_node_provider(provider) {
            // Go has no executor for a node id outside the registry and the node prefixes.
            if format == ProviderFormat::Claude {
                busbar_executor::Executor::execute(&ClaudeExecutor, exec_request).await
            } else {
                busbar_executor::Executor::execute(&OpenAiExecutor, exec_request).await
            }
        } else {
            let executor = executor_for(provider);
            let execution = executor.execute(exec_request);
            match finalizer {
                Some(finalizer) => busbar_executor::with_claude_finalizer(finalizer, execution).await,
                None => execution.await,
            }
        }
        }));
        let response = busbar_executor::proxy_log::attempt(route, &self.connection.id, dispatch).await?;
        let mut response =
            busbar_executor::fit_client_wire(response, request_client_format, provider, &request.model, own_tools)?;
        if request_client_format == ClientFormat::Claude && format != ProviderFormat::Claude {
            stamp_translated_claude_usage_cost(&mut response, provider, &request.model);
        }
        restore_fitted_tool_names(&mut response, fitted_tool_names);
        Ok(response)
    }
}

/// Resolve provider credentials using provider-specific precedence; Antigravity and Gemini CLI
/// refresh access tokens independently of the mirrored `apiKey` copy.
pub fn resolve_provider_auth_token(
    provider: &str,
    api_key: &str,
    access_token: &str,
    kiro_auth_method: Option<&str>,
) -> String {
    if provider == "kiro" {
        if kiro_auth_method == Some("api_key") && !api_key.is_empty() {
            api_key
        } else if !access_token.is_empty() {
            access_token
        } else {
            api_key
        }
    } else if matches!(provider, "antigravity" | "gemini-cli" | "agy-acp") && !access_token.is_empty() {
        access_token
    } else if !api_key.is_empty() {
        api_key
    } else {
        access_token
    }
    .to_owned()
}

/// Go `NormalizeProviderToken`: only a Cline OAuth WorkOS JWT takes the `workos:` prefix;
/// ClinePass API keys and other Cline tokens ride plain Bearer.
pub fn normalize_provider_token(provider: &str, token: &str) -> String {
    if !matches!(provider, "cline" | "clinepass") || token.is_empty() {
        return token.to_owned();
    }
    let token = token.trim();
    let is_workos_jwt = !token.starts_with("workos:")
        && token.starts_with("eyJ")
        && token.find('.').is_some_and(|dot| {
            dot > 3
                && token[..dot]
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        });
    if is_workos_jwt {
        format!("workos:{token}")
    } else {
        token.to_owned()
    }
}

const ANTHROPIC_API_VERSION: &str = "2023-06-01";

/// Go `isAnthropicUpstream`: the endpoint is Anthropic's own Messages API.
pub fn is_anthropic_messages_url(url: &str) -> bool {
    const OFFICIAL: &str = "https://api.anthropic.com/v1/messages";
    url == OFFICIAL || url.strip_prefix(OFFICIAL).is_some_and(|rest| rest.starts_with('?'))
}

/// Go `appendBetaQuery`.
pub fn append_beta_query(url: &str) -> String {
    if url.contains("beta=true") {
        url.to_owned()
    } else if url.contains('?') {
        format!("{url}&beta=true")
    } else {
        format!("{url}?beta=true")
    }
}

/// Go `claudeIsClaudeBetaLane`: the lanes whose `Anthropic-Beta` is assembled per request.
fn is_claude_beta_lane(provider: &str, model: &str) -> bool {
    provider == "claude"
        || (provider.starts_with("anthropic-compatible-") && model.starts_with("claude-"))
}

/// Go `providers.MergeAnthropicBeta`: ordered, de-duplicated union of comma-separated flag lists.
pub fn merge_anthropic_beta(values: &[&str]) -> String {
    let mut merged: Vec<&str> = Vec::new();
    for flag in values
        .iter()
        .flat_map(|value| value.split(','))
        .map(str::trim)
    {
        if !flag.is_empty() && !merged.contains(&flag) {
            merged.push(flag);
        }
    }
    merged.join(",")
}

fn set_header(headers: &mut Vec<(String, String)>, name: &str, value: String) {
    if let Some((_, existing)) = headers
        .iter_mut()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
    {
        *existing = value;
    } else {
        headers.push((name.to_owned(), value));
    }
}

/// The URL an attempt dials: a connection's own `baseUrl` wins, otherwise the client's wire
/// picks the provider's Messages or Responses lane over the chat-completions default.
pub fn lane_url(
    provider: &str,
    base: &str,
    overridden: bool,
    client_format: ClientFormat,
) -> String {
    if overridden {
        return base.into();
    }
    let config = registry::get(provider);
    if client_format == ClientFormat::Claude
        && let Some(url) = config.and_then(|config| config.claude_messages_url)
    {
        return url.into();
    }
    if client_format == ClientFormat::Responses
        && let Some(url) = config.and_then(|config| config.responses_url)
    {
        return url.into();
    }
    base.into()
}

fn cloudflare_account_url(
    base_url: &str,
    provider_data: Option<&Map<String, Value>>,
    env_account_id: Option<&str>,
) -> Result<String> {
    if !base_url.contains("{accountId}") {
        return Ok(base_url.to_owned());
    }
    let account_id = provider_data
        .and_then(|data| data.get("accountId"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .or(env_account_id)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| Error::bad_request("cloudflare-ai requires accountId in providerSpecificData (the Account ID field in the dashboard or CLOUDFLARE_ACCOUNT_ID env var)"))?;
    Ok(base_url.replacen("{accountId}", account_id, 1))
}

impl ExecutorAttempt {
    pub fn new(connection: ProviderConnection) -> Self {
        Self {
            connection,
            state: None,
            proxy_url: None,
            relay_url: None,
            session_id: String::new(),
            api_key_id: String::new(),
            node: None,
            client_anthropic_beta: String::new(),
            client_anthropic_version: String::new(),
            client_fingerprint: Default::default(),
            claude_cache_ttl: String::new(),
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            provider_overrides: std::collections::BTreeMap::new(),
            custom_model_extra_body: None,
            thinking: Default::default(),
            gemini_safety: false,
            upstream_timeout: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agentrouter_executor_picks_the_lane_not_the_client_wire() {
        let lanes = |provider: &str, client| {
            client_wire_lanes(provider, false, client, registry::get(provider))
        };
        // Another provider that declares the endpoint still serves a client on its own wire.
        let with = |has: fn(&registry::ProviderConfig) -> bool| {
            registry::iter()
                .find(|(id, config)| *id != "agentrouter" && has(config))
                .map(|(id, _)| id)
                .expect("a provider with the endpoint")
        };
        assert!(lanes(with(|config| config.claude_messages_url.is_some()), ClientFormat::Claude).0);
        assert!(lanes(with(|config| config.responses_url.is_some()), ClientFormat::Responses).1);
        for client in [ClientFormat::Claude, ClientFormat::Responses, ClientFormat::Chat] {
            assert_eq!(lanes("agentrouter", client), (false, false), "{client:?}");
        }
    }

    // go: internal/handlers/chat/connections_test.go::TestGetProviderConfigCloudflareAccountID
    #[test]
    fn cloudflare_account_id_resolves_connection_then_environment_fallbacks() {
        for (name, account_id, env_override, expected_url, expected_error) in [
            (
                "connection account ID",
                "abc123def456",
                "",
                Some("https://api.cloudflare.com/client/v4/accounts/abc123def456/ai/v1/chat/completions"),
                None,
            ),
            (
                "environment fallback",
                "",
                "envfallback789",
                Some("https://api.cloudflare.com/client/v4/accounts/envfallback789/ai/v1/chat/completions"),
                None,
            ),
            ("missing account ID", "", "", None, Some("requires accountId")),
            (
                "trimmed empty connection ID falls back to environment",
                "  ",
                "trimmed789",
                Some("https://api.cloudflare.com/client/v4/accounts/trimmed789/ai/v1/chat/completions"),
                None,
            ),
        ] {
            let mut provider_data = Map::new();
            assert_eq!(
                cloudflare_account_url("https://example.com/v1/chat/completions", None, None)
                    .expect("URL without an account placeholder"),
                "https://example.com/v1/chat/completions",
            );
            if !account_id.is_empty() {
                provider_data.insert(
                    "accountId".into(),
                    Value::String(account_id.trim().to_owned()),
                );
            }
            match cloudflare_account_url(
                "https://api.cloudflare.com/client/v4/accounts/{accountId}/ai/v1/chat/completions",
                Some(&provider_data),
                (!env_override.is_empty()).then_some(env_override),
            ) {
                Ok(url) => {
                    assert_eq!(expected_error, None, "{name}");
                    assert_eq!(Some(url.as_str()), expected_url, "{name}");
                }
                Err(error) => {
                    assert_eq!(expected_url, None, "{name}");
                    assert!(
                        error.to_string().contains(expected_error.unwrap_or_default()),
                        "{name}: {error}"
                    );
                }
            }
        }
    }
}
