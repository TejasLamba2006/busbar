//! Provider dispatch for `GET /api/usage/{connectionId}`.

use reqwest::Client;
use serde_json::Value;

use super::{
    UsageResult, antigravity, autoclaw, claude, clinepass, cloudflare, codebuddy, codex,
    connection_base_url, cursor, deepseek, first_non_empty, free_pi, freebuff, glm, google_ai_plan,
    grokcli, groq_commandcode, jarvislabs, kiro, minimax, ollama, opencode_zen, opendesign,
    openrouter, psd_str, qoder, usage_creds, zcode, zed,
};

/// Upstream URLs; tests point individual fields at a local server.
pub(crate) struct Endpoints {
    pub cloudflare: String,
    pub deepseek: String,
    pub(in crate::usage) deeprelay: deepseek::DeepRelayUrls,
    pub groq: String,
    pub command_code: String,
    pub(in crate::usage) ollama: ollama::OllamaUrls,
    pub qoder: String,
    pub qoder_cn: String,
    pub codebuddy: String,
    pub(in crate::usage) kiro: kiro::KiroHosts,
    pub codex: busbar_chat::codexquota::Endpoints,
    pub claude: claude::ClaudeUrls,
    pub opencode_zen: String,
    pub clinepass: String,
    pub(in crate::usage) glm: glm::GlmUrls,
    pub(in crate::usage) jarvislabs: jarvislabs::JarvislabsUrls,
    pub synthetic: String,
    pub zed: String,
    pub(in crate::usage) opendesign: opendesign::OpenDesign,
    pub(in crate::usage) openrouter: openrouter::OpenRouterUrls,
    pub(in crate::usage) antigravity: antigravity::Hosts,
    pub(in crate::usage) cursor: cursor::Urls,
    pub zcode: String,
    pub autoclaw: String,
    pub google_ai_plan: String,
    /// Base of Anthropic's `reset_rate_limits` claim endpoint.
    pub claude_reset_claim: String,
    pub(in crate::usage) grok_cli: grokcli::Urls,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            cloudflare: "https://api.cloudflare.com/client/v4/graphql".into(),
            deepseek: "https://api.deepseek.com/user/balance".into(),
            deeprelay: deepseek::DeepRelayUrls::default(),
            groq: "https://api.groq.com/openai/v1/models".into(),
            command_code: "https://api.commandcode.ai".into(),
            ollama: ollama::OllamaUrls::default(),
            qoder: qoder::USAGE_URL.into(),
            qoder_cn: qoder::USAGE_URL_CN.into(),
            codebuddy: codebuddy::METER_URL.into(),
            kiro: kiro::KiroHosts::default(),
            codex: busbar_chat::codexquota::Endpoints::default(),
            claude: claude::ClaudeUrls::default(),
            opencode_zen: opencode_zen::USAGE_URL.into(),
            clinepass: clinepass::USAGE_URL.into(),
            glm: glm::GlmUrls::default(),
            jarvislabs: jarvislabs::JarvislabsUrls::default(),
            synthetic: "https://api.synthetic.new/v2/quotas".into(),
            zed: zed::CLOUD_BASE_URL.into(),
            opendesign: opendesign::OpenDesign::new(opendesign::CONTROL_HOST),
            openrouter: openrouter::OpenRouterUrls::default(),
            antigravity: antigravity::Hosts::default(),
            cursor: cursor::Urls::default(),
            zcode: zcode::DEFAULT_ORIGIN.into(),
            autoclaw: autoclaw::DEFAULT_ORIGIN.into(),
            google_ai_plan: google_ai_plan::QUOTA_BASE_URL.into(),
            claude_reset_claim: "https://api.anthropic.com".into(),
            grok_cli: grokcli::Urls::default(),
        }
    }
}

/// Live quota fetch for providers with a ported handler; `None` for the rest
/// (the caller falls back to locks and the Antigravity path).
pub(in crate::usage) async fn fetch_provider_usage(
    client: &Client,
    endpoints: &Endpoints,
    provider: &str,
    data: &Value,
) -> Option<UsageResult> {
    let (access_token, api_key, psd) = usage_creds(data);
    let (access_token, api_key) = (access_token.as_str(), api_key.as_str());
    let token_or_key = first_non_empty(&[access_token, api_key]);
    // Both the catalog provider and a compatible node pointed at Jarvislabs
    // share the same account usage API.
    if crate::providers::usage_eligible::is_jarvislabs_connection(provider, data) {
        return Some(
            jarvislabs::fetch_jarvislabs_usage(
                client,
                &endpoints.jarvislabs,
                token_or_key,
                &connection_base_url(data),
            )
            .await,
        );
    }
    Some(match provider {
        "cloudflare-ai" => {
            cloudflare::fetch_cloudflare_ai_usage(client, &endpoints.cloudflare, api_key, &psd).await
        }
        "deepseek" => deepseek::fetch_deepseek_usage(client, &endpoints.deepseek, api_key).await,
        "deeprelay" => deepseek::fetch_deeprelay_usage(client, &endpoints.deeprelay, api_key).await,
        "groq" => groq_commandcode::fetch_groq_usage(client, &endpoints.groq, api_key).await,
        "commandcode" | "commandcode-go" | "commandcode-goat" | "cmc-go" | "cmc-goat" => {
            groq_commandcode::fetch_command_code_usage(client, &endpoints.command_code, api_key).await
        }
        "ollama" => ollama::fetch_ollama_usage(client, &endpoints.ollama, api_key).await,
        "qoder" => qoder::fetch_qoder_usage_at(client, token_or_key, &endpoints.qoder).await,
        "qoder-cn" | "qoder-team" => {
            qoder::fetch_qoder_usage_at(client, token_or_key, &endpoints.qoder_cn).await
        }
        "codebuddy-intl" => {
            codebuddy::fetch_codebuddy_intl_usage(client, &endpoints.codebuddy, access_token, api_key).await
        }
        // These upstreams publish no quota endpoint for third-party clients.
        "chatgpt" => UsageResult {
            message: "OpenAI exposes no quota API for Sign in with ChatGPT. Check plan usage at https://chatgpt.com/settings/usage.".into(),
            bare: true,
            ..UsageResult::default()
        },
        "workbuddy" => UsageResult {
            message: "WorkBuddy publishes no usage endpoint for third-party clients.".into(),
            bare: true,
            ..UsageResult::default()
        },
        "kiro" => {
            let token = kiro::kiro_usage_token(access_token, api_key, &psd);
            kiro::fetch_kiro_usage(client, &endpoints.kiro, token, &psd).await
        }
        "cursor" => cursor::fetch_cursor_usage(client, &endpoints.cursor, token_or_key, &psd).await,
        "codex" => {
            codex::fetch_codex_usage_for(client, &endpoints.codex, token_or_key, &psd_str(&psd, &["chatgptAccountId"])).await
        }
        "claude" => claude::fetch_claude_usage(client, &endpoints.claude, token_or_key).await,
        "opencode-zen" => {
            // OAuth (Console) connections carry the bearer on accessToken; API keys still win.
            let key = first_non_empty(&[api_key, access_token]);
            opencode_zen::fetch_opencode_zen_usage(client, &endpoints.opencode_zen, key, &connection_base_url(data)).await
        }
        "free-pi" => free_pi::fetch_free_pi_usage(client, token_or_key, &connection_base_url(data)).await,
        "freebuff" => {
            let auth = psd_str(&psd, &["authToken"]);
            freebuff::fetch_freebuff_usage(client, first_non_empty(&[access_token, api_key, &auth]), &connection_base_url(data)).await
        }
        "opendesign" => opendesign::fetch_open_design_usage(client, &endpoints.opendesign, data).await,
        "openrouter" => {
            openrouter::fetch_openrouter_usage(client, &endpoints.openrouter, first_non_empty(&[api_key, access_token])).await
        }
        "minimax-code" | "minimax-code-global" => {
            let site = minimax::site_for(provider);
            minimax::fetch_minimax_code_usage(client, site.as_ref(), provider, access_token, &psd_str(&psd, &["realUserID"])).await
        }
        "glm" | "glm-cn" => {
            glm::fetch_glm_usage(client, &endpoints.glm, provider, first_non_empty(&[api_key, access_token])).await
        }
        // The same route answers a ClinePass API key (plain Bearer) and a Cline OAuth WorkOS JWT.
        "clinepass" | "cline-pass" | "cp" => {
            clinepass::fetch_clinepass_usage(client, &endpoints.clinepass, access_token, api_key).await
        }
        "zcode" => {
            let jwt = first_non_empty(&[access_token, api_key]);
            zcode::fetch_zcode_usage(client, &endpoints.zcode, jwt, &psd_str(&psd, &["deviceId"])).await
        }
        "autoclaw" => {
            let (_, cred_device, cred_key) = autoclaw::split_credential(api_key);
            let device = first_non_empty(&[&psd_str(&psd, &["deviceId", "device_id"]), &cred_device]).to_owned();
            let key = first_non_empty(&[&cred_key, autoclaw::APP_KEY]);
            autoclaw::fetch_autoclaw_usage(client, &endpoints.autoclaw, access_token, &device, key).await
        }
        "grok-cli" => grokcli::fetch_grok_cli_usage(client, &endpoints.grok_cli, access_token, &psd).await,
        "google-ai-plan" => google_ai_plan::fetch_google_ai_plan_usage(client, &endpoints.google_ai_plan, access_token).await,
        "synthetic" => deepseek::fetch_synthetic_usage(client, &endpoints.synthetic, api_key).await,
        "zed" => zed::fetch_zed_usage(client, &endpoints.zed, token_or_key, &psd).await,
        _ => return None,
    })
}

/// Borrows the desktop app's sign-in for a MiniMax Code lease connection.
pub(in crate::usage) async fn apply_minimax_lease(
    provider: &str,
    auth_type: &str,
    data: &mut Value,
) -> bool {
    minimax::apply_lease_for_usage(provider, auth_type, data, minimax::borrow_lease).await
}

pub(in crate::usage) async fn fetch_antigravity_usage(
    client: &Client,
    endpoints: &Endpoints,
    access_token: &str,
    project: &str,
) -> UsageResult {
    antigravity::fetch_dashboard_usage(client, &endpoints.antigravity, access_token, project).await
}
