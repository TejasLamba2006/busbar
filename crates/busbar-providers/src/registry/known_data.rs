// Provider upstream configuration table (mechanically ported from KnownProviders in providers_known.go).
// Sorted by provider ID.

use super::config::{
    AuthScheme, ComputedHeaders, ExecutorKind, HeaderQuotaNames, HttpMethod, ProviderConfig,
    ProviderFormat, ThinkingFormat,
};

pub const CODEX_CLI_VERSION: &str = "0.180.0";
pub const CODEX_CLI_USER_AGENT: &str = "codex_cli_rs/0.180.0";
pub const CODEX_CLI_VERSION_HEADER: &str = "0.180.0";
pub const GROK_CLI_VERSION: &str = "1.0.44";
pub const GROK_CLI_MINIMUM_VERSION: &str = "1.0.13";
pub const GROK_CLI_USER_AGENT: &str = "grok-shell/1.0.44 (linux; x86_64)";
pub const GROK_CLI_PAGER_USER_AGENT: &str = "grok-pager/1.0.44 grok-shell/1.0.44 (linux; x86_64)";

pub(super) static KNOWN_PROVIDERS: &[(&str, ProviderConfig)] = &[
    (
        "agentastic",
        ProviderConfig {
            base_url: Some(crate::agentastic::RESPONSES_URL),
            validate_url: Some(crate::agentastic::MODELS_URL),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            format: Some(ProviderFormat::OpenAiResponses),
            executor_kind: ExecutorKind::Responses,
            static_headers: &[
                ("originator", crate::agentastic::ORIGINATOR),
                ("User-Agent", crate::agentastic::USER_AGENT),
            ],
            thinking_format: Some(ThinkingFormat::OpenAi),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "agnes",
        ProviderConfig {
            base_url: Some("https://apihub.agnes-ai.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "agy-acp",
        ProviderConfig {
            base_url: Some("agy-acp://acp/stdio"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "alicode",
        ProviderConfig {
            base_url: Some("https://coding.dashscope.aliyuncs.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            preserve_cache_control: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "alicode-intl",
        ProviderConfig {
            base_url: Some("https://coding-intl.dashscope.aliyuncs.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            preserve_cache_control: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "alims-intl",
        ProviderConfig {
            base_url: Some(
                "https://dashscope-intl.aliyuncs.com/compatible-mode/v1/chat/completions",
            ),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            preserve_cache_control: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "alitp-intl",
        ProviderConfig {
            base_url: Some(
                "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1/chat/completions",
            ),
            claude_messages_url: Some(
                "https://token-plan.ap-southeast-1.maas.aliyuncs.com/apps/anthropic/v1/messages",
            ),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            preserve_cache_control: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "anthropic",
        ProviderConfig {
            base_url: Some("https://api.anthropic.com/v1/messages"),
            auth_header: Some("x-api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "antigravity",
        ProviderConfig {
            base_url: Some("https://daily-cloudcode-pa.googleapis.com"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            format: Some(ProviderFormat::GeminiNative),
            executor_kind: ExecutorKind::Gemini,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "api-airforce",
        ProviderConfig {
            base_url: Some("https://api.airforce/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            static_headers: &[
                ("HTTP-Referer", "https://endpoint-proxy.local"),
                ("X-Title", "Endpoint Proxy"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "adaptionlabs",
        ProviderConfig {
            base_url: Some("https://api.prod.adaptionlabs.ai/api/v1/responses"),
            validate_url: Some("https://api.prod.adaptionlabs.ai/api/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            format: Some(ProviderFormat::OpenAiResponses),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "assemblyai",
        ProviderConfig {
            base_url: Some("https://api.assemblyai.com"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Raw),
            stt_url: Some("https://api.assemblyai.com/v2/transcript"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "atlara",
        ProviderConfig {
            base_url: Some("https://api.atlara.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "atmorouter",
        ProviderConfig {
            base_url: Some("https://atmorouter.dev/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "atria",
        ProviderConfig {
            base_url: Some("https://api.atria-asi.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "autoclaw",
        ProviderConfig {
            base_url: Some("https://autoglm-api.autoglm.ai"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            format: Some(ProviderFormat::OpenAi),
            executor_kind: ExecutorKind::OpenAi,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "aws-polly",
        ProviderConfig {
            base_url: Some("https://polly.us-east-1.amazonaws.com/v1/speech"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "azure",
        ProviderConfig {
            base_url: Some(""),
            auth_header: Some("api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "bai",
        ProviderConfig {
            base_url: Some("https://api.b.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "baidu",
        ProviderConfig {
            base_url: Some("https://qianfan.baidubce.com/v2/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "bazaarlink",
        ProviderConfig {
            base_url: Some("https://bazaarlink.ai/api/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "bedrock",
        ProviderConfig {
            base_url: Some("https://bedrock-runtime.{region}.amazonaws.com"),
            format: Some(ProviderFormat::Claude),
            executor_kind: ExecutorKind::Claude,
            upstream_is_anthropic: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "bedrock-xai",
        ProviderConfig {
            base_url: Some("https://bedrock-runtime.{region}.amazonaws.com"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "black-forest-labs",
        ProviderConfig {
            base_url: Some("https://api.bfl.ai"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            image_url: Some("https://api.bfl.ai/v1"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "blackbox",
        ProviderConfig {
            base_url: Some("https://api.blackbox.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            thinking_format: Some(ThinkingFormat::OpenAi),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "bluesminds",
        ProviderConfig {
            base_url: Some("https://api.bluesminds.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            hidden: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "brave-search",
        ProviderConfig {
            base_url: Some("https://api.search.brave.com/res/v1/web/search"),
            auth_header: Some("X-Subscription-Token"),
            auth_scheme: Some(AuthScheme::Raw),
            search_url: Some("https://api.search.brave.com/res/v1/web/search"),
            search_method: Some(HttpMethod::Get),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "bypassed",
        ProviderConfig {
            base_url: Some("https://api.bypassed.sh/v1/chat/completions"),
            validate_url: Some("https://api.bypassed.sh/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            claude_messages_url: Some("https://api.bypassed.sh/v1/messages"),
            claude_auth_header: Some("x-api-key"),
            claude_auth_scheme: Some(AuthScheme::Raw),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "byteplus",
        ProviderConfig {
            base_url: Some(
                "https://ark.ap-southeast.bytepluses.com/api/coding/v3/chat/completions",
            ),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "cartesia",
        ProviderConfig {
            base_url: Some("https://api.cartesia.ai/tts/bytes"),
            auth_header: Some("x-api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            tts_url: Some("https://api.cartesia.ai/tts/bytes"),
            hidden: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "cerebras",
        ProviderConfig {
            base_url: Some("https://api.cerebras.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "chatgpt",
        ProviderConfig {
            base_url: Some("https://api.openai.com/v1/responses"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            format: Some(ProviderFormat::OpenAiResponses),
            executor_kind: ExecutorKind::Responses,
            static_headers: &[("User-Agent", "Busbar")],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "chutes",
        ProviderConfig {
            base_url: Some("https://llm.chutes.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "claude",
        ProviderConfig {
            base_url: Some("https://api.anthropic.com/v1/messages"),
            auth_header: Some("x-api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            static_headers: &[
                ("anthropic-version", "2023-06-01"),
                (
                    "Anthropic-Beta",
                    "claude-code-20250219,interleaved-thinking-2025-05-14,context-management-2025-06-27,per-turn-control-2026-07-01,mid-conversation-tool-changes-2026-07-01,inline-tools-2026-09-15,advisor-tool-2026-03-01,thinking-token-count-2026-05-13,advanced-tool-use-2025-11-20,effort-2025-11-24",
                ),
                ("Anthropic-Dangerous-Direct-Browser-Access", "true"),
                ("User-Agent", "claude-cli/2.1.337 (external, cli)"),
                ("X-App", "cli"),
                ("X-Stainless-Retry-Count", "0"),
                ("X-Stainless-Runtime-Version", "v26.12.1"),
                ("X-Stainless-Package-Version", "0.128.0"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "cline",
        ProviderConfig {
            base_url: Some("https://api.cline.bot/api/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "clinepass",
        ProviderConfig {
            base_url: Some("https://api.cline.bot/api/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "cloudflare-ai",
        ProviderConfig {
            base_url: Some(
                "https://api.cloudflare.com/client/v4/accounts/{accountId}/ai/v1/chat/completions",
            ),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            thinking_format: Some(ThinkingFormat::OpenAi),
            systemone_url: Some(
                "https://api.cloudflare.com/client/v4/accounts/{accountId}/ai/run/{model}",
            ),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "codebuddy-cn",
        ProviderConfig {
            base_url: Some("https://copilot.tencent.com/v2/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            thinking_format: Some(ThinkingFormat::OpenAi),
            static_headers: &[
                ("User-Agent", "CLI/2.133.1 CodeBuddy/2.133.1"),
                ("X-Product", "SaaS"),
                ("X-IDE-Type", "CLI"),
                ("X-IDE-Name", "CLI"),
                ("X-IDE-Version", "2.133.1"),
                ("X-Domain", "www.codebuddy.cn"),
                ("x-requested-with", "XMLHttpRequest"),
                ("x-codebuddy-request", "1"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "codebuddy-intl",
        ProviderConfig {
            base_url: Some("https://www.codebuddy.ai/v2/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            thinking_format: Some(ThinkingFormat::OpenAi),
            static_headers: &[
                ("User-Agent", "CLI/2.108.1 CodeBuddy/2.108.1"),
                ("X-Product", "SaaS"),
                ("X-IDE-Type", "CLI"),
                ("X-IDE-Name", "CLI"),
                ("x-requested-with", "XMLHttpRequest"),
                ("x-codebuddy-request", "1"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "codex",
        ProviderConfig {
            base_url: Some("https://chatgpt.com/backend-api/codex/responses"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            static_headers: &[
                ("originator", "codex_cli_rs"),
                ("User-Agent", CODEX_CLI_USER_AGENT),
                ("version", CODEX_CLI_VERSION_HEADER),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "cohere",
        ProviderConfig {
            base_url: Some("https://api.cohere.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "comfyui",
        ProviderConfig {
            base_url: Some("http://localhost:8188"),
            no_auth: true,
            image_url: Some("http://localhost:8188"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "commandcode",
        ProviderConfig {
            base_url: Some("https://api.commandcode.ai/alpha/generate"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            static_headers: &[
                ("User-Agent", "cli"),
                ("x-command-code-version", "1.96.1"),
                ("x-cli-environment", "production"),
                ("x-cli-surface", "cli"),
                ("x-taste-learning", "false"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "commandcode-go",
        ProviderConfig {
            base_url: Some("https://api.commandcode.ai/v1/generate"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            static_headers: &[
                ("User-Agent", "cli"),
                ("x-command-code-version", "1.96.2"),
                ("x-cli-environment", "production"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "commandcode-goat",
        ProviderConfig {
            base_url: Some("https://api.commandcode.ai/provider/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            systemone_url: Some("https://api.commandcode.ai/provider/v1/systemone"),
            systemone_path: Some("/systemone"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "coqui",
        ProviderConfig {
            base_url: Some("http://localhost:5002/api/tts"),
            no_auth: true,
            tts_url: Some("http://localhost:5002/api/tts"),
            hidden: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "cursor",
        ProviderConfig {
            base_url: Some("https://api2.cursor.sh"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "dahl",
        ProviderConfig {
            base_url: Some("https://inference.dahl.global/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "daoxe",
        ProviderConfig {
            base_url: Some("https://api.daoxe.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "deepgram",
        ProviderConfig {
            base_url: Some("https://api.deepgram.com"),
            auth_header: Some("token"),
            auth_scheme: Some(AuthScheme::Raw),
            stt_url: Some("https://api.deepgram.com/v1/listen"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "deeprelay",
        ProviderConfig {
            base_url: Some("https://api.deeprelay.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "deepseek",
        ProviderConfig {
            base_url: Some("https://api.deepseek.com/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "deepseek-web",
        ProviderConfig {
            base_url: Some("https://chat.deepseek.com/api/v0/chat/completion"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "desearch",
        ProviderConfig {
            base_url: Some("https://api.desearch.ai/web"),
            auth_header: Some("authorization"),
            auth_scheme: Some(AuthScheme::Raw),
            search_url: Some("https://api.desearch.ai/web"),
            search_method: Some(HttpMethod::Get),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "directionally-local",
        ProviderConfig {
            base_url: Some("https://api.dl.new/v1/chat/completions"),
            validate_url: Some("https://api.dl.new/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "devin-cli",
        ProviderConfig {
            base_url: Some("devin://acp/stdio"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "edge-tts",
        ProviderConfig {
            base_url: Some(""),
            no_auth: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "elevenlabs",
        ProviderConfig {
            base_url: Some("https://api.elevenlabs.io"),
            auth_header: Some("xi-api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            tts_url: Some("https://api.elevenlabs.io/v1/text-to-speech"),
            stt_url: Some("https://api.elevenlabs.io/v1/speech-to-text"),
            voices_url: Some("https://api.elevenlabs.io/v1/voices"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "exa",
        ProviderConfig {
            base_url: Some("https://api.exa.ai/search"),
            auth_header: Some("x-api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            search_url: Some("https://api.exa.ai/search"),
            search_method: Some(HttpMethod::Post),
            fetch_url: Some("https://api.exa.ai/contents"),
            fetch_method: Some(HttpMethod::Post),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "fal-ai",
        ProviderConfig {
            base_url: Some("https://queue.fal.run"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            image_url: Some("https://queue.fal.run"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "featherless",
        ProviderConfig {
            base_url: Some("https://api.featherless.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "firecrawl",
        ProviderConfig {
            base_url: Some("https://api.firecrawl.dev/v2"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            fetch_url: Some("https://api.firecrawl.dev/v2/scrape"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "fireworks",
        ProviderConfig {
            base_url: Some("https://api.fireworks.ai/inference/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "fish-audio",
        ProviderConfig {
            base_url: Some("https://api.fish.audio/v1/tts"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "free-pi",
        ProviderConfig {
            base_url: Some("https://api.freepi.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            static_headers: &[("User-Agent", crate::free_pi::USER_AGENT)],
            binds_conversations: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "freebuff",
        ProviderConfig {
            base_url: Some("https://www.codebuff.com/api/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            static_headers: &[("User-Agent", "ai-sdk/openai-compatible/0.0.0-test/codebuff")],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "gemini",
        ProviderConfig {
            base_url: Some(
                "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
            ),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            format: Some(ProviderFormat::GeminiOpenAi),
            executor_kind: ExecutorKind::Gemini,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "gemini-cli",
        ProviderConfig {
            base_url: Some("https://cloudcode-pa.googleapis.com/v1internal"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            format: Some(ProviderFormat::GeminiCli),
            executor_kind: ExecutorKind::Gemini,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "gemini-web",
        ProviderConfig {
            base_url: Some("https://gemini.google.com/app"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            default_api_key: Some("anonymous"),
            no_auth: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "github",
        ProviderConfig {
            base_url: Some("https://api.githubcopilot.com/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            computed_headers: Some(ComputedHeaders::GitHubCopilotChat),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "gitlab",
        ProviderConfig {
            base_url: Some("https://gitlab.com/api/v4/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            hidden: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "glm",
        ProviderConfig {
            base_url: Some("https://api.z.ai/api/coding/paas/v4/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "glm-cn",
        ProviderConfig {
            base_url: Some("https://open.bigmodel.cn/api/coding/paas/v4/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "google-ai-plan",
        ProviderConfig {
            base_url: Some("https://generativelanguage.googleapis.com/v1beta"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            format: Some(ProviderFormat::GeminiNative),
            executor_kind: ExecutorKind::Gemini,
            static_headers: &[("User-Agent", "opencode/2.5.1")],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "google-pse",
        ProviderConfig {
            base_url: Some("https://www.googleapis.com/customsearch/v1"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            search_url: Some("https://www.googleapis.com/customsearch/v1"),
            search_method: Some(HttpMethod::Get),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "google-tts",
        ProviderConfig {
            base_url: Some(""),
            no_auth: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "grok-cli",
        ProviderConfig {
            base_url: Some("https://cli-chat-proxy.grok.com/v1/responses"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "grok-web",
        ProviderConfig {
            base_url: Some("https://grok.com/rest/app-chat/conversations/new"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "groq",
        ProviderConfig {
            base_url: Some("https://api.groq.com/openai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "hcnsec",
        ProviderConfig {
            base_url: Some("https://api.hcnsec.cn/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            thinking_format: Some(ThinkingFormat::OpenAi),
            tts_url: Some("https://api.hcnsec.cn/v1/audio/speech"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "helbi",
        ProviderConfig {
            base_url: Some("https://api.helbi.id/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "huggingface",
        ProviderConfig {
            base_url: Some("https://router.huggingface.co"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            image_url: Some("https://router.huggingface.co"),
            stt_url: Some("https://router.huggingface.co/hf-inference/models"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "hyperbolic",
        ProviderConfig {
            base_url: Some("https://api.hyperbolic.xyz/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "iflow",
        ProviderConfig {
            base_url: Some("https://apis.iflow.cn/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            thinking_format: Some(ThinkingFormat::OpenAi),
            hidden: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "inworld",
        ProviderConfig {
            base_url: Some("https://api.inworld.ai/tts/v1/voice"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            tts_url: Some("https://api.inworld.ai/tts/v1/voice"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "jarvislabs",
        ProviderConfig {
            base_url: Some("https://models.jarvislabs.net/v1/chat/completions"),
            validate_url: Some("https://models.jarvislabs.net/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "jina-ai",
        ProviderConfig {
            base_url: Some("https://api.jina.ai/v1/embeddings"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "jina-reader",
        ProviderConfig {
            base_url: Some("https://r.jina.ai"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            search_url: Some("https://s.jina.ai"),
            search_method: Some(HttpMethod::Get),
            fetch_url: Some("https://r.jina.ai"),
            fetch_method: Some(HttpMethod::Get),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "keenable",
        ProviderConfig {
            base_url: Some("https://api.keenable.ai"),
            auth_header: Some("X-API-Key"),
            auth_scheme: Some(AuthScheme::Raw),
            no_auth: true,
            fetch_url: Some("https://api.keenable.ai/v1/fetch"),
            fetch_method: Some(HttpMethod::Get),
            search_url: Some("https://api.keenable.ai/v1/search"),
            search_method: Some(HttpMethod::Post),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "kenari",
        ProviderConfig {
            base_url: Some("https://kenari.id/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "kilo-gateway",
        ProviderConfig {
            base_url: Some("https://api.kilo.ai/api/gateway/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "kilocode",
        ProviderConfig {
            base_url: Some("https://api.kilo.ai/api/openrouter/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "kimchi",
        ProviderConfig {
            base_url: Some("https://llm.kimchi.dev/openai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            static_headers: &[("User-Agent", "kimchi/0.1.50")],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "kimi",
        ProviderConfig {
            base_url: Some("https://api.kimi.com/coding/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "kimi-coding",
        ProviderConfig {
            base_url: Some("https://api.kimi.com/coding/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "kiro",
        ProviderConfig {
            base_url: Some("https://q.us-east-1.amazonaws.com/generateAssistantResponse"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            thinking_format: Some(ThinkingFormat::Kiro),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "linkup",
        ProviderConfig {
            base_url: Some("https://api.linkup.so/v1/search"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            search_url: Some("https://api.linkup.so/v1/search"),
            search_method: Some(HttpMethod::Post),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "llm7",
        ProviderConfig {
            base_url: Some("https://api.llm7.io/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "local-device",
        ProviderConfig {
            base_url: Some(""),
            no_auth: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "megaseek",
        ProviderConfig {
            base_url: Some("https://api.megaseek.dev/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            quota_headers: HeaderQuotaNames {
                limit: Some("x-quota-limit"),
                used: Some("x-quota-used"),
                remaining: Some("x-quota-remaining"),
                reset: Some("x-quota-reset"),
            },
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "mimo-free",
        ProviderConfig {
            base_url: Some("https://api.xiaomimimimo.com/api/free-ai/openai/chat"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            default_api_key: Some("mimo-dynamic"),
            no_auth: true,
            hidden: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "minimax",
        ProviderConfig {
            base_url: Some("https://api.minimax.io/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            require_claude_tool_type: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "minimax-cn",
        ProviderConfig {
            base_url: Some("https://api.minimaxi.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            require_claude_tool_type: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "minimax-code",
        ProviderConfig {
            base_url: Some("https://agent.minimax.cn/mavis/api/v1/llm/v1/messages"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            thinking_format: Some(ThinkingFormat::ClaudeAdaptive),
            format: Some(ProviderFormat::Claude),
            executor_kind: ExecutorKind::Claude,
            require_claude_tool_type: true,
            static_headers: &[
                ("User-Agent", "MiniMaxAgent"),
                ("X-Mavis-Agent-Id", "main"),
                ("anthropic-version", "2023-06-01"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "minimax-code-global",
        ProviderConfig {
            base_url: Some("https://agent.minimax.io/mavis/api/v1/llm/v1/messages"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            thinking_format: Some(ThinkingFormat::ClaudeAdaptive),
            format: Some(ProviderFormat::Claude),
            executor_kind: ExecutorKind::Claude,
            require_claude_tool_type: true,
            static_headers: &[
                ("User-Agent", "MiniMaxAgent"),
                ("X-Mavis-Agent-Id", "main"),
                ("anthropic-version", "2023-06-01"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "mistral",
        ProviderConfig {
            base_url: Some("https://api.mistral.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "morph",
        ProviderConfig {
            base_url: Some("https://api.morphllm.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "muse",
        ProviderConfig {
            base_url: Some("https://api.meta.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            format: Some(ProviderFormat::OpenAiResponses),
            executor_kind: ExecutorKind::Responses,
            static_headers: &[("x-api-version", "1.0.0")],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "nace",
        ProviderConfig {
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            systemone_url: Some("https://console.nace.ai/v1/systemone"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "nan",
        ProviderConfig {
            base_url: Some("https://api.nan.builders/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "nanobanana",
        ProviderConfig {
            base_url: Some("https://api.nanobananaapi.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "nebius",
        ProviderConfig {
            base_url: Some("https://api.studio.nebius.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "nodecode",
        ProviderConfig {
            base_url: Some("https://api.nodecode.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "nous",
        ProviderConfig {
            base_url: Some("https://inference-api.nousresearch.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "nvidia",
        ProviderConfig {
            base_url: Some("https://integrate.api.nvidia.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "ollama",
        ProviderConfig {
            base_url: Some("https://ollama.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            fetch_url: Some("https://ollama.com/api/web_fetch"),
            fetch_method: Some(HttpMethod::Post),
            systemone_url: Some("https://ollama.com/v1/systemone"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "ollama-local",
        ProviderConfig {
            base_url: Some("http://localhost:11434/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            local_by_design: true,
            tts_url: Some("http://localhost:11434/v1/audio/speech"),
            systemone_url: Some("http://localhost:11434/v1/systemone"),
            systemone_path: Some("/v1/systemone"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "ollama-search",
        ProviderConfig {
            base_url: Some("https://ollama.com/api/web_search"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            search_url: Some("https://ollama.com/api/web_search"),
            search_method: Some(HttpMethod::Post),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "openadapter",
        ProviderConfig {
            base_url: Some("https://api.openadapter.in/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "openai",
        ProviderConfig {
            base_url: Some("https://api.openai.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "opencode",
        ProviderConfig {
            base_url: Some("https://opencode.ai/inference/openai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            default_api_key: Some("public"),
            no_auth: true,
            systemone_url: Some("https://opencode.ai/zen/v1/systemone"),
            static_headers: &[
                ("x-opencode-client", "cli"),
                ("User-Agent", "opencode/latest/2.6.4/cli"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "opencode-acp",
        ProviderConfig {
            base_url: Some("opencode-acp://acp/stdio"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            no_auth: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "opencode-go",
        ProviderConfig {
            base_url: Some("https://opencode.ai/inference/go/openai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            systemone_url: Some("https://opencode.ai/inference/go/systemone/v1/systemone"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "opencode-zen",
        ProviderConfig {
            base_url: Some("https://opencode.ai/zen/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            usage_url: Some("https://opencode.ai/zen/v1/usage"),
            systemone_url: Some("https://opencode.ai/zen/v1/systemone"),
            static_headers: &[
                ("x-opencode-client", "desktop"),
                ("User-Agent", "opencode/1.19.4"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "opendesign",
        ProviderConfig {
            base_url: Some("https://amr-link.open-design.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            static_headers: &[("User-Agent", "Busbar")],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "openrouter",
        ProviderConfig {
            base_url: Some("https://openrouter.ai/api/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            thinking_format: Some(ThinkingFormat::OpenAi),
            image_url: Some("https://openrouter.ai/api/v1/images/generations"),
            video_url: Some("https://openrouter.ai/api/v1/videos"),
            systemone_url: Some("https://openrouter.ai/api/v1/systemone"),
            tts_url: Some("https://openrouter.ai/api/v1/audio/speech"),
            static_headers: &[
                ("HTTP-Referer", "https://endpoint-proxy.local"),
                ("X-Title", "Endpoint Proxy"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "orcarouter",
        ProviderConfig {
            base_url: Some("https://api.orcarouter.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "perplexity",
        ProviderConfig {
            base_url: Some("https://api.perplexity.ai/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "perplexity-agent",
        ProviderConfig {
            base_url: Some("https://api.perplexity.ai/v1/responses"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            format: Some(ProviderFormat::OpenAiResponses),
            executor_kind: ExecutorKind::Responses,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "perplexity-web",
        ProviderConfig {
            base_url: Some("https://www.perplexity.ai/rest/sse/perplexity_ask"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            hidden: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "playht",
        ProviderConfig {
            base_url: Some("https://api.play.ht/api/v2/tts/stream"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            tts_url: Some("https://api.play.ht/api/v2/tts/stream"),
            hidden: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "poolside",
        ProviderConfig {
            base_url: Some("https://inference.poolside.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "qoder",
        ProviderConfig {
            base_url: Some(
                "https://api3.qoder.sh/algo/api/v2/service/pro/sse/agent_chat_generation",
            ),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "qoder-cn",
        ProviderConfig {
            base_url: Some(
                "https://gateway.qoder.com.cn/algo/api/v2/service/pro/sse/agent_chat_generation",
            ),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "qoder-team",
        ProviderConfig {
            base_url: Some(
                "https://gateway.qoder.com.cn/algo/api/v2/service/pro/sse/agent_chat_generation",
            ),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "qwencloud",
        ProviderConfig {
            base_url: Some(
                "https://token-plan.maas.qwencloudapi.com/compatible-mode/v1/chat/completions",
            ),
            validate_url: Some(
                "https://token-plan.maas.qwencloudapi.com/compatible-mode/v1/models",
            ),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            format: Some(ProviderFormat::OpenAi),
            executor_kind: ExecutorKind::OpenAi,
            preserve_cache_control: true,
            claude_messages_url: Some(
                "https://token-plan.maas.qwencloudapi.com/apps/anthropic/v1/messages",
            ),
            claude_auth_header: Some("x-api-key"),
            claude_auth_scheme: Some(AuthScheme::Raw),
            responses_url: Some(
                "https://token-plan.maas.qwencloudapi.com/compatible-mode/v1/responses",
            ),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "recraft",
        ProviderConfig {
            base_url: Some("https://external.api.recraft.ai"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            default_api_key: Some("public"),
            image_url: Some("https://external.api.recraft.ai/v1/images/generations"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "runcrate",
        ProviderConfig {
            base_url: Some("https://api.runcrate.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "runwayml",
        ProviderConfig {
            base_url: Some("https://api.dev.runwayml.com/v1"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            image_url: Some("https://api.dev.runwayml.com/v1"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "sambanova",
        ProviderConfig {
            base_url: Some("https://api.sambanova.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            hidden: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "sdwebui",
        ProviderConfig {
            base_url: Some("http://localhost:7860/sdapi/v1/txt2img"),
            no_auth: true,
            image_url: Some("http://localhost:7860/sdapi/v1/txt2img"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "searchapi",
        ProviderConfig {
            base_url: Some("https://www.searchapi.io/api/v1/search"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            search_url: Some("https://www.searchapi.io/api/v1/search"),
            search_method: Some(HttpMethod::Get),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "searxng",
        ProviderConfig {
            base_url: Some("http://localhost:4000/search"),
            no_auth: true,
            search_url: Some("http://localhost:4000/search"),
            search_method: Some(HttpMethod::Get),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "sensenova",
        ProviderConfig {
            base_url: Some("https://token.sensenova.cn/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            image_url: Some("https://token.sensenova.cn/v1/images/generations"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "sensenova-intl",
        ProviderConfig {
            base_url: Some("https://token.sensenova.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            image_url: Some("https://token.sensenova.ai/v1/images/generations"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "serper",
        ProviderConfig {
            base_url: Some("https://google.serper.dev"),
            auth_header: Some("x-api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            search_url: Some("https://google.serper.dev/search"),
            search_method: Some(HttpMethod::Post),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "siliconflow",
        ProviderConfig {
            base_url: Some("https://api.siliconflow.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            thinking_format: Some(ThinkingFormat::OpenAi),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "smallest",
        ProviderConfig {
            base_url: Some("https://api.smallest.ai"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            tts_url: Some("https://api.smallest.ai/waves/v1/tts"),
            stt_url: Some("https://api.smallest.ai/waves/v1/stt/"),
            voices_url: Some("https://api.smallest.ai/waves/v1/lightning-v3.1-pro/get_voices"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "soniox",
        ProviderConfig {
            base_url: Some("https://api.soniox.com"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            tts_url: Some("https://tts-rt.soniox.com/tts"),
            stt_url: Some("https://api.soniox.com/v1/transcriptions"),
            voices_url: Some("https://api.soniox.com/v1/tts-models"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "specstream",
        ProviderConfig {
            base_url: Some("https://api.specstream.ai/v1/web-search"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            search_url: Some("https://api.specstream.ai/v1/web-search"),
            search_method: Some(HttpMethod::Get),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "stability-ai",
        ProviderConfig {
            base_url: Some("https://api.stability.ai"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            image_url: Some("https://api.stability.ai/v2beta/stable-image/generate"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "sumopod",
        ProviderConfig {
            base_url: Some("https://ai.sumopod.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "synthetic",
        ProviderConfig {
            base_url: Some("https://api.synthetic.new/openai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "tavily",
        ProviderConfig {
            base_url: Some("https://api.tavily.com/search"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            search_url: Some("https://api.tavily.com/search"),
            search_method: Some(HttpMethod::Post),
            fetch_url: Some("https://api.tavily.com/extract"),
            fetch_method: Some(HttpMethod::Post),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "tencent",
        ProviderConfig {
            base_url: Some("https://api.hunyuan.cloud.tencent.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "tinyfish",
        ProviderConfig {
            base_url: Some("https://api.tinyfish.ai"),
            auth_header: Some("x-api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            fetch_url: Some("https://api.fetch.tinyfish.ai"),
            fetch_method: Some(HttpMethod::Post),
            search_url: Some("https://api.search.tinyfish.ai"),
            search_method: Some(HttpMethod::Get),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "together",
        ProviderConfig {
            base_url: Some("https://api.together.xyz/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "tokenharbor",
        ProviderConfig {
            base_url: Some("https://tokenharbor.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "tokenrouter",
        ProviderConfig {
            base_url: Some("https://api.tokenrouter.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            thinking_format: Some(ThinkingFormat::TokenRouter),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "topaz",
        ProviderConfig {
            base_url: Some("https://api.topaz.sh"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "tortoise",
        ProviderConfig {
            base_url: Some("http://localhost:5000/api/tts"),
            no_auth: true,
            tts_url: Some("http://localhost:5000/api/tts"),
            hidden: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "totu-ai",
        ProviderConfig {
            base_url: Some("https://totu-ai.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "trae",
        ProviderConfig {
            base_url: Some("https://core-normal.trae.ai/api/remote/v1"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            static_headers: &[
                ("X-Trae-Client-Type", "web"),
                ("X-Preferenced-Language", "en"),
                ("Referer", "https://solo.trae.ai/"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "uc-web",
        ProviderConfig {
            base_url: Some("https://internal.chatuncensored.ai"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "v1m",
        ProviderConfig {
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            systemone_url: Some("https://v1m.ir/v1/systemone"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "venice",
        ProviderConfig {
            base_url: Some("https://api.venice.ai/api/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            thinking_format: Some(ThinkingFormat::OpenAi),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "veoaifree-web",
        ProviderConfig {
            base_url: Some("https://veoaifree.com"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            no_auth: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "vercel-ai-gateway",
        ProviderConfig {
            base_url: Some("https://ai-gateway.vercel.sh/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            thinking_format: Some(ThinkingFormat::OpenAi),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "vertex",
        ProviderConfig {
            base_url: Some("https://aiplatform.googleapis.com/v1"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "vertex-partner",
        ProviderConfig {
            base_url: Some("https://aiplatform.googleapis.com/v1"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "volcengine-ark",
        ProviderConfig {
            base_url: Some("https://ark.cn-beijing.volces.com/api/coding/v3/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "voyage-ai",
        ProviderConfig {
            base_url: Some("https://api.voyageai.com/v1/embeddings"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "wellflow",
        ProviderConfig {
            base_url: Some("https://api.wellflow.dev/v1/chat/completions"),
            validate_url: Some("https://api.wellflow.dev/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "windsurf",
        ProviderConfig {
            base_url: Some(
                "https://server.codeium.com/exa.language_server_pb.LanguageServerService/GetChatMessage",
            ),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            static_headers: &[
                ("Content-Type", "application/grpc-web+proto"),
                ("Accept", "application/grpc-web+proto"),
                ("X-Grpc-Web", "1"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "workbuddy",
        ProviderConfig {
            base_url: Some("https://www.workbuddy.ai/v2/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            thinking_format: Some(ThinkingFormat::OpenAi),
            static_headers: &[
                ("X-Product", "SaaS"),
                ("X-IDE-Type", "WorkBuddy"),
                ("X-IDE-Name", "WorkBuddy"),
                ("X-Requested-With", "XMLHttpRequest"),
                ("X-Domain", "www.workbuddy.ai"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "xai",
        ProviderConfig {
            base_url: Some("https://api.x.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            image_url: Some("https://api.x.ai/v1/images/generations"),
            video_url: Some("https://api.x.ai/v1/videos"),
            tts_url: Some("https://api.x.ai/v1/tts"),
            stt_url: Some("https://api.x.ai/v1/stt"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "xiaomi-mimo",
        ProviderConfig {
            base_url: Some("https://api.xiaomimimo.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "xiaomi-tokenplan",
        ProviderConfig {
            base_url: Some("https://token-plan-sgp.xiaomimimo.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "xquik",
        ProviderConfig {
            base_url: Some("https://xquik.com/api/v1/x/tweets/search"),
            auth_header: Some("x-api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            search_url: Some("https://xquik.com/api/v1/x/tweets/search"),
            search_method: Some(HttpMethod::Get),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "youcom",
        ProviderConfig {
            base_url: Some("https://ydc-index.io/v1/search"),
            auth_header: Some("x-api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            search_url: Some("https://ydc-index.io/v1/search"),
            search_method: Some(HttpMethod::Get),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "zai-search",
        ProviderConfig {
            base_url: Some("https://api.z.ai/api/mcp/web_search"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            search_url: Some("https://api.z.ai/api/mcp/web_search"),
            search_method: Some(HttpMethod::Post),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "zcode",
        ProviderConfig {
            base_url: Some("https://zcode.z.ai/api/v1/zcode-plan/anthropic/v1/messages"),
            format: Some(ProviderFormat::Claude),
            executor_kind: ExecutorKind::Claude,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "zed",
        ProviderConfig {
            base_url: Some("https://cloud.zed.dev/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            static_headers: &[("content-type", "application/json")],
            ..ProviderConfig::EMPTY
        },
    ),
];
