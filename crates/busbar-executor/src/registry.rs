use std::sync::Arc;

use busbar_providers::registry::{self, ExecutorKind};

use crate::{
    Executor,
    executors::{ClaudeExecutor, GeminiExecutor, OpenAiExecutor, Unported},
    providers::{
        adaptionlabs::AdaptionLabsExecutor, agentastic::AgentasticExecutor, agentrouter::AgentRouterExecutor, agy_acp::AgyAcpExecutor, autoclaw::AutoclawExecutor, azure::AzureExecutor,
        bedrock::BedrockExecutor, chatgpt::ChatGptExecutor, codebuddy::CodeBuddyExecutor,
        codex::CodexExecutor, commandcode::CommandCodeExecutor, cursor::CursorExecutor,
        deepseek::DeepseekExecutor, deepseek_web::DeepseekWebExecutor, free_pi::FreePiExecutor,
        freebuff::FreebuffExecutor, gemini_web::GeminiWebExecutor, github::GitHubExecutor,
        glm_cn::GlmCnExecutor, google_ai_plan::GoogleAiPlanExecutor, grok_cli::GrokCliExecutor,
        grok_web::GrokWebExecutor, iflow::IFlowExecutor, kimchi::KimchiExecutor,
        kimi::KimiExecutor, kiro::KiroExecutor, mimo_free::MimoFreeExecutor,
        minimax_code::MinimaxCodeExecutor,
        mistral::MistralExecutor, muse::MuseExecutor, nvidia::NvidiaExecutor,
        opencode::OpenCodeExecutor, opencode_acp::OpenCodeAcpExecutor,
        opendesign::OpenDesignExecutor, perch::PerchExecutor, perplexity_agent::PerplexityAgentExecutor,
        perplexity_web::PerplexityWebExecutor, qoder::QoderExecutor, trae::TraeExecutor,
        vertex::VertexExecutor, windsurf::WindsurfExecutor, workbuddy::WorkBuddyExecutor,
        zai::ZaiExecutor, zcode::ZcodeExecutor, zed::ZedExecutor,
    },
};

/// Selects executor matching canonical provider configuration; unsupported protocols fail explicitly.
#[cfg(test)]
const OPENAI_COMPATIBLE: &[&str] = &[
    "openai",
    "anthropic",
    "tokenharbor",
    "dahl",
    "bai",
    "atria",
    "agnes",
    "wellflow",
    "deepseek",
    "sumopod",
    "totu-ai",
    "nodecode",
    "atlara",
    "orcarouter",
    "helbi",
    "deeprelay",
    "groq",
    "openrouter",
    "cerebras",
    "together",
    "fireworks",
    "gemini",
    "perplexity",
    "xai",
    "cohere",
    "ollama",
    "siliconflow",
    "cloudflare-ai",
    "blackbox",
    "featherless",
    "hyperbolic",
    "kilocode",
    "nanobanana",
    "vercel-ai-gateway",
    "volcengine-ark",
    "xiaomi-mimo",
    "xiaomi-tokenplan",
    "chutes",
    "cline",
    "alicode",
    "alicode-intl",
    "byteplus",
    "gitlab",
    "nebius",
    "minimax",
    "clinepass",
    "ollama-local",
    "minimax-cn",
    "claude",
    "alims-intl",
    "api-airforce",
    "baidu",
    "bazaarlink",
    "bluesminds",
    "devin-cli",
    "kilo-gateway",
    "llm7",
    "morph",
    "poolside",
    "sambanova",
    "tencent",
    "tokenrouter",
    "daoxe",
    "nan",
    "openadapter",
];

const DEDICATED_UNPORTED: &[&str] = &[];

pub fn executor_for(provider: &str) -> Arc<dyn Executor> {
    if matches!(provider, "codebuddy-cn" | "codebuddy-intl") {
        return Arc::new(CodeBuddyExecutor);
    }
    if provider == "adaptionlabs" {
        return Arc::new(AdaptionLabsExecutor);
    }
    if provider == "workbuddy" {
        return Arc::new(WorkBuddyExecutor);
    }
    if provider == "windsurf" {
        return Arc::new(WindsurfExecutor);
    }
    if provider == "trae" {
        return Arc::new(TraeExecutor);
    }
    if provider == "opencode-acp" {
        return Arc::new(OpenCodeAcpExecutor);
    }
    if provider == "agy-acp" {
        return Arc::new(AgyAcpExecutor);
    }
    if provider == "iflow" {
        return Arc::new(IFlowExecutor);
    }
    if provider == "kimchi" {
        return Arc::new(KimchiExecutor);
    }
    if provider == "glm-cn" {
        return Arc::new(GlmCnExecutor);
    }
    if provider == "azure" {
        return Arc::new(AzureExecutor);
    }
    if provider == "freebuff" {
        return Arc::new(FreebuffExecutor::default());
    }
    if provider == "free-pi" {
        return Arc::new(FreePiExecutor::default());
    }
    if provider == "agentastic" {
        return Arc::new(AgentasticExecutor);
    }
    if provider == "autoclaw" {
        return Arc::new(AutoclawExecutor);
    }
    if matches!(provider, "opencode" | "opencode-go" | "opencode-zen") {
        return Arc::new(OpenCodeExecutor);
    }
    if provider == "github" {
        return Arc::new(GitHubExecutor);
    }
    if matches!(provider, "vertex" | "vertex-partner") {
        return Arc::new(VertexExecutor);
    }
    if matches!(provider, "bedrock" | "bedrock-xai") {
        return Arc::new(BedrockExecutor);
    }
    if provider == "google-ai-plan" {
        return Arc::new(GoogleAiPlanExecutor);
    }
    if matches!(
        provider,
        "commandcode" | "commandcode-go" | "commandcode-goat"
    ) {
        return Arc::new(CommandCodeExecutor);
    }
    if provider == "zed" {
        return Arc::new(ZedExecutor);
    }
    if provider == "chatgpt" {
        return Arc::new(ChatGptExecutor);
    }
    if provider == "kiro" {
        return Arc::new(KiroExecutor);
    }
    if provider == "cursor" {
        return Arc::new(CursorExecutor);
    }
    if matches!(provider, "qoder" | "qoder-cn" | "qoder-team") {
        return Arc::new(QoderExecutor);
    }
    if provider == "nvidia" {
        return Arc::new(NvidiaExecutor);
    }
    if provider == "deepseek" {
        return Arc::new(DeepseekExecutor);
    }
    if provider == "deepseek-web" {
        return Arc::new(DeepseekWebExecutor);
    }
    if matches!(provider, "kimi" | "kimi-coding") {
        return Arc::new(KimiExecutor);
    }
    if provider == "mistral" {
        return Arc::new(MistralExecutor);
    }
    if provider == "mimo-free" {
        return Arc::new(MimoFreeExecutor);
    }
    if provider == "muse" {
        return Arc::new(MuseExecutor);
    }
    if matches!(provider, "minimax-code" | "minimax-code-global") {
        return Arc::new(MinimaxCodeExecutor);
    }
    if provider == "grok-cli" {
        return Arc::new(GrokCliExecutor);
    }
    if provider == "grok-web" {
        return Arc::new(GrokWebExecutor);
    }
    if provider == "gemini-web" {
        return Arc::new(GeminiWebExecutor);
    }
    if provider == "perplexity-web" {
        return Arc::new(PerplexityWebExecutor);
    }
    if provider == "perplexity-agent" {
        return Arc::new(PerplexityAgentExecutor);
    }
    if provider == "opendesign" {
        return Arc::new(OpenDesignExecutor);
    }
    if provider == "perch" {
        return Arc::new(PerchExecutor);
    }
    if provider == "agentrouter" {
        return Arc::new(AgentRouterExecutor);
    }
    if provider == "glm" {
        return Arc::new(ZaiExecutor);
    }
    if provider == "zcode" {
        return Arc::new(ZcodeExecutor);
    }
    if provider == "codex" {
        return Arc::new(CodexExecutor);
    }
    // Custom provider nodes have no registry entry: they speak Chat Completions
    // (or Responses by apiType) except anthropic-compatible, which speaks Messages.
    if provider.starts_with("anthropic-compatible-") {
        return Arc::new(ClaudeExecutor);
    }
    if provider.starts_with("openai-compatible-") || provider.starts_with("custom-embedding-") {
        return Arc::new(OpenAiExecutor);
    }
    let Some(config) = registry::get(provider) else {
        return Arc::new(Unported::new(provider));
    };
    if DEDICATED_UNPORTED.contains(&provider) {
        return Arc::new(Unported::new(provider));
    }
    // `claude` and `anthropic` declare no wire here (as in Go); `ExecutorAttempt` picks the
    // Messages or Chat executor per request from the client's wire and the endpoint.
    // An unset wire format is Chat Completions (the allowlist above already vetted the id).
    let format = config
        .format
        .unwrap_or(busbar_providers::registry::ProviderFormat::OpenAi);
    if format == busbar_providers::registry::ProviderFormat::Claude
        && config.claude_messages_url.is_none()
    {
        return Arc::new(Unported::new(provider));
    }
    match config.executor_kind() {
        ExecutorKind::OpenAi => Arc::new(OpenAiExecutor),
        ExecutorKind::Claude => Arc::new(ClaudeExecutor),
        ExecutorKind::Gemini
            if matches!(
                provider,
                "gemini" | "antigravity" | "google-ai-plan" | "gemini-cli"
            ) =>
        {
            Arc::new(GeminiExecutor)
        }
        ExecutorKind::Gemini => Arc::new(Unported::new(provider)),
        ExecutorKind::Responses => Arc::new(Unported::new(provider)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedicated_provider_routes_are_registered() {
        for provider in [
            "codebuddy-cn",
            "codebuddy-intl",
            "workbuddy",
            "windsurf",
            "trae",
            "iflow",
            "kimchi",
            "glm-cn",
            "perplexity-agent",
        ] {
            assert!(
                registry::get(provider).is_some(),
                "missing {provider} config"
            );
            assert!(
                !DEDICATED_UNPORTED.contains(&provider),
                "{provider} still marked unported"
            );
        }
    }

    #[test]
    fn every_openai_compatible_init_provider_has_a_route() {
        for provider in OPENAI_COMPATIBLE {
            assert!(
                registry::get(provider).is_some(),
                "missing {provider} config"
            );
            assert!(
                Arc::strong_count(&executor_for(provider)) >= 1,
                "{provider}"
            );
        }
    }

    #[test]
    fn every_registry_provider_has_an_executor() {
        let unported: Vec<&str> = registry::iter()
            .map(|(id, _)| id)
            .filter(|id| {
                let before = crate::executors::UNPORTED_BUILT.with(std::cell::Cell::get);
                let _ = executor_for(id);
                crate::executors::UNPORTED_BUILT.with(std::cell::Cell::get) != before
            })
            .collect();
        assert!(unported.is_empty(), "providers without an executor: {unported:?}");
    }

    #[tokio::test]
    async fn unknown_provider_returns_501_executor() {
        let err = executor_for("not-a-provider")
            .execute(crate::ExecRequest {
                stream_recovery_enabled: false,
                stream_length_continuation_enabled: false,
                provider: "not-a-provider".into(),
                model: "m".into(),
                upstream: crate::Upstream {
                    url: String::new(),
                    format: busbar_providers::registry::ProviderFormat::OpenAi,
                    auth_header: None,
                    auth_scheme: busbar_providers::registry::AuthScheme::Bearer,
                    headers: vec![],
                },
                credential: String::new(),
                body: serde_json::json!({}),
                stream: false,
                client_format: busbar_core::ClientFormat::Chat,
                connection_id: String::new(),
                auth_type: String::new(),
                api_key_id: String::new(),
                session_id: String::new(),
                conn_data: Default::default(),
                proxy_url: None,
                started: std::time::Instant::now(),
            })
            .await
            .err()
            .expect("unknown provider is explicit");
        assert!(matches!(err, busbar_core::Error::Upstream { status: 501, .. }));
    }
}
