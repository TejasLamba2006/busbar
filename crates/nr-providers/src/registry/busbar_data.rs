// Written by scripts/busbar_providers.mjs from Busbar's committed registry. Do not edit; rerun the script.

use crate::models::WireFormat;
use super::config::{AuthScheme, ExecutorKind, ProviderConfig, ProviderFormat};
use super::meta::{AuthMode, AuthType, Category, Fetcher, FetcherKind, Notice, ProviderMeta, ServiceKind};

type Pairs = &'static [(&'static str, &'static str)];
type ModelFormats = &'static [(&'static str, WireFormat, &'static [WireFormat])];

#[rustfmt::skip]
pub(super) static PROVIDERS: &[(&str, ProviderConfig)] = &[
    (
        "0w0",
        ProviderConfig {
            base_url: Some("https://0w0.hk/v1/chat/completions"),
            validate_url: Some("https://0w0.hk/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "agentrouter",
        ProviderConfig {
            base_url: Some("https://agentrouter.org/v1/chat/completions"),
            validate_url: Some("https://agentrouter.org/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            claude_messages_url: Some("https://agentrouter.org/v1/messages"),
            claude_auth_header: Some("x-api-key"),
            claude_auth_scheme: Some(AuthScheme::Raw),
            responses_url: Some("https://agentrouter.org/v1/responses"),
            static_headers: &[
                ("Anthropic-Version", "2023-06-01"),
                ("Anthropic-Beta", "claude-code-20250219,oauth-2025-04-20,interleaved-thinking-2025-05-14,context-management-2025-06-27,prompt-caching-scope-2026-01-05,advanced-tool-use-2025-11-20,effort-2025-11-24,structured-outputs-2025-12-15,fast-mode-2026-02-01,redact-thinking-2026-02-12,token-efficient-tools-2026-03-28"),
                ("Anthropic-Dangerous-Direct-Browser-Access", "true"),
                ("User-Agent", "claude-cli/2.1.322 (external, sdk-cli)"),
                ("X-App", "cli"),
                ("X-Stainless-Helper-Method", "stream"),
                ("X-Stainless-Retry-Count", "0"),
                ("X-Stainless-Runtime-Version", "v24.14.0"),
                ("X-Stainless-Package-Version", "0.80.0"),
                ("X-Stainless-Runtime", "node"),
                ("X-Stainless-Lang", "js"),
                ("X-Stainless-Arch", "x64"),
                ("X-Stainless-Os", "Linux"),
                ("X-Stainless-Timeout", "600"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "agnes-cn",
        ProviderConfig {
            base_url: Some("https://api.agnes-ai.cn/v1/chat/completions"),
            validate_url: Some("https://api.agnes-ai.cn/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "ai21",
        ProviderConfig {
            base_url: Some("https://api.ai21.com/studio/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "aihubmix",
        ProviderConfig {
            base_url: Some("https://aihubmix.com/v1/chat/completions"),
            validate_url: Some("https://aihubmix.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "aimlapi",
        ProviderConfig {
            base_url: Some("https://api.aimlapi.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "ainative",
        ProviderConfig {
            base_url: Some("https://api.ainative.studio/api/v1/chat/completions"),
            validate_url: Some("https://api.ainative.studio/api/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "aion",
        ProviderConfig {
            base_url: Some("https://api.aionlabs.ai/v1/chat/completions"),
            validate_url: Some("https://api.aionlabs.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "alibaba",
        ProviderConfig {
            base_url: Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1/chat/completions"),
            validate_url: Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "alibaba-cn",
        ProviderConfig {
            base_url: Some("https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions"),
            validate_url: Some("https://dashscope.aliyuncs.com/compatible-mode/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "ant-ling",
        ProviderConfig {
            base_url: Some("https://api.ant-ling.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "anyapi",
        ProviderConfig {
            base_url: Some("https://api.anyapi.ai/v1/chat/completions"),
            validate_url: Some("https://api.anyapi.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "apinex",
        ProviderConfig {
            base_url: Some("https://api.apinex.bond/v1/chat/completions"),
            validate_url: Some("https://api.apinex.bond/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "arcee-ai",
        ProviderConfig {
            base_url: Some("https://api.arcee.ai/api/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "auriko",
        ProviderConfig {
            base_url: Some("https://api.auriko.ai/v1/chat/completions"),
            validate_url: Some("https://api.auriko.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "baichuan",
        ProviderConfig {
            base_url: Some("https://api.baichuan-ai.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "baseten",
        ProviderConfig {
            base_url: Some("https://inference.baseten.co/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "bytez",
        ProviderConfig {
            base_url: Some("https://api.bytez.com/models/v2/openai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "cavoti",
        ProviderConfig {
            base_url: Some("https://cavoti.com/chat/completions"),
            validate_url: Some("https://cavoti.com/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "charm-hyper",
        ProviderConfig {
            base_url: Some("https://hyper.charm.land/v1/chat/completions"),
            validate_url: Some("https://hyper.charm.land/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "chat-oripe",
        ProviderConfig {
            base_url: Some("https://api.oriper.com/v1/chat/completions"),
            validate_url: Some("https://api.oriper.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "chatanywhere",
        ProviderConfig {
            base_url: Some("https://api.chatanywhere.org/v1/chat/completions"),
            validate_url: Some("https://api.chatanywhere.org/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "chenzk",
        ProviderConfig {
            base_url: Some("https://chenzk.top/v1/chat/completions"),
            validate_url: Some("https://chenzk.top/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "cloudcode-one",
        ProviderConfig {
            base_url: Some("https://api.cloudcode.one/v1/chat/completions"),
            validate_url: Some("https://api.cloudcode.one/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "codestral",
        ProviderConfig {
            base_url: Some("https://codestral.mistral.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "coze",
        ProviderConfig {
            base_url: Some("https://api.coze.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "crof",
        ProviderConfig {
            base_url: Some("https://crof.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "crowllm",
        ProviderConfig {
            base_url: Some("https://crowllm.com/v1/chat/completions"),
            validate_url: Some("https://crowllm.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "databricks",
        ProviderConfig {
            base_url: Some("https://adb-0000000000000000.0.azuredatabricks.net/serving-endpoints"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "deepinfra",
        ProviderConfig {
            base_url: Some("https://api.deepinfra.com/v1/openai/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "dgrid",
        ProviderConfig {
            base_url: Some("https://api.dgrid.ai/v1/chat/completions"),
            validate_url: Some("https://api.dgrid.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "digitalocean",
        ProviderConfig {
            base_url: Some("https://inference.do-ai.run/v1/chat/completions"),
            validate_url: Some("https://inference.do-ai.run/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "dit",
        ProviderConfig {
            base_url: Some("https://api.dit.ai/v1/chat/completions"),
            validate_url: Some("https://api.dit.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "doubao",
        ProviderConfig {
            base_url: Some("https://ark.cn-beijing.volces.com/api/v3/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "dxnt",
        ProviderConfig {
            base_url: Some("https://www.dxnt.com/v1/chat/completions"),
            validate_url: Some("https://www.dxnt.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "electronhub",
        ProviderConfig {
            base_url: Some("https://api.electronhub.ai/v1/chat/completions"),
            validate_url: Some("https://api.electronhub.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "eurouter",
        ProviderConfig {
            base_url: Some("https://api.eurouter.ai/v1/chat/completions"),
            validate_url: Some("https://api.eurouter.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "evomap",
        ProviderConfig {
            base_url: Some("https://api.evomap.ai/v1/chat/completions"),
            validate_url: Some("https://api.evomap.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "experientiallabs",
        ProviderConfig {
            base_url: Some("https://api.experientiallabs.ai/v1/chat/completions"),
            validate_url: Some("https://api.experientiallabs.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "factory",
        ProviderConfig {
            base_url: Some("https://api.factory.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "fastrouter",
        ProviderConfig {
            base_url: Some("https://api.fastrouter.ai/api/v1/chat/completions"),
            validate_url: Some("https://api.fastrouter.ai/api/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "free-ai",
        ProviderConfig {
            base_url: Some("https://api.free.ai/v1/chat/"),
            validate_url: Some("https://api.free.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "freeaiapikey",
        ProviderConfig {
            base_url: Some("https://api.freeaiapikey.com/v1/chat/completions"),
            validate_url: Some("https://api.freeaiapikey.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "freeinference",
        ProviderConfig {
            base_url: Some("https://freeinference.org/v1/chat/completions"),
            validate_url: Some("https://freeinference.org/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "freemodel-dev",
        ProviderConfig {
            base_url: Some("https://api.freemodel.dev/v1/chat/completions"),
            validate_url: Some("https://api.freemodel.dev/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "freetheai",
        ProviderConfig {
            base_url: Some("https://api.freetheai.xyz/v1/chat/completions"),
            validate_url: Some("https://api.freetheai.xyz/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "friendliai",
        ProviderConfig {
            base_url: Some("https://api.friendli.ai/serverless/v1/chat/completions"),
            validate_url: Some("https://api.friendli.ai/serverless/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "galadriel",
        ProviderConfig {
            base_url: Some("https://api.galadriel.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "getgoapi",
        ProviderConfig {
            base_url: Some("https://api.getgoapi.com/v1/chat/completions"),
            validate_url: Some("https://api.getgoapi.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "gigachat",
        ProviderConfig {
            base_url: Some("https://gigachat.devices.sberbank.ru/api/v1"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "gitlawb",
        ProviderConfig {
            base_url: Some("https://opengateway.gitlawb.com/v1/xiaomi-mimo"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            static_headers: &[
                ("User-Agent", "OpenClaude/1.0 (linux; x86_64)"),
                ("X-Title", "OpenClaude CLI"),
                ("HTTP-Referer", "https://github.com/Gitlawb/openclaude"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "gitlawb-gmi",
        ProviderConfig {
            base_url: Some("https://opengateway.gitlawb.com/v1/gmi-cloud"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            static_headers: &[
                ("User-Agent", "OpenClaude/1.0 (linux; x86_64)"),
                ("X-Title", "OpenClaude CLI"),
                ("HTTP-Referer", "https://github.com/Gitlawb/openclaude"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "gorouter",
        ProviderConfig {
            base_url: Some("https://gorouter.app/v1/chat/completions"),
            validate_url: Some("https://gorouter.app/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "greenpt",
        ProviderConfig {
            base_url: Some("https://api.greenpt.ai/v1/chat/completions"),
            validate_url: Some("https://api.greenpt.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "helixmind",
        ProviderConfig {
            base_url: Some("https://helixmind.online/v1/chat/completions"),
            validate_url: Some("https://helixmind.online/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "helyxai",
        ProviderConfig {
            base_url: Some("https://helyxai.space/v1/chat/completions"),
            validate_url: Some("https://helyxai.space/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "heroku",
        ProviderConfig {
            base_url: Some("https://us.inference.heroku.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "iflytek",
        ProviderConfig {
            base_url: Some("https://spark-api-open.xf-yun.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "inceptionlabs",
        ProviderConfig {
            base_url: Some("https://api.inceptionlabs.ai/v1/chat/completions"),
            validate_url: Some("https://api.inceptionlabs.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            systemone_url: Some("https://api.inceptionlabs.ai/v1/decisions"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "inference-net",
        ProviderConfig {
            base_url: Some("https://api.inference.net/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "inferx",
        ProviderConfig {
            base_url: Some("https://model.inferx.net/endpoints/v1/chat/completions"),
            validate_url: Some("https://model.inferx.net/endpoints/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "infron",
        ProviderConfig {
            base_url: Some("https://llm.onerouter.pro/v1/chat/completions"),
            validate_url: Some("https://llm.onerouter.pro/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "internlm",
        ProviderConfig {
            base_url: Some("https://chat.intern-ai.org.cn/api/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "kimi-coding-apikey",
        ProviderConfig {
            base_url: Some("https://api.kimi.com/coding/v1/messages?beta=true"),
            auth_header: Some("x-api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            format: Some(ProviderFormat::Claude),
            executor_kind: ExecutorKind::Claude,
            claude_messages_url: Some("https://api.kimi.com/coding/v1/messages?beta=true"),
            static_headers: &[
                ("Anthropic-Beta", "claude-code-20250219,interleaved-thinking-2025-05-14"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "lambda-ai",
        ProviderConfig {
            base_url: Some("https://api.lambda.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "liquid",
        ProviderConfig {
            base_url: Some("https://inference.liquid.ai/v1/chat/completions"),
            validate_url: Some("https://inference.liquid.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "literouter",
        ProviderConfig {
            base_url: Some("https://api.literouter.com/v1/chat/completions"),
            validate_url: Some("https://api.literouter.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "llamagate",
        ProviderConfig {
            base_url: Some("https://llamagate.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "llm-kiwi",
        ProviderConfig {
            base_url: Some("https://api.llm.kiwi/v1/chat/completions"),
            validate_url: Some("https://api.llm.kiwi/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "llmgateway",
        ProviderConfig {
            base_url: Some("https://api.llmgateway.io/v1/chat/completions"),
            validate_url: Some("https://api.llmgateway.io/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "logfare",
        ProviderConfig {
            base_url: Some("https://logfare.ai/v1/chat/completions"),
            validate_url: Some("https://logfare.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "longcat",
        ProviderConfig {
            base_url: Some("https://api.longcat.chat/openai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Raw),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "lumosel",
        ProviderConfig {
            base_url: Some("https://api.lumosel.vip/v1/messages"),
            validate_url: Some("https://api.lumosel.vip/v1/models"),
            auth_header: Some("x-api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            format: Some(ProviderFormat::Claude),
            executor_kind: ExecutorKind::Claude,
            claude_messages_url: Some("https://api.lumosel.vip/v1/messages"),
            static_headers: &[
                ("Anthropic-Beta", "claude-code-20250219,interleaved-thinking-2025-05-14"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "lyceum",
        ProviderConfig {
            base_url: Some("https://api.lyceum.technology/openai/v1/chat/completions"),
            validate_url: Some("https://api.lyceum.technology/openai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "maritalk",
        ProviderConfig {
            base_url: Some("https://chat.maritaca.ai/api"),
            auth_header: Some("key"),
            auth_scheme: Some(AuthScheme::Raw),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "meganova-ai",
        ProviderConfig {
            base_url: Some("https://api.meganova.ai/v1/chat/completions"),
            validate_url: Some("https://api.meganova.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "meta-llama",
        ProviderConfig {
            base_url: Some("https://api.llama.com/compat/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "mixlayer",
        ProviderConfig {
            base_url: Some("https://models.mixlayer.ai/v1/chat/completions"),
            validate_url: Some("https://models.mixlayer.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "mnn-ai",
        ProviderConfig {
            base_url: Some("https://api.mnnai.ru/v1/chat/completions"),
            validate_url: Some("https://api.mnnai.ru/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "modal",
        ProviderConfig {
            base_url: Some("https://api.modal.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "modelscope",
        ProviderConfig {
            base_url: Some("https://api-inference.modelscope.cn/v1/chat/completions"),
            validate_url: Some("https://api-inference.modelscope.cn/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "naga-ai",
        ProviderConfig {
            base_url: Some("https://api.naga.ac/v1/chat/completions"),
            validate_url: Some("https://api.naga.ac/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "nano-gpt",
        ProviderConfig {
            base_url: Some("https://nano-gpt.com/api/v1/chat/completions"),
            validate_url: Some("https://nano-gpt.com/api/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            systemone_url: Some("https://nano-gpt.com/api/v1/systemone"),
            systemone_path: Some("/api/v1/systemone"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "nara",
        ProviderConfig {
            base_url: Some("https://router.bynara.id/v1/chat/completions"),
            validate_url: Some("https://router.bynara.id/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            systemone_url: Some("https://router.bynara.id/v1/systemone"),
            systemone_path: Some("/v1/systemone"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "navy",
        ProviderConfig {
            base_url: Some("https://api.navy/v1/chat/completions"),
            validate_url: Some("https://api.navy/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "nlpcloud",
        ProviderConfig {
            base_url: Some("https://api.nlpcloud.io/v1/gpu"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "novita",
        ProviderConfig {
            base_url: Some("https://api.novita.ai/openai/v1/chat/completions"),
            validate_url: Some("https://api.novita.ai/openai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "nscale",
        ProviderConfig {
            base_url: Some("https://inference.api.nscale.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "nube",
        ProviderConfig {
            base_url: Some("https://ai.nube.sh/api/v1/chat/completions"),
            validate_url: Some("https://ai.nube.sh/api/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "numes",
        ProviderConfig {
            base_url: Some("https://api.numes.ai/api/v1/chat/completions"),
            validate_url: Some("https://api.numes.ai/api/v1/key"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "ofoxai",
        ProviderConfig {
            base_url: Some("https://api.ofox.ai/v1/chat/completions"),
            validate_url: Some("https://api.ofox.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "ollama-cloud",
        ProviderConfig {
            base_url: Some("https://ollama.com/v1/chat/completions"),
            validate_url: Some("https://ollama.com/api/tags"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "oneminai",
        ProviderConfig {
            base_url: Some("https://api.1min.ai/api/chat-with-ai"),
            auth_header: Some("api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "opendesign-go",
        ProviderConfig {
            base_url: Some("https://amr-link.open-design.ai/v1/chat/completions"),
            validate_url: Some("https://amr-link.open-design.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            claude_messages_url: Some("https://amr-link.open-design.ai/v1/messages"),
            responses_url: Some("https://amr-link.open-design.ai/v1/responses"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "openference",
        ProviderConfig {
            base_url: Some("https://api.openference.com/v1/chat/completions"),
            validate_url: Some("https://api.openference.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "openference-api",
        ProviderConfig {
            base_url: Some("https://api.openference.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "openvecta",
        ProviderConfig {
            base_url: Some("https://api.openvecta.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "opper",
        ProviderConfig {
            base_url: Some("https://api.opper.ai/v3/compat/chat/completions"),
            validate_url: Some("https://api.opper.ai/v3/compat/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "perch",
        ProviderConfig {
            base_url: Some("https://app.perchai.app/api/perch-terminal/model-call"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "pioneer",
        ProviderConfig {
            base_url: Some("https://api.pioneer.ai/v1/chat/completions"),
            auth_header: Some("x-api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "pixrouter",
        ProviderConfig {
            base_url: Some("https://pixrouter.com/v1/chat/completions"),
            validate_url: Some("https://pixrouter.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "plamo",
        ProviderConfig {
            base_url: Some("https://api.platform.preferredai.jp/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "poe",
        ProviderConfig {
            base_url: Some("https://api.poe.com/v1/chat/completions"),
            validate_url: Some("https://api.poe.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "poixe-ai",
        ProviderConfig {
            base_url: Some("https://api.poixe.com/v1/chat/completions"),
            validate_url: Some("https://api.poixe.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "pollinations",
        ProviderConfig {
            base_url: Some("https://gen.pollinations.ai/v1/chat/completions"),
            validate_url: Some("https://gen.pollinations.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "predibase",
        ProviderConfig {
            base_url: Some("https://serving.app.predibase.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "publicai",
        ProviderConfig {
            base_url: Some("https://api.publicai.co/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "qiniu",
        ProviderConfig {
            base_url: Some("https://api.qnaigc.com/v1/chat/completions"),
            validate_url: Some("https://api.qnaigc.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "qwen-cloud-token-plan",
        ProviderConfig {
            base_url: Some("https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1/chat/completions"),
            validate_url: Some("https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "regolo",
        ProviderConfig {
            base_url: Some("https://api.regolo.ai/v1/chat/completions"),
            validate_url: Some("https://api.regolo.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "reka",
        ProviderConfig {
            base_url: Some("https://api.reka.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "requesty",
        ProviderConfig {
            base_url: Some("https://router.requesty.ai/v1/chat/completions"),
            validate_url: Some("https://router.requesty.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "routesme",
        ProviderConfig {
            base_url: Some("https://routesme.online/v1/chat/completions"),
            validate_url: Some("https://routesme.online/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "routeway",
        ProviderConfig {
            base_url: Some("https://api.routeway.ai/v1/chat/completions"),
            validate_url: Some("https://api.routeway.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "sarvam",
        ProviderConfig {
            base_url: Some("https://api.sarvam.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            stt_url: Some("https://api.sarvam.ai/speech-to-text"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "scaleway",
        ProviderConfig {
            base_url: Some("https://api.scaleway.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "sealion",
        ProviderConfig {
            base_url: Some("https://api.sea-lion.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "seekai",
        ProviderConfig {
            base_url: Some("https://seekai.cc/v1/chat/completions"),
            validate_url: Some("https://seekai.cc/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "sparkdesk",
        ProviderConfig {
            base_url: Some("https://spark-api-open.xf-yun.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "speka",
        ProviderConfig {
            base_url: Some("https://speka.me/v1/chat/completions"),
            validate_url: Some("https://speka.me/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "stepfun",
        ProviderConfig {
            base_url: Some("https://api.stepfun.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "tabitoken",
        ProviderConfig {
            base_url: Some("https://tabitoken.com/v1/messages"),
            validate_url: Some("https://tabitoken.com/v1/models"),
            auth_header: Some("x-api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            format: Some(ProviderFormat::Claude),
            executor_kind: ExecutorKind::Claude,
            claude_messages_url: Some("https://tabitoken.com/v1/messages"),
            static_headers: &[
                ("Anthropic-Beta", "claude-code-20250219,interleaved-thinking-2025-05-14"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "token-kiosk",
        ProviderConfig {
            base_url: Some("https://agent-router.gaib.ai/v1/chat/completions"),
            validate_url: Some("https://agent-router.gaib.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "tokenlayer",
        ProviderConfig {
            base_url: Some("https://api.tokenlayer.net/v1/chat/completions"),
            validate_url: Some("https://api.tokenlayer.net/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "tokenreply",
        ProviderConfig {
            base_url: Some("https://api.tokenreply.com/v1/chat/completions"),
            validate_url: Some("https://api.tokenreply.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "tukenku",
        ProviderConfig {
            base_url: Some("https://tukenku.com/v1/chat/completions"),
            validate_url: Some("https://tukenku.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "typesafe",
        ProviderConfig {
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            systemone_url: Some("https://api.typesafe.ai/v1/systemone"),
            systemone_path: Some("/v1/systemone"),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "typhoon",
        ProviderConfig {
            base_url: Some("https://api.opentyphoon.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "uc-direct",
        ProviderConfig {
            base_url: Some("https://api.uncensored.com/api/v1"),
            auth_header: Some("x-api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "unorouter",
        ProviderConfig {
            base_url: Some("https://api.unorouter.com/v1/chat/completions"),
            validate_url: Some("https://api.unorouter.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "upstage",
        ProviderConfig {
            base_url: Some("https://api.upstage.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "utim",
        ProviderConfig {
            base_url: Some("https://api.utim.dev/api/playground/chat"),
            validate_url: Some("https://api.utim.dev/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            no_auth: true,
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "v0-vercel",
        ProviderConfig {
            base_url: Some("https://api.v0.dev/v1/chat/completions"),
            validate_url: Some("https://api.v0.dev/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "void-ai",
        ProviderConfig {
            base_url: Some("https://api.voidai.app/v1/chat/completions"),
            validate_url: Some("https://api.voidai.app/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "volcengine",
        ProviderConfig {
            base_url: Some("https://ark.cn-beijing.volces.com/api/v3/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "volcengine-agent-plan",
        ProviderConfig {
            base_url: Some("https://ark.cn-beijing.volces.com/api/plan/v3/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "volcengine-coding-plan",
        ProviderConfig {
            base_url: Some("https://ark.cn-beijing.volces.com/api/coding/v3/chat/completions"),
            validate_url: Some("/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "vsllm",
        ProviderConfig {
            base_url: Some("https://vsllm.com/v1/chat/completions"),
            validate_url: Some("https://vsllm.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "wafer",
        ProviderConfig {
            base_url: Some("https://wafer.ai/v1/chat/completions"),
            validate_url: Some("https://wafer.ai/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "wandb",
        ProviderConfig {
            base_url: Some("https://api.inference.wandb.ai/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "writer",
        ProviderConfig {
            base_url: Some("https://api.writer.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "x5lab",
        ProviderConfig {
            base_url: Some("https://api.x5lab.dev/v1/chat/completions"),
            validate_url: Some("https://api.x5lab.dev/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "xiaomi-mimo-token-plan",
        ProviderConfig {
            base_url: Some("https://token-plan-sgp.xiaomimimo.com/v1"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "xkiro",
        ProviderConfig {
            base_url: Some("https://api.xkiro.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "yi",
        ProviderConfig {
            base_url: Some("https://api.lingyiwanwu.com/v1/chat/completions"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "yolo-auto",
        ProviderConfig {
            base_url: Some("https://yolo-auto.com/v1/chat/completions"),
            validate_url: Some("https://yolo-auto.com/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "zai",
        ProviderConfig {
            base_url: Some("https://api.z.ai/api/anthropic/v1/messages?beta=true"),
            auth_header: Some("x-api-key"),
            auth_scheme: Some(AuthScheme::Raw),
            format: Some(ProviderFormat::Claude),
            executor_kind: ExecutorKind::Claude,
            claude_messages_url: Some("https://api.z.ai/api/anthropic/v1/messages?beta=true"),
            static_headers: &[
                ("Anthropic-Beta", "claude-code-20250219,interleaved-thinking-2025-05-14"),
            ],
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "zenmux",
        ProviderConfig {
            base_url: Some("https://zenmux.ai/api/v1/chat/completions"),
            validate_url: Some("https://zenmux.ai/api/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "zerolimitai",
        ProviderConfig {
            base_url: Some("https://www.zerolimitai.com/api/v1/chat/completions"),
            validate_url: Some("https://www.zerolimitai.com/api/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
    (
        "zylo-api",
        ProviderConfig {
            base_url: Some("https://api.zyloai.net/v1/chat/completions"),
            validate_url: Some("https://api.zyloai.net/v1/models"),
            auth_header: Some("Authorization"),
            auth_scheme: Some(AuthScheme::Bearer),
            ..ProviderConfig::EMPTY
        },
    ),
];

#[rustfmt::skip]
pub(super) static META: &[ProviderMeta] = &[
    ProviderMeta {
        id: "0w0",
        name: "0w0",
        alias: "0w0",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        notice: Some(Notice { text: None, api_key_url: None, signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://0w0.hk/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "agentrouter",
        name: "AgentRouter",
        alias: "agentrouter",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#10B981"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://agentrouter.org/register?aff=iBCR"),
        notice: Some(Notice { text: Some("$200 free credits on signup - multi-model routing gateway"), api_key_url: Some("https://agentrouter.org/register?aff=iBCR"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://agentrouter.org/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "agnes-cn",
        name: "Agnes AI (China)",
        alias: "agnes-cn",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#047857"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://api.agnes-ai.cn"),
        notice: Some(Notice { text: Some("Permanently free, no API credit card required."), api_key_url: Some("https://api.agnes-ai.cn"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.agnes-ai.cn/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "ai21",
        name: "AI21 Labs",
        alias: "ai21",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0284C7"),
        icon: Some("psychology_alt"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.ai21.com"),
        notice: Some(Notice { text: Some("$10 trial credits on signup (valid 3 months), no credit card required"), api_key_url: Some("https://www.ai21.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "aihubmix",
        name: "aihubmix",
        alias: "aihubmix",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        notice: Some(Notice { text: None, api_key_url: None, signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://aihubmix.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "aimlapi",
        name: "AI/ML API",
        alias: "aimlapi",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://aimlapi.com"),
        notice: Some(Notice { text: Some("Free tier paused (2026), AI/ML API is now pay-as-you-go only (min $20 top-up); no recurring free credits."), api_key_url: Some("https://aimlapi.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "ainative",
        name: "AINative Studio",
        alias: "ainative",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#7C3AED"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://ainative.studio"),
        notice: Some(Notice { text: Some("Free tier ~10M tokens/month (claimed) across Qwen3, Llama 4, DeepSeek R1 and more."), api_key_url: Some("https://ainative.studio"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.ainative.studio/api/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "aion",
        name: "Aion Labs",
        alias: "aion",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0EA5E9"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.aionlabs.ai"),
        notice: Some(Notice { text: Some("Free tier ~20k tokens/day across the Aion reasoning models."), api_key_url: Some("https://www.aionlabs.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.aionlabs.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "alibaba",
        name: "Alibaba Cloud Model Studio",
        alias: "alibaba",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#FF6600"),
        icon: Some("cloud_queue"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://bailian.console.alibabacloud.com/"),
        notice: Some(Notice { text: None, api_key_url: Some("https://bailian.console.alibabacloud.com/"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "alibaba-cn",
        name: "Alibaba (China)",
        alias: "alibaba-cn",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#FF6600"),
        icon: Some("cloud_queue"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://dashscope.console.aliyun.com/"),
        notice: Some(Notice { text: None, api_key_url: Some("https://dashscope.console.aliyun.com/"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://dashscope.aliyuncs.com/compatible-mode/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "ant-ling",
        name: "Ant Ling / Ring (inclusionAI)",
        alias: "ant-ling",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#1677FF"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://developer.ant-ling.com/en/docs/"),
        notice: Some(Notice { text: Some("500,000 free tokens per day per account (resets 02:00 UTC+8, no rollover)"), api_key_url: Some("https://developer.ant-ling.com/en/docs/"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "anyapi",
        name: "AnyAPI AI",
        alias: "anyapi",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0EA5E9"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://anyapi.ai"),
        notice: Some(Notice { text: Some("Free plan: 100,000 ANY Tokens/day and 100 RPM for eligible Free/Basic models; no credit card required."), api_key_url: Some("https://anyapi.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.anyapi.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "apinex",
        name: "apinex",
        alias: "apinex",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        notice: Some(Notice { text: None, api_key_url: None, signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.apinex.bond/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "arcee-ai",
        name: "Arcee AI",
        alias: "arcee-ai",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#8B5CF6"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://arcee.ai"),
        notice: Some(Notice { text: Some("Free Trinity Large Thinking model (262K context). No credit card required."), api_key_url: Some("https://arcee.ai"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "auriko",
        name: "Auriko",
        alias: "auriko",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0891B2"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.auriko.ai"),
        notice: Some(Notice { text: Some("Free plan publishes 1,000 Platform RPM and 10,000 BYOK RPM. Platform inference still passes through provider cost; this is not a free-token pool or unlimited free inference."), api_key_url: Some("https://www.auriko.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.auriko.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "baichuan",
        name: "Baichuan",
        alias: "baichuan",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.baichuan-ai.com/"),
        notice: Some(Notice { text: Some("Free Baichuan models. Popular Chinese LLM startup."), api_key_url: Some("https://www.baichuan-ai.com/"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "baseten",
        name: "Baseten",
        alias: "baseten",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#111827"),
        icon: Some("deployed_code"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://baseten.co"),
        notice: Some(Notice { text: Some("$30 free trial credits for GPU inference"), api_key_url: Some("https://baseten.co"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "bytez",
        name: "Bytez",
        alias: "bytez",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("api"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://bytez.com"),
        notice: Some(Notice { text: Some("$1 free credits, refreshes every 4 weeks"), api_key_url: Some("https://bytez.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "cavoti",
        name: "cavoti",
        alias: "cavoti",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        notice: Some(Notice { text: None, api_key_url: None, signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://cavoti.com/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "charm-hyper",
        name: "Charm Hyper",
        alias: "charm-hyper",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#7C3AED"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://hyper.charm.land"),
        notice: Some(Notice { text: Some("100 free monthly Hypercredits on signup"), api_key_url: Some("https://hyper.charm.land"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://hyper.charm.land/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "chat-oripe",
        name: "Chat Oripe",
        alias: "chat-oripe",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#64748B"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://api.oriper.com"),
        notice: Some(Notice { text: Some("Official metadata advertises 2M tokens/month, but the public site and documentation were blocked during audit; treat the quota and brand mapping as unconfirmed."), api_key_url: Some("https://api.oriper.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.oriper.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "chatanywhere",
        name: "ChatAnywhere",
        alias: "chatanywhere",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#2563EB"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://chatanywhere.tech"),
        notice: Some(Notice { text: Some("Personal, educational or research use only: public documentation cites 10,000 points/day and 200 requests/day per IP/key; do not use for commercial traffic."), api_key_url: Some("https://chatanywhere.tech"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.chatanywhere.org/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "chenzk",
        name: "Chenzk API",
        alias: "chenzk",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#10B981"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://chenzk.top"),
        notice: Some(Notice { text: None, api_key_url: Some("https://chenzk.top"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://chenzk.top/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "cloudcode-one",
        name: "CloudCode.ONE",
        alias: "cloudcode-one",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://cloudcode.one"),
        notice: Some(Notice { text: Some("Published free models include glm-4.7-flash and glm-4.6v-flash; no numeric quota is published, and key creation may require credit or a coupon."), api_key_url: Some("https://cloudcode.one"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.cloudcode.one/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "codestral",
        name: "Codestral",
        alias: "codestral",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#FF7000"),
        icon: Some("terminal"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://mistral.ai"),
        notice: Some(Notice { text: None, api_key_url: Some("https://mistral.ai"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "coze",
        name: "Coze",
        alias: "coze",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#3B82F6"),
        icon: Some("smart_toy"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://coze.com"),
        notice: Some(Notice { text: Some("Free ByteDance agent platform. Bot building + LLM access."), api_key_url: Some("https://coze.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "crof",
        name: "CrofAI",
        alias: "crof",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0EA5E9"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://crof.ai"),
        notice: Some(Notice { text: None, api_key_url: Some("https://crof.ai"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "crowllm",
        name: "CrowLLM",
        alias: "crowllm",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#E05A47"),
        icon: Some("crowllm"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://crowllm.com"),
        notice: Some(Notice { text: Some("Includes 78+ free models (:free suffix, including crow-uncensored:free, crow-limitless:free, crow-code-limitless:free, gemini-3.8-flash:free, qwen-3.8-max:free, deepseek-v4.1-flash:free)."), api_key_url: Some("https://crowllm.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://crowllm.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "databricks",
        name: "Databricks",
        alias: "databricks",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#F97316"),
        icon: Some("table_chart"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.databricks.com"),
        notice: Some(Notice { text: None, api_key_url: Some("https://www.databricks.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "deepinfra",
        name: "DeepInfra",
        alias: "deepinfra",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#2563EB"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://deepinfra.com"),
        notice: Some(Notice { text: Some("Free signup credits for API testing and model exploration"), api_key_url: Some("https://deepinfra.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "dgrid",
        name: "DGrid",
        alias: "dgrid",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#65A30D"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://dgrid.ai"),
        notice: Some(Notice { text: Some("DGrid Free Models Router: 10 requests/minute and 100 requests/day. A $5 lifetime top-up unlocks up to 20 requests/minute and 1,000 requests/day."), api_key_url: Some("https://dgrid.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.dgrid.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "digitalocean",
        name: "DigitalOcean",
        alias: "digitalocean",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0060FF"),
        icon: Some("cloud"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://docs.digitalocean.com/products/ai-platform/"),
        notice: Some(Notice { text: None, api_key_url: Some("https://docs.digitalocean.com/products/ai-platform/"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://inference.do-ai.run/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "dit",
        name: "DIT.ai",
        alias: "dit",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0EA5E9"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://dit.ai"),
        notice: Some(Notice { text: None, api_key_url: Some("https://dit.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.dit.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "doubao",
        name: "Doubao",
        alias: "doubao",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#FE2C55"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://doubao.com"),
        notice: Some(Notice { text: Some("Free Doubao models. ByteDance's chatbot."), api_key_url: Some("https://doubao.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "dxnt",
        name: "DXNT / DX Token",
        alias: "dxnt",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#111827"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.dxnt.com"),
        notice: Some(Notice { text: Some("Free accounts are documented at 100 calls/day; the quota may increase through invitations and can vary by account."), api_key_url: Some("https://www.dxnt.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://www.dxnt.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "electronhub",
        name: "Electron Hub",
        alias: "electronhub",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#22C55E"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.electronhub.ai"),
        notice: Some(Notice { text: Some("Free plan: 5 RPM, $0.25 weekly credits and 10 Neutrinos/day for :free models; family budgets also apply."), api_key_url: Some("https://www.electronhub.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.electronhub.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "eurouter",
        name: "EURouter",
        alias: "eurouter",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#1D4ED8"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://eurouter.ai"),
        notice: Some(Notice { text: None, api_key_url: Some("https://eurouter.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.eurouter.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "evomap",
        name: "evomap",
        alias: "evomap",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        notice: Some(Notice { text: None, api_key_url: None, signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.evomap.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "experientiallabs",
        name: "experientiallabs",
        alias: "experientiallabs",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        notice: Some(Notice { text: None, api_key_url: None, signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.experientiallabs.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "factory",
        name: "Factory",
        alias: "factory",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0F172A"),
        icon: Some("smart_toy"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://factory.ai"),
        notice: Some(Notice { text: None, api_key_url: Some("https://factory.ai"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "fastrouter",
        name: "FastRouter",
        alias: "fastrouter",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#F97316"),
        icon: Some("speed"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://fastrouter.ai"),
        notice: Some(Notice { text: Some("Models with the :free suffix allow 10 requests/day per organization and model; availability may change."), api_key_url: Some("https://fastrouter.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.fastrouter.ai/api/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "free-ai",
        name: "Free.ai",
        alias: "free-ai",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#16A34A"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://free.ai"),
        notice: Some(Notice { text: Some("30,000 tokens/day cover self-hosted models after email verification. Usage beyond the pool can bill at raw cost, and premium external models are paid."), api_key_url: Some("https://free.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.free.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "freeaiapikey",
        name: "FreeAIAPIKey",
        alias: "freeaiapikey",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#F59E0B"),
        icon: Some("vpn_key"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://freeaiapikey.com"),
        notice: Some(Notice { text: None, api_key_url: Some("https://freeaiapikey.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.freeaiapikey.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "freeinference",
        name: "FreeInference",
        alias: "freeinference",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#8B5CF6"),
        icon: Some("science"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://freeinference.org"),
        notice: Some(Notice { text: Some("Free research access without a card; non-Harvard applicants require manual approval and no numeric quota is publicly guaranteed."), api_key_url: Some("https://freeinference.org"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://freeinference.org/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "freemodel-dev",
        name: "FreeModel.dev",
        alias: "freemodel-dev",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#8B5CF6"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://freemodel.dev"),
        notice: Some(Notice { text: Some("OpenAI-compatible API gateway (gpt-6-luna, gpt-6-sol, gpt-6-astra). Requires active account balance on freemodel.dev."), api_key_url: Some("https://freemodel.dev"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.freemodel.dev/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "freetheai",
        name: "FreeTheAi",
        alias: "freetheai",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#22C55E"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://freetheai.xyz"),
        notice: Some(Notice { text: Some("Free OpenAI-compatible gateway, sign up via Discord for an API key."), api_key_url: Some("https://freetheai.xyz"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.freetheai.xyz/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "friendliai",
        name: "FriendliAI",
        alias: "friendliai",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#EC4899"),
        icon: Some("handshake"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://friendli.ai"),
        notice: Some(Notice { text: Some("Free tier for serverless inference, no credit card required"), api_key_url: Some("https://friendli.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.friendli.ai/serverless/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "galadriel",
        name: "Galadriel",
        alias: "galadriel",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#F59E0B"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://galadriel.com"),
        notice: Some(Notice { text: None, api_key_url: Some("https://galadriel.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "getgoapi",
        name: "GoAPI",
        alias: "getgoapi",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#FF6D00"),
        icon: Some("rocket_launch"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://api.getgoapi.com"),
        notice: Some(Notice { text: None, api_key_url: Some("https://api.getgoapi.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.getgoapi.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "gigachat",
        name: "GigaChat (Sber)",
        alias: "gigachat",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#10B981"),
        icon: Some("lock_person"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://developers.sber.ru"),
        notice: Some(Notice { text: None, api_key_url: Some("https://developers.sber.ru"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "gitlawb",
        name: "Gitlawb Opengateway (MiMo)",
        alias: "gitlawb",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#10B981"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://opengateway.gitlawb.com"),
        notice: Some(Notice { text: Some("Free MiMo (xiaomi/mimo-v2.5) revoked 2026-05, Opengateway is now a pay-as-you-go credit gateway; no recurring free model."), api_key_url: Some("https://opengateway.gitlawb.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "gitlawb-gmi",
        name: "Gitlawb Opengateway (GMI Cloud)",
        alias: "gitlawb-gmi",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#10B981"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://opengateway.gitlawb.com"),
        notice: Some(Notice { text: Some("Free Nemotron promo ended 2026-06, the GMI Cloud route is now pay-as-you-go credit only."), api_key_url: Some("https://opengateway.gitlawb.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "gorouter",
        name: "gorouter",
        alias: "gorouter",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        notice: Some(Notice { text: None, api_key_url: None, signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://gorouter.app/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "greenpt",
        name: "GreenPT",
        alias: "greenpt",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#15803D"),
        icon: Some("eco"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://greenpt.com"),
        notice: Some(Notice { text: Some("API subscription is free to create; inference is billed per token. No free inference allowance is published."), api_key_url: Some("https://greenpt.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.greenpt.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "helixmind",
        name: "HelixMind",
        alias: "helixmind",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#4F46E5"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://helixmind.online"),
        notice: Some(Notice { text: Some("Previously circulated 3 RPM/50 RPD and no-card claims were not confirmed during the 2026-08-02 audit; current quota and billing require account verification."), api_key_url: Some("https://helixmind.online"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://helixmind.online/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "helyxai",
        name: "Helyx AI",
        alias: "helyxai",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#7C3AED"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://helyxai.space"),
        notice: Some(Notice { text: Some("Operational Free plan documents 100,000 tokens/day; the site's separate 2M+ marketing claim conflicts and is not treated as a quota guarantee."), api_key_url: Some("https://helyxai.space"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://helyxai.space/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "heroku",
        name: "Heroku AI",
        alias: "heroku",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#7C3AED"),
        icon: Some("cloud_upload"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.heroku.com"),
        notice: Some(Notice { text: None, api_key_url: Some("https://www.heroku.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "iflytek",
        name: "iFlytek Spark",
        alias: "iflytek",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0066FF"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://xinghuo.xfyun.cn"),
        notice: Some(Notice { text: Some("Spark Lite is free (2 QPS rate-limited), but iFlytek ToS §2.4(3) prohibits programmatic extraction and requires Chinese real-name auth, use with caution."), api_key_url: Some("https://xinghuo.xfyun.cn"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "inceptionlabs",
        name: "inceptionlabs",
        alias: "inceptionlabs",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm, ServiceKind::Systemone],
        notice: Some(Notice { text: None, api_key_url: None, signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.inceptionlabs.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "inference-net",
        name: "Inference.net",
        alias: "inference-net",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#2563EB"),
        icon: Some("dns"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://inference.net"),
        notice: Some(Notice { text: Some("$25 free credits on signup plus research grants available"), api_key_url: Some("https://inference.net"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "inferx",
        name: "InferX",
        alias: "inferx",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#475569"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://model.inferx.net/catalog/endpoints"),
        notice: Some(Notice { text: None, api_key_url: Some("https://model.inferx.net/"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://model.inferx.net/endpoints/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "infron",
        name: "Infron",
        alias: "infron",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        notice: Some(Notice { text: None, api_key_url: None, signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://llm.onerouter.pro/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "internlm",
        name: "InternLM (Intern-S1)",
        alias: "internlm",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#4F46E5"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://internlm.intern-ai.org.cn/"),
        notice: Some(Notice { text: Some("Free monthly quota ~1M input / 3M output tokens (~10 RPM)"), api_key_url: Some("https://internlm.intern-ai.org.cn/"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "kimi-coding-apikey",
        name: "Kimi Code API Key",
        alias: "kimi-coding-apikey",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#1E40AF"),
        icon: Some("psychology"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.kimi.ai/code?aff=omniroute"),
        notice: Some(Notice { text: None, api_key_url: Some("https://www.kimi.ai/code?aff=omniroute"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "lambda-ai",
        name: "Lambda AI",
        alias: "lambda-ai",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#7C3AED"),
        icon: Some("bolt"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://lambda.ai"),
        notice: Some(Notice { text: None, api_key_url: Some("https://lambda.ai"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "liquid",
        name: "Liquid AI",
        alias: "liquid",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#06B6D4"),
        icon: Some("water_drop"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://liquid.ai"),
        notice: Some(Notice { text: Some("Free LFM2.5-1.2B-Thinking and LFM2.5-1.2B-Instruct models. MIT spinoff, hybrid architecture."), api_key_url: Some("https://liquid.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://inference.liquid.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "literouter",
        name: "LiteRouter",
        alias: "literouter",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#2563EB"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://literouter.com"),
        notice: Some(Notice { text: Some("Free model variants use the :free suffix; daily credit limits vary by model and free input is capped at 5,000 tokens."), api_key_url: Some("https://literouter.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.literouter.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "llamagate",
        name: "LlamaGate",
        alias: "llamagate",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#16A34A"),
        icon: Some("gate"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://llamagate.ai"),
        notice: Some(Notice { text: None, api_key_url: Some("https://llamagate.ai"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "llm-kiwi",
        name: "LLM.Kiwi",
        alias: "llm-kiwi",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#84CC16"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://llm.kiwi"),
        notice: Some(Notice { text: Some("Free plan exposes auto and hrLLM; the published 40 requests/hour limit applies to hrLLM."), api_key_url: Some("https://llm.kiwi"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.llm.kiwi/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "llmgateway",
        name: "LLM Gateway",
        alias: "llmgateway",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://llmgateway.io"),
        notice: Some(Notice { text: Some("Hosted Free plan: free-priced models are limited to 5 requests per 10 minutes when the account has no credits."), api_key_url: Some("https://llmgateway.io"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.llmgateway.io/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "logfare",
        name: "Logfare",
        alias: "logfare",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#22C55E"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://logfare.ai"),
        notice: Some(Notice { text: Some("Free OpenAI-compatible inference, no rate limits, no card. Logfare logs every request (prompts, completions, metadata) for internal research; opt out at /consent. Read https://logfare.ai/tos and https://logfare.ai/privacy before use."), api_key_url: Some("https://logfare.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://logfare.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "longcat",
        name: "LongCat AI",
        alias: "longcat",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#FF6B9D"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://longcat.chat/platform/docs"),
        notice: Some(Notice { text: Some("Free: one-time 10M-token grant after account signup + KYC verification (LongCat-2.0). One-time only, not a recurring daily/monthly allowance."), api_key_url: Some("https://longcat.chat/platform/docs"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "lumosel",
        name: "lumosel",
        alias: "lumosel",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        notice: Some(Notice { text: None, api_key_url: None, signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.lumosel.vip/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "lyceum",
        name: "Lyceum",
        alias: "lyceum",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#4F46E5"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://lyceum.technology"),
        notice: Some(Notice { text: Some("Includes monthly free credits toward serverless inference usage."), api_key_url: Some("https://lyceum.technology"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.lyceum.technology/openai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "maritalk",
        name: "Maritalk",
        alias: "maritalk",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#1D4ED8"),
        icon: Some("translate"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.maritaca.ai"),
        notice: Some(Notice { text: None, api_key_url: Some("https://www.maritaca.ai"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "meganova-ai",
        name: "MegaNova AI",
        alias: "meganova-ai",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#7C3AED"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://meganova.ai"),
        notice: Some(Notice { text: Some("Free signup without a card. Published Tier 1 per-model quotas total 550 requests/day; they are not a shared global pool, and paid overage can apply if enabled."), api_key_url: Some("https://meganova.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.meganova.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "meta-llama",
        name: "Meta Llama API",
        alias: "meta-llama",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0F766E"),
        icon: Some("smart_toy"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://llama.developer.meta.com"),
        notice: Some(Notice { text: None, api_key_url: Some("https://llama.developer.meta.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "mixlayer",
        name: "Mixlayer",
        alias: "mixlayer",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0EA5E9"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.mixlayer.com"),
        notice: Some(Notice { text: Some("The qwen/qwen3.5-4b-free model is free for prototyping and rate-limited; no fixed public RPM or daily quota is confirmed."), api_key_url: Some("https://www.mixlayer.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://models.mixlayer.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "mnn-ai",
        name: "MNN AI",
        alias: "mnn-ai",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0F766E"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://mnnai.ru"),
        notice: Some(Notice { text: Some("Free plan: $1 monthly credits, 10 RPM and access only to models marked Free."), api_key_url: Some("https://mnnai.ru"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.mnnai.ru/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "modal",
        name: "Modal",
        alias: "modal",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#7C3AED"),
        icon: Some("cloud_queue"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://modal.com/docs"),
        notice: Some(Notice { text: Some("$30/month free credits for new accounts"), api_key_url: Some("https://modal.com/docs"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "modelscope",
        name: "ModelScope",
        alias: "modelscope",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#FF6A00"),
        icon: Some("cloud"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://modelscope.cn"),
        notice: Some(Notice { text: Some("Free tier via ModelScope API-Inference, Alibaba account required."), api_key_url: Some("https://modelscope.cn"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api-inference.modelscope.cn/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "naga-ai",
        name: "Naga AI",
        alias: "naga-ai",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#059669"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://naga.ac"),
        notice: Some(Notice { text: Some("Models marked :free are publicly listed, but no numeric quota is confirmed. Naga's policy warns that free-tier prompts and outputs may be collected or used for training."), api_key_url: Some("https://naga.ac"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.naga.ac/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "nano-gpt",
        name: "NanoGPT",
        alias: "nano-gpt",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#4F46E5"),
        icon: Some("chat"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm, ServiceKind::Systemone],
        website: Some("https://nano-gpt.com"),
        notice: Some(Notice { text: None, api_key_url: Some("https://nano-gpt.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://nano-gpt.com/api/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "nara",
        name: "NaraRouter",
        alias: "nara",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#EC4899"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm, ServiceKind::Systemone],
        website: Some("https://bynara.id"),
        notice: Some(Notice { text: Some("Free plan: one 7M tokens/day bucket per account (15 req/min) across the plan's 8 models; others need credit."), api_key_url: Some("https://bynara.id"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://router.bynara.id/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "navy",
        name: "NavyAI",
        alias: "navy",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#1E3A8A"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://api.navy"),
        notice: Some(Notice { text: Some("Free plan is one shared 150K tokens/day pool at 20 RPM. Each model carries a token multiplier, so heavier models drain the pool faster (grok-4 at 10x is ~15K real tokens/day)."), api_key_url: Some("https://api.navy"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.navy/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "nlpcloud",
        name: "NLP Cloud",
        alias: "nlpcloud",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#2196F3"),
        icon: Some("psychology"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://docs.nlpcloud.com"),
        notice: Some(Notice { text: Some("Trial credits for new accounts"), api_key_url: Some("https://docs.nlpcloud.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "novita",
        name: "Novita AI",
        alias: "novita",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#FF4081"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://novita.ai"),
        notice: Some(Notice { text: Some("$0.50 trial credits on signup (valid about 1 year)"), api_key_url: Some("https://novita.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.novita.ai/openai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "nscale",
        name: "nScale",
        alias: "nscale",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0891B2"),
        icon: Some("token"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://nscale.com"),
        notice: Some(Notice { text: Some("$5 free credits on signup for inference testing"), api_key_url: Some("https://nscale.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "nube",
        name: "Nube.sh",
        alias: "nube",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#2563EB"),
        icon: Some("cloud"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://nube.sh"),
        notice: Some(Notice { text: None, api_key_url: Some("https://nube.sh"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://ai.nube.sh/api/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "numes",
        name: "Numes",
        alias: "numes",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#18181B"),
        icon: Some("numes"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://numes.ai"),
        notice: Some(Notice { text: Some("Includes 338 models with 8 1M-context :free models (z-ai/glm-5.3-flash:free, z-ai/glm-5.3:free, deepseek/deepseek-v4.1-flash-1017:free, moonshotai/kimi-k3.1-pro:free)."), api_key_url: Some("https://numes.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.numes.ai/api/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "ofoxai",
        name: "OfoxAI",
        alias: "ofoxai",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0F766E"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://ofox.ai"),
        notice: Some(Notice { text: Some("The current catalog advertises 10+ free models without a public numeric quota; review upstream provenance, retention and training terms before production use."), api_key_url: Some("https://ofox.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.ofox.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "ollama-cloud",
        name: "Ollama Cloud",
        alias: "ollama-cloud",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#58A6FF"),
        icon: Some("cloud"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://ollama.com/settings/keys"),
        notice: Some(Notice { text: None, api_key_url: Some("https://ollama.com/settings/keys"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://ollama.com/api/tags", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "oneminai",
        name: "1min.AI",
        alias: "oneminai",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://1min.ai"),
        notice: Some(Notice { text: None, api_key_url: Some("https://1min.ai"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "opendesign-go",
        name: "OpenDesign Go",
        alias: "odg",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#733CEB"),
        icon: Some("design_services"),
        priority: 118,
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://go.open-design.ai"),
        notice: Some(Notice { text: Some("OpenDesign Go subscription (Go: $8 first month, then $10/mo). One key reaches DeepSeek, GLM, Kimi, MiMo, Qwen, GPT, Claude, Gemini and Grok over the OpenAI, Anthropic and Responses wires."), api_key_url: Some("https://open-design.ai/cloud/api-keys"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "openference",
        name: "openference",
        alias: "openference",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        notice: Some(Notice { text: None, api_key_url: None, signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.openference.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "openference-api",
        name: "Openference API",
        alias: "openference-api",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("openference"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://openference.com"),
        notice: Some(Notice { text: Some("Free tier: includes Qwen3.8 27b and Llama 3.2 3B, see openference.com/pricing for current terms"), api_key_url: Some("https://openference.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "openvecta",
        name: "OpenVecta",
        alias: "openvecta",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#7C3AED"),
        icon: Some("vector_polygon"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://openvecta.com"),
        notice: Some(Notice { text: Some("Free credits on signup for OpenAI-compatible inference across LLMs, embeddings, and reasoning models"), api_key_url: Some("https://openvecta.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "opper",
        name: "Opper",
        alias: "opper",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://opper.ai"),
        notice: Some(Notice { text: None, api_key_url: Some("https://opper.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.opper.ai/v3/compat/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "perch",
        name: "Perch (Plan-Based)",
        alias: "pc",
        category: Category::OAuth,
        color: Some("#0EA5E9"),
        icon: Some("terminal"),
        priority: 187,
        auth_modes: &[AuthMode::OAuth],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://perchai.app"),
        notice: Some(Notice { text: Some("Sign in with Google or GitHub in the browser popup. Busbar keeps its own Perch session; do not paste the perchai-cli session file (Supabase rotates refresh tokens, so sharing one logs the other out). Available models depend on your Perch plan."), api_key_url: None, signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "pioneer",
        name: "Pioneer AI",
        alias: "pioneer",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#7C5CFF"),
        icon: Some("rocket_launch"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://pioneer.ai"),
        notice: Some(Notice { text: None, api_key_url: Some("https://pioneer.ai"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "pixrouter",
        name: "PixRouter",
        alias: "pixrouter",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#EC4899"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://pixrouter.com"),
        notice: Some(Notice { text: Some("Multi-model OpenAI/Anthropic/Responses gateway (630+ models including Claude 5.5, GPT-6, Gemini 4, Qwen 3.8, DeepSeek V4, Firefly)."), api_key_url: Some("https://pixrouter.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://pixrouter.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "plamo",
        name: "PLaMo",
        alias: "plamo",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#DC2626"),
        icon: Some("public"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://plamo.preferredai.jp/api"),
        notice: Some(Notice { text: None, api_key_url: Some("https://plamo.preferredai.jp/api"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "poe",
        name: "Poe",
        alias: "poe",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#F97316"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://creator.poe.com/api-reference"),
        notice: Some(Notice { text: None, api_key_url: Some("https://creator.poe.com/api-reference"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.poe.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "poixe-ai",
        name: "Poixe AI",
        alias: "poixe-ai",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#EA580C"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://poixe.com"),
        notice: Some(Notice { text: Some("Current public free limits are small and model-group specific: 2 RPM/5 RPD for large-cup models and 20 RPM/50 RPD for small-cup models."), api_key_url: Some("https://poixe.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.poixe.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "pollinations",
        name: "Pollinations AI",
        alias: "pollinations",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#4CAF50"),
        icon: Some("local_florist"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://pollinations.ai"),
        notice: Some(Notice { text: Some("Free keyless tier: openai, openai-fast, openai-large, qwen-coder, mistral, deepseek, grok, gemini-flash-lite-3.1, perplexity-fast, perplexity-reasoning. Premium models (claude, gemini, midijourney) require a Pollinations API key from enter.pollinations.ai."), api_key_url: Some("https://pollinations.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://gen.pollinations.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "predibase",
        name: "Predibase",
        alias: "predibase",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0F766E"),
        icon: Some("deployed_code_history"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://predibase.com"),
        notice: Some(Notice { text: Some("$25 free trial credits (30-day validity)"), api_key_url: Some("https://predibase.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "publicai",
        name: "PublicAI",
        alias: "publicai",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#059669"),
        icon: Some("public"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://publicai.co"),
        notice: Some(Notice { text: Some("Requires an API key, one-time signup credit, then paid"), api_key_url: Some("https://publicai.co"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "qiniu",
        name: "Qiniu",
        alias: "qiniu",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#1E88E5"),
        icon: Some("cloud"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.qiniu.com"),
        notice: Some(Notice { text: None, api_key_url: Some("https://www.qiniu.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.qnaigc.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "qwen-cloud-token-plan",
        name: "Qwen Cloud Token Plan",
        alias: "qwen-cloud-token-plan",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#615CED"),
        icon: Some("cloud"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.qwencloud.com/pricing/token-plan"),
        notice: Some(Notice { text: None, api_key_url: Some("https://www.qwencloud.com/pricing/token-plan"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "regolo",
        name: "Regolo AI",
        alias: "regolo",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://regolo.ai"),
        notice: Some(Notice { text: None, api_key_url: Some("https://regolo.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.regolo.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "reka",
        name: "Reka",
        alias: "reka",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#111827"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://docs.reka.ai/chat/overview"),
        notice: Some(Notice { text: Some("$10/month recurring free API credits"), api_key_url: Some("https://docs.reka.ai/chat/overview"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "requesty",
        name: "Requesty",
        alias: "requesty",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://requesty.ai"),
        notice: Some(Notice { text: Some("Free tier ~200 requests/day - multi-model routing gateway (300+ models)"), api_key_url: Some("https://requesty.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://router.requesty.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "routesme",
        name: "routesme",
        alias: "routesme",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        notice: Some(Notice { text: None, api_key_url: None, signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://routesme.online/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "routeway",
        name: "Routeway",
        alias: "routeway",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#F59E0B"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://routeway.ai"),
        notice: Some(Notice { text: Some("Free models (:free suffix) at ~5 RPM / 200 RPD across Llama, Nemotron, Step and Laguna."), api_key_url: Some("https://routeway.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.routeway.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "sarvam",
        name: "Sarvam AI",
        alias: "sarvam",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0EA5E9"),
        icon: Some("public"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm, ServiceKind::Stt],
        website: Some("https://docs.sarvam.ai"),
        notice: Some(Notice { text: Some("₹1,000 in free signup credits, never expire"), api_key_url: Some("https://docs.sarvam.ai"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "scaleway",
        name: "Scaleway AI",
        alias: "scaleway",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#4F0599"),
        icon: Some("cloud"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.scaleway.com/en/docs/ai-data/generative-apis/"),
        notice: Some(Notice { text: Some("1M free tokens for new accounts, EU/GDPR compliant (Paris), Qwen3 235B & Llama 70B"), api_key_url: Some("https://www.scaleway.com/en/docs/ai-data/generative-apis/"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "sealion",
        name: "SEA-LION",
        alias: "sealion",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0D9488"),
        icon: Some("public"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://sea-lion.ai"),
        notice: Some(Notice { text: Some("Permanently free at 10 RPM, AI Singapore's Southeast-Asian models (Llama/Qwen/Gemma SEA-LION)."), api_key_url: Some("https://sea-lion.ai"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "seekai",
        name: "SeekAi",
        alias: "seekai",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0D9488"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://seekai.cc"),
        notice: Some(Notice { text: Some("Signup credit toward available models; amount and eligibility are set by SeekAi, not OmniRoute."), api_key_url: Some("https://seekai.cc"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://seekai.cc/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "sparkdesk",
        name: "SparkDesk",
        alias: "sparkdesk",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0066FF"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://xinghuo.xfyun.cn"),
        notice: Some(Notice { text: Some("Spark Lite free (alias for iflytek), but ToS restricts to personal/non-commercial use and prohibits relaying access to third parties, use with caution."), api_key_url: Some("https://xinghuo.xfyun.cn"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "speka",
        name: "Speka AI",
        alias: "speka",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#DB2777"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://speka.me"),
        notice: Some(Notice { text: Some("Free plan: $1 monthly usage, 10 RPM, one API key and access to open models and the playground; no card required."), api_key_url: Some("https://speka.me"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://speka.me/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "stepfun",
        name: "StepFun",
        alias: "stepfun",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#8B5CF6"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://stepfun.com"),
        notice: Some(Notice { text: Some("Free Step-2 models. Chinese AI company."), api_key_url: Some("https://stepfun.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "tabitoken",
        name: "TabiToken",
        alias: "tabitoken",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#F97316"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://tabitoken.com"),
        notice: Some(Notice { text: None, api_key_url: Some("https://tabitoken.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://tabitoken.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "token-kiosk",
        name: "Token Kiosk",
        alias: "token-kiosk",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://agent-router.gaib.ai"),
        notice: Some(Notice { text: None, api_key_url: Some("https://agent-router.gaib.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://agent-router.gaib.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "tokenlayer",
        name: "tokenlayer",
        alias: "tokenlayer",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        notice: Some(Notice { text: None, api_key_url: None, signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.tokenlayer.net/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "tokenreply",
        name: "TokenReply",
        alias: "tokenreply",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#3B82F6"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.tokenreply.com"),
        notice: Some(Notice { text: Some("Free-tagged models have model- and campaign-specific daily limits; no fixed global free quota is published."), api_key_url: Some("https://www.tokenreply.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.tokenreply.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "tukenku",
        name: "tukenku",
        alias: "tukenku",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        notice: Some(Notice { text: None, api_key_url: None, signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://tukenku.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "typesafe",
        name: "TypeSafe (Jev / System One)",
        alias: "ts",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#E551BA"),
        icon: Some("psychology"),
        priority: 42,
        passthrough_models: true,
        service_kinds: &[ServiceKind::Systemone],
        website: Some("https://docs.typesafe.ai"),
        notice: Some(Notice { text: Some("Official TypeSafe System One (Jev) calibrated decision engine (choice, score, noul, box)."), api_key_url: Some("https://console.typesafe.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.typesafe.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "typhoon",
        name: "Typhoon",
        alias: "typhoon",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#7C3AED"),
        icon: Some("public"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://docs.opentyphoon.ai"),
        notice: Some(Notice { text: Some("Free API key with a 5 req/s and 200 req/m rate limit."), api_key_url: Some("https://docs.opentyphoon.ai"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "uc-direct",
        name: "UC Direct (uncensored.com)",
        alias: "uc-direct",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#111827"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://uncensored.com"),
        notice: Some(Notice { text: None, api_key_url: Some("https://uncensored.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "unorouter",
        name: "UnoRouter",
        alias: "unorouter",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#8B5CF6"),
        icon: Some("unorouter"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://unorouter.com"),
        notice: Some(Notice { text: Some("Models with the :free suffix do not debit balance; limit is 1 request/minute per free model per user."), api_key_url: Some("https://unorouter.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.unorouter.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "upstage",
        name: "Upstage",
        alias: "upstage",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0F766E"),
        icon: Some("trending_up"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.upstage.ai"),
        notice: Some(Notice { text: None, api_key_url: Some("https://www.upstage.ai"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "utim",
        name: "UTIM Playground",
        alias: "ut",
        category: Category::Free,
        color: Some("#7C5CFF"),
        icon: Some("terminal"),
        priority: 41,
        no_auth: true,
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://utim.dev"),
        models_fetcher: Some(Fetcher { url: "https://api.utim.dev/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "v0-vercel",
        name: "v0 (Vercel)",
        alias: "v0-vercel",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#111827"),
        icon: Some("code_blocks"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://v0.dev"),
        notice: Some(Notice { text: None, api_key_url: Some("https://v0.dev"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.v0.dev/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "void-ai",
        name: "Void AI",
        alias: "void-ai",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#111827"),
        icon: Some("science"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://voidai.app"),
        notice: Some(Notice { text: Some("The public model catalog marks some models with a free plan requirement, but access is conditional and no numeric quota is confirmed."), api_key_url: Some("https://voidai.app"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.voidai.app/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "volcengine",
        name: "Volcengine",
        alias: "volcengine",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#DC2626"),
        icon: Some("local_fire_department"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.volcengine.com"),
        notice: Some(Notice { text: None, api_key_url: Some("https://www.volcengine.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "volcengine-agent-plan",
        name: "Volcengine Ark Agent Plan",
        alias: "volcengine-agent-plan",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#DC2626"),
        icon: Some("local_fire_department"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://console.volcengine.com/ark/region:cn-beijing/subscription/agent-plan"),
        notice: Some(Notice { text: None, api_key_url: Some("https://console.volcengine.com/ark/region:cn-beijing/subscription/agent-plan"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "volcengine-coding-plan",
        name: "Volcengine Ark Coding Plan",
        alias: "volcengine-coding-plan",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#FF6A00"),
        icon: Some("code"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://console.volcengine.com/ark/region:cn-beijing/subscription/coding-plan"),
        notice: Some(Notice { text: None, api_key_url: Some("https://console.volcengine.com/ark/region:cn-beijing/subscription/coding-plan"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "vsllm",
        name: "vsllm",
        alias: "vsllm",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        notice: Some(Notice { text: None, api_key_url: None, signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://vsllm.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "wafer",
        name: "Wafer AI",
        alias: "wafer",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#6366F1"),
        icon: Some("layers"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://wafer.ai"),
        notice: Some(Notice { text: None, api_key_url: Some("https://wafer.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://wafer.ai/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "wandb",
        name: "Weights & Biases Inference",
        alias: "wandb",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#FFBE0B"),
        icon: Some("monitoring"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://wandb.ai"),
        notice: Some(Notice { text: None, api_key_url: Some("https://wandb.ai"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "writer",
        name: "Writer",
        alias: "writer",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#111827"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://dev.writer.com"),
        notice: Some(Notice { text: None, api_key_url: Some("https://dev.writer.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "x5lab",
        name: "X5Lab",
        alias: "x5lab",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#7C3AED"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://x5lab.dev"),
        notice: Some(Notice { text: None, api_key_url: Some("https://x5lab.dev"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.x5lab.dev/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "xiaomi-mimo-token-plan",
        name: "Xiaomi MiMo Token Plan",
        alias: "xiaomi-mimo-token-plan",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#EA580C"),
        icon: Some("devices"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://mimo.mi.com"),
        notice: Some(Notice { text: None, api_key_url: Some("https://mimo.mi.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "xkiro",
        name: "xKiro",
        alias: "xkiro",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#0EA5E9"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://xkiro.com"),
        notice: Some(Notice { text: Some("Free plan: 5M tokens/day per account across 40 upstream free models, 39 pinned here (Qwen, MiniMax, DeepSeek, Mistral, SenseNova), no card; past the daily allowance free requests get a 429 until the reset. RPM not published."), api_key_url: Some("https://xkiro.com"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "yi",
        name: "Yi (01.AI)",
        alias: "yi",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#10B981"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://01.ai"),
        notice: Some(Notice { text: Some("No free API tier (2026), Yi-Light retired; platform.01.ai is pay-as-you-go (Yi-Lightning paid). Open weights are download-only."), api_key_url: Some("https://01.ai"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "yolo-auto",
        name: "Yolo-Auto",
        alias: "yolo-auto",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#F59E0B"),
        icon: Some("auto_awesome"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://yolo-auto.com"),
        notice: Some(Notice { text: Some("Free API access is request-limited and intended for testing; no numeric daily quota is published and free access is not promised indefinitely."), api_key_url: Some("https://yolo-auto.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://yolo-auto.com/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "zai",
        name: "Z.AI",
        alias: "zai",
        category: Category::ApiKey,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#2563EB"),
        icon: Some("psychology"),
        auth_modes: &[AuthMode::ApiKey],
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://open.bigmodel.cn"),
        notice: Some(Notice { text: None, api_key_url: Some("https://open.bigmodel.cn"), signup_url: None }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "zenmux",
        name: "ZenMux",
        alias: "zenmux",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#7C3AED"),
        icon: Some("neurology"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://zenmux.ai"),
        notice: Some(Notice { text: Some("Free tier includes access to Gemini 3 Flash, DeepSeek V3.2, Grok 4.1 Fast, Mistral Large, and more. Get your API key at https://zenmux.ai."), api_key_url: Some("https://zenmux.ai"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://zenmux.ai/api/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "zerolimitai",
        name: "ZeroLimitAI",
        alias: "zerolimitai",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#475569"),
        icon: Some("router"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://www.zerolimitai.com"),
        notice: Some(Notice { text: Some("Temporary free trial is advertised, but official pages conflict between 3 and 7 days; a 100-calls/day claim is not treated as permanent."), api_key_url: Some("https://www.zerolimitai.com"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://www.zerolimitai.com/api/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
    ProviderMeta {
        id: "zylo-api",
        name: "Zylo API",
        alias: "zylo-api",
        category: Category::FreeTier,
        auth_type: Some(AuthType::ApiKey),
        color: Some("#2563EB"),
        icon: Some("hub"),
        auth_modes: &[AuthMode::ApiKey],
        passthrough_models: true,
        service_kinds: &[ServiceKind::Llm],
        website: Some("https://zyloai.net"),
        notice: Some(Notice { text: Some("Basic plan: 10 RPM, 7,200 requests/day and 200,000 tokens/day; limited to Basic text models."), api_key_url: Some("https://zyloai.net"), signup_url: None }),
        models_fetcher: Some(Fetcher { url: "https://api.zyloai.net/v1/models", kind: FetcherKind::Openai }),
        ..ProviderMeta::EMPTY
    },
];

// alias -> provider id
pub(super) static ALIASES: &[(&str, &str)] = &[
    ("1min", "oneminai"),
    ("agnescn", "agnes-cn"),
    ("aiml", "aimlapi"),
    ("ali-cn", "alibaba-cn"),
    ("arcee", "arcee-ai"),
    ("dai", "dit"),
    ("faik", "freeaiapikey"),
    ("fmd", "freemodel-dev"),
    ("friendli", "friendliai"),
    ("fta", "freetheai"),
    ("ggo", "getgoapi"),
    ("glb", "gitlawb"),
    ("glb-gmi", "gitlawb-gmi"),
    ("inet", "inference-net"),
    ("jev", "typesafe"),
    ("kmca", "kimi-coding-apikey"),
    ("lambda", "lambda-ai"),
    ("lc", "longcat"),
    ("ling", "ant-ling"),
    ("llmkiwi", "llm-kiwi"),
    ("mdl", "modal"),
    ("meta", "meta-llama"),
    ("mimotp", "xiaomi-mimo-token-plan"),
    ("ms", "modelscope"),
    ("nanogpt", "nano-gpt"),
    ("nlpc", "nlpcloud"),
    ("odg", "opendesign-go"),
    ("of", "openference"),
    ("ofa", "openference-api"),
    ("ollamacloud", "ollama-cloud"),
    ("pc", "perch"),
    ("pix", "pixrouter"),
    ("pn", "pioneer"),
    ("pol", "pollinations"),
    ("qct", "qwen-cloud-token-plan"),
    ("scw", "scaleway"),
    ("ska", "seekai"),
    ("tk", "token-kiosk"),
    ("ts", "typesafe"),
    ("ucd", "uc-direct"),
    ("ut", "utim"),
    ("v0", "v0-vercel"),
    ("veap", "volcengine-agent-plan"),
    ("vecp", "volcengine-coding-plan"),
    ("zm", "zenmux"),
    ("zylo", "zylo-api"),
];

// provider id -> published model prefix
pub(super) static REGISTRY_ALIASES: &[(&str, &str)] = &[
    ("opendesign-go", "odg"),
    ("perch", "pc"),
    ("typesafe", "ts"),
    ("utim", "ut"),
];

// provider id -> static model ids
pub(crate) static MODELS: &[(&str, &[&str])] = &[
    ("agentrouter", &["gpt-5.6-sol", "gpt-6-astra", "gpt-6.1-sol", "claude-opus-4-8", "claude-opus-5"]),
    ("agnes-cn", &["agnes-2.0-flash", "agnes-2.5-flash", "agnes-3.0-flash"]),
    ("ai21", &["jamba-large-1.7", "jamba-mini-2"]),
    ("aimlapi", &["gpt-4o", "claude-3-5-sonnet-20241022", "gemini-1.5-pro", "meta-llama/Meta-Llama-3.1-70B-Instruct-Turbo", "deepseek-chat", "mistral-large-latest"]),
    ("ainative", &["qwen3-235b-cerebras", "qwen3-32b", "qwen3-14b", "qwen3-8b", "llama-4-maverick", "llama3.1-8b-cerebras", "deepseek-r1", "nous-coder", "gemini-flash"]),
    ("aion", &["aion-labs/aion-3.0", "aion-labs/aion-3.0-mini", "aion-labs/aion-2.5", "aion-labs/aion-2.0", "aion-labs/aion-rp-llama-3.1-8b", "aion-labs/aion-3.5", "aion-labs/aion-3.5-mini"]),
    ("alibaba", &["qwen3.8-max", "qwen3.7-max", "qwen3.7-plus", "qwen3.6-plus", "qwen3.6-27b", "qwen3.6-35b-a3b", "qwen3.5-plus", "qwen3.5-122b-a10b", "qwen3.5-397b-a17b", "glm-5.2", "glm-5.2-fast-preview", "deepseek-v4-pro", "deepseek-v4-flash", "kimi-k2.7-code"]),
    ("alibaba-cn", &["qwen3.8-max", "qwen3.7-max", "qwen3.7-plus", "qwen3.6-plus", "qwen3.6-27b", "qwen3.6-35b-a3b", "qwen3.5-plus", "qwen3.5-122b-a10b", "qwen3.5-397b-a17b", "glm-5.2", "glm-5.2-fast-preview", "deepseek-v4-pro", "deepseek-v4-flash", "kimi-k2.7-code"]),
    ("ant-ling", &["Ling-2.6-1T", "Ring-2.6-1T", "Ling-2.6-flash"]),
    ("apinex", &["claude-fable-5.1", "claude-opus-5", "claude-opus-5.5", "claude-sonnet-5", "claude-sonnet-5.5", "deepseek-v4-flash", "deepseek-v4-pro", "deepseek-v4.1-flash", "free/claude-opus-4.6", "free/claude-sonnet-4.6", "free/deepseek-v4-flash-0731", "free/deepseek-v4-pro-0813", "free/deepseek-v4.1-flash", "free/glm-5.3-flash", "free/gemini-3.1-pro", "free/gemini-3.8-flash", "free/gpt-6-luna", "free/hy4", "free/kimi-k2.8", "free/kimi-k3", "free/mimo-v2.6-flash", "free/mimo-v2.6-pro", "free/minimax-m3", "free/minimax-m3.1", "free/muse-spark-1.3", "free/qwen-3.8-max", "glm-5.3", "glm-5.3-flash", "gpt-5.6-terra", "gpt-6-astra", "gpt-6-luna", "gpt-6.1-sol", "gemini-3.1-pro", "gemini-3.8-flash", "grok-4.7", "kimi-k3"]),
    ("baichuan", &["Baichuan4-Turbo", "Baichuan4-Air", "Baichuan4", "Baichuan3-Turbo", "Baichuan3-Turbo-128k"]),
    ("baseten", &["moonshotai/Kimi-K2.6", "deepseek-ai/DeepSeek-V4-Pro", "zai-org/GLM-5", "MiniMaxAI/MiniMax-M2.5", "nvidia/Nemotron-120B-A12B", "openai/gpt-oss-120b"]),
    ("bytez", &["meta-llama/Llama-3.3-70B-Instruct", "mistralai/Mistral-7B-Instruct-v0.3", "Qwen/Qwen2.5-72B-Instruct"]),
    ("cavoti", &["claude-fable-5", "claude-fable-5-1", "claude-haiku-4-5", "claude-haiku-4-5-20251001", "claude-opus-4-6", "claude-opus-4-6-thinking", "claude-opus-4-7", "claude-opus-4-7-thinking", "claude-opus-4-8", "claude-opus-4-8-thinking", "claude-opus-5", "claude-opus-5-thinking", "claude-sonnet-4-5", "claude-sonnet-4-6", "claude-sonnet-5", "claude-sonnet-5-thinking", "codex-auto-review", "deepseek-v4-1-flash", "deepseek-v4-flash", "deepseek-v4-flash-0731", "deepseek-v4-flash-vision-exp", "deepseek-v4-pro", "deepseek-v4-pro-0813", "deepseek-v4.1-flash", "deepseek-v4.1-flash-0910", "gemini-2.5-flash", "gemini-2.5-flash-lite", "gemini-2.5-pro", "gemini-3-flash", "gemini-3-flash-preview", "gemini-3-pro-image", "gemini-3-pro-preview", "gemini-3.1-flash-image", "gemini-3.1-flash-image-preview", "gemini-3.1-flash-lite", "gemini-3.1-flash-lite-preview", "gemini-3.1-pro", "gemini-3.1-pro-preview", "gemini-3.5-flash", "gemini-3.5-flash-lite", "gemini-3.6-flash", "gemini-3.7-flash", "gemini-3.8-flash", "glm-5.1", "glm-5.2", "glm-5.3", "glm-5.3-flash", "gpt-5.3-codex-spark", "gpt-5.4", "gpt-5.4-mini", "gpt-5.5", "gpt-5.6-luna", "gpt-5.6-sol", "gpt-5.6-terra", "gpt-6-astra", "gpt-image-2", "gpt-image-2-4k", "gpt-image-2.5", "gpt-image-2.5-flare", "gpt-image-2.5-sunburst", "grok-4.3", "grok-4.5", "grok-4.6", "grok-build-0.1", "grok-imagine-image", "grok-imagine-image-2.0", "grok-imagine-image-quality", "grok-imagine-video-1.5", "hy3", "hy4-preview", "kimi-k2.6", "kimi-k2.7-code", "kimi-k3", "mercury-2.5", "mimo-v2.5", "minimax-m3", "moonshotai/kimi-k3", "nana-banana-2", "nana-banana-pro", "ocg/deepseek-v4-flash", "ocg/deepseek-v4-pro", "qwen-3.8-flash", "qwen-3.8-max", "qwen/qwen3.8-max", "qwen3.8-flash", "qwen3.8-max", "claude-fable-5.1", "claude-opus-5-5", "claude-sonnet-5-5", "glm-5.3-flashx", "gpt-6-sol", "gpt-6.1-sol", "grok-4.7", "hy4", "mimo-v2.5-pro", "mimo-v2.6-flash", "mimo-v2.6-pro", "qwen3.8-max-0902"]),
    ("charm-hyper", &["hyper/auto"]),
    ("cloudcode-one", &["glm-4.7-flash", "glm-4.6v-flash"]),
    ("codestral", &["codestral-2508", "codestral-latest"]),
    ("coze", &["claude-3-7-sonnet-20250514"]),
    ("crof", &["deepseek-v4-pro", "deepseek-v4-flash", "deepseek-v4-flash-0731", "deepseek-v3.2", "kimi-k2.6", "kimi-k2.7-code", "kimi-k3", "kimi-k3-eco", "glm-5.1", "glm-5.2", "mimo-v2.5-pro", "gemma-4-31b-it", "qwen3.6-27b", "qwen3.5-397b-a17b", "qwen3.5-9b"]),
    ("crowllm", &["crow-uncensored:free", "crow-limitless:free", "crow-code-limitless:free", "agnes-2.5-flash:free", "agnes-3.0-flash:free", "qwen-3.5-397b-a17b:free", "qwen-3.6-27b:free", "qwen-3.6-plus:free", "qwen-3.8-27b:free", "qwen-3.8-max:free", "qwen3-8-omni-flash:free", "qwen3.8-27b-uncensored:free", "ernie-5.5-flash-preview:free", "laguna-s-2.1:free", "laguna-xs-2.1:free", "nvidia/laguna-xs-2.1:free", "deepseek-v4-flash-0731-thinking:free", "deepseek-v4-flash-0731:free", "deepseek-v4-flash-uncensored:free", "deepseek-v4-flash:free", "deepseek-v4.1-flash-uncensored:free", "deepseek-v4.1-flash:free", "gemini-2.0-flash:free", "gemini-2.5-pro:free", "gemini-3-flash:free", "gemini-3-pro:free", "gemini-3.1-pro:free", "gemini-3.5-flash:free", "gemini-3.7-flash:free", "gemini-3.8-flash:free", "gemma-4-31b-it:free", "muse-spark-1.1:free", "llama-3.3-70b-instruct:free", "llama-3.3-70b:free", "minimax-m2.5:free", "nvidia/minimax-m3.1-flash:free", "mistral-medium-3.5:free", "nvidia/mistral-large-4-1t-a52b:free", "runpod/kimi-k3", "nemotron-3-ultra-550b-a55b:free", "nemotron-3.5-super-vl:free", "nvidia/nemotron-3-ultra-550b-a55b:free", "nvidia/nemotron-3.5-bolt-e4b:free", "nvidia/nemotron-3.5-super-vl-120b-a12b:free", "beam-1.0:free", "crouton-alpha:free", "dots-3-note-preview:free", "flint-v1.0:free", "gpt-4.1-mini:free", "gpt-4o-mini:free", "gpt-4o:free", "gpt-5.6-sol:free", "jais-3-mova-36b-a4b:free", "k2-horizon-375b-a23b:free", "liquid/lfm-2.5-2.6b-thinking:free", "liquid/lfm-2.5-2.6b:free", "longcat-2.5:free", "MiniCPM-V-4.7-1B:free", "MiniCPM5-2B:free", "o3:free", "o4-mini:free", "openai/gpt-oss-20b:free", "openai/gpt-oss-safeguard-20b:free", "openbmb/MiniCPM-V-4.7-35B-A3B-thinking:free", "openbmb/MiniCPM-V-4.7-35B-A3B:free", "typhoon-v2.5-30b-a3b-instruct", "xing4.0-29b-a4b:free", "hy3:free", "hy4:free", "solar-mini4:free", "grok-4.7-fast:free", "grok-4.7:free", "mimo-v2.6-flash:free", "caw/glm-5.3-flash-thinking:free", "caw/glm-5.3-flash:free", "glm-4.6v-flash:free", "glm-4.7-flash:free", "glm-5.3-flash:free"]),
    ("databricks", &["databricks-gpt-5", "databricks-meta-llama-3-3-70b-instruct", "databricks-claude-sonnet-4", "databricks-gemini-2-5-pro"]),
    ("deepinfra", &["anthropic/claude-4-opus", "anthropic/claude-4-sonnet", "openai/gpt-oss-120b", "openai/gpt-oss-20b", "google/gemma-4-31B-it", "google/gemma-4-26B-A4B-it", "nvidia/NVIDIA-Nemotron-3-Super-120B-A12B", "nvidia/Nemotron-3-Nano-Omni-30B-A3B-Reasoning", "meta-llama/Llama-4-Maverick-17B-128E-Instruct-FP8", "meta-llama/Llama-4-Scout-17B-16E-Instruct", "meta-llama/Llama-3.3-70B-Instruct-Turbo", "NousResearch/Hermes-3-Llama-3.1-405B", "deepseek-ai/DeepSeek-V4-Pro", "deepseek-ai/DeepSeek-V4-Flash", "zai-org/GLM-5.1", "moonshotai/Kimi-K2.6", "MiniMaxAI/MiniMax-M2.5", "Qwen/Qwen3.6-35B-A3B", "Qwen/Qwen3.5-397B-A17B", "Qwen/Qwen3.5-122B-A10B", "XiaomiMiMo/MiMo-V2.5-Pro", "XiaomiMiMo/MiMo-V2.5"]),
    ("dgrid", &["dgridai/free"]),
    ("dit", &["gpt-5.4", "claude-sonnet-4-6"]),
    ("doubao", &["doubao-seed-2-0-pro-260215", "doubao-seed-2-0-lite-260215", "doubao-seed-2-0-mini-260215", "doubao-seed-2-0-code-preview-260215", "doubao-seed-1-8-251228", "doubao-seed-1-6-251015", "doubao-seed-1-6-flash-250828", "doubao-1-5-pro-32k-250115", "doubao-pro-32k"]),
    ("evomap", &["evomap-glm-5.2", "gpt-5.4", "evomap-gemini-3.1-pro-preview", "evomap-claude-opus-4-8", "evomap-claude-opus-4-7", "evomap-glm-5.1", "evomap-gpt-5.5", "evomap-kimi-k2.6"]),
    ("experientiallabs", &["aion-2.0", "aion-3.0", "aion-3.0-mini", "aion-rp-llama-3.1-8b", "claude-fable-5", "claude-fable-5.1", "claude-fable-latest", "claude-haiku-4.5", "claude-haiku-5.5", "claude-haiku-latest", "claude-opus-4.5", "claude-opus-4.6", "claude-opus-4.7", "claude-opus-4.8", "claude-opus-5", "claude-opus-5.5", "claude-opus-latest", "claude-sonnet-4", "claude-sonnet-4.5", "claude-sonnet-4.6", "claude-sonnet-5", "claude-sonnet-5.5", "claude-sonnet-latest", "clef", "clef-flash", "codestral-2508", "command-a", "command-r-08-2024", "command-r-plus-08-2024", "command-r7b-12-2024", "cydonia-24b-v4.1", "deepseek-r1", "deepseek-r1-0528", "deepseek-v3.2", "deepseek-v3.2-exp", "deepseek-v3.2-speciale", "deepseek-v4-flash", "deepseek-v4-flash-0731", "deepseek-v4-flash-latest", "deepseek-v4-pro", "deepseek-v4-pro-0813", "deepseek-v4.1-flash", "deepseek-v4.1-flash-1017", "deepseek-v4.1-flash-uncensored", "dolphin-mistral-24b-venice-edition", "ernie-4.5-vl-424b-a47b", "fugu-max", "fugu-ultra", "fugu-ultra-v2", "gemini-2.5-flash", "gemini-2.5-flash-lite", "gemini-2.5-pro", "gemini-2.5-pro-preview", "gemini-3-flash-preview", "gemini-3.1-flash-lite", "gemini-3.1-pro-preview", "gemini-3.1-pro-preview-customtools", "gemini-3.5-flash", "gemini-3.5-flash-lite", "gemini-3.6-flash", "gemini-3.7-flash", "gemini-3.8-flash", "gemini-4-argon", "gemini-flash-latest", "gemini-pro-latest", "gemma-2-27b-it", "gemma-3-12b-it", "gemma-3-27b-it", "gemma-3-4b-it", "gemma-4-26b-a4b-it", "gemma-4-31b-it", "glm-4.6v", "glm-4.7", "glm-4.7-flash", "glm-5", "glm-5-turbo", "glm-5.1", "glm-5.2", "glm-5.2-fast", "glm-5.3", "glm-5.3-flash", "glm-5.3-flash-uncensored", "glm-5v-turbo", "glm-latest", "gpt-3.5-turbo", "gpt-3.5-turbo-0613", "gpt-3.5-turbo-16k", "gpt-3.5-turbo-instruct", "gpt-4-turbo", "gpt-4.1", "gpt-4.1-mini", "gpt-4.1-nano", "gpt-4o", "gpt-4o-mini", "gpt-5", "gpt-5-mini", "gpt-5-nano", "gpt-5.1", "gpt-5.1-codex", "gpt-5.1-codex-max"]),
    ("factory", &["auto"]),
    ("freeaiapikey", &["openai/gpt-4o", "openai/gpt-5.4", "openai/gpt-5.5", "openai/gpt-5.6-sol", "anthropic/claude-opus-4.6", "anthropic/claude-opus-4.7", "anthropic/claude-opus-4.8", "anthropic/claude-opus-5", "anthropic/claude-sonnet-4.6", "anthropic/claude-sonnet-5"]),
    ("freemodel-dev", &["gpt-6-luna", "gpt-6-sol", "gpt-6-astra"]),
    ("freetheai", &["gpt-4o-mini", "llama-3.3-70b-instruct", "deepseek-chat"]),
    ("friendliai", &["meta-llama-3.1-70b-instruct", "meta-llama-3.1-8b-instruct"]),
    ("galadriel", &["galadriel-latest"]),
    ("gigachat", &["GigaChat-2-Max", "GigaChat-2-Pro", "GigaChat-2-Lite"]),
    ("gitlawb", &["mimo-v2.5-pro", "mimo-v2.5", "mimo-v2-pro", "mimo-v2-omni", "mimo-v2-flash"]),
    ("gitlawb-gmi", &["XiaomiMiMo/MiMo-V2.5-Pro", "XiaomiMiMo/MiMo-V2.5", "openai/gpt-5.5", "openai/gpt-5.4-pro", "openai/gpt-5.4", "openai/gpt-5.4-mini", "openai/gpt-5.4-nano", "openai/gpt-5.3-codex", "openai/gpt-5.2-codex", "openai/gpt-5.2", "openai/gpt-5.1", "openai/gpt-5", "openai/gpt-4o", "openai/gpt-4o-mini", "anthropic/claude-opus-4.7", "anthropic/claude-opus-4.6", "anthropic/claude-opus-4.5", "anthropic/claude-opus-4.1", "anthropic/claude-sonnet-4.6", "anthropic/claude-sonnet-4.5", "anthropic/claude-sonnet-4", "anthropic/claude-haiku-4.5", "deepseek-ai/DeepSeek-V4-Pro", "deepseek-ai/DeepSeek-V4-Flash", "deepseek-ai/DeepSeek-R1-0528", "deepseek-ai/DeepSeek-V3.2", "google/gemini-3.1-pro-preview", "google/gemini-3.1-flash-lite-preview", "google/gemini-3-flash-preview", "zai-org/GLM-5.1-FP8", "zai-org/GLM-5-FP8", "moonshotai/Kimi-K2.6", "moonshotai/Kimi-K2.5", "MiniMaxAI/MiniMax-M2.7", "MiniMaxAI/MiniMax-M2.5", "Qwen/Qwen3.6-Max-Preview", "Qwen/Qwen3.6-Plus", "Qwen/Qwen3.5-397B-A17B", "Qwen/Qwen3-Coder-480B-A35B-Instruct-FP8", "nvidia/NVIDIA-Nemotron-3-Nano-Omni"]),
    ("heroku", &["claude-opus-4-7", "claude-4-6-sonnet", "claude-4-5-haiku", "glm-4-7", "kimi-k2-5", "minimax-m2-1", "deepseek-v3-2", "qwen3-coder-480b", "qwen3-235b", "gpt-oss-120b", "nova-pro", "nova-2-lite"]),
    ("iflytek", &["4.0Ultra", "generalv3.5", "max-32k", "generalv3", "pro-128k", "lite"]),
    ("inceptionlabs", &["mercury-2", "mercury-2.5", "mercury-decide", "mercury-3"]),
    ("inference-net", &["meta-llama/Llama-3.3-70B-Instruct", "deepseek-ai/DeepSeek-R1", "Qwen/Qwen2.5-72B-Instruct"]),
    ("infron", &["inclusionai/ling-2.6-1t", "interfaze/interfaze-beta", "google/gemini-3.1-flash-lite", "qwen/qwen3.5-27b-earica-derestricted-lite", "qwen/qwen3.5-27b-earica-derestricted", "qwen/qwen3.5-27b-rprmax-v1", "qwen/qwen3.5-27b-queen-derestricted-lite", "qwen/qwen3.5-27b-queen-derestricted", "qwen/qwen3.5-27b-nanovel-v2-derestricted-lite", "qwen/qwen3.5-27b-nanovel-v2-derestricted", "qwen/qwen3.5-27b-marvin-v2-derestricted-lite", "qwen/qwen3.5-27b-marvin-v2-derestricted", "qwen/qwen3.5-27b-marvin-dpo-v2-derestricted-lite", "qwen/qwen3.5-27b-marvin-dpo-v2-derestricted", "qwen/qwen3.5-27b-infracelestial", "qwen/qwen3.5-27b-anko", "qwen/qwen3.5-27b-bluestar-v3-derestricted-lite", "qwen/qwen3.5-27b-bluestar-v3-derestricted", "rednote-hilab/dots.ocr", "x-ai/grok-4.3", "miromind/mirothinker-1-7-deepresearch-mini", "miromind/mirothinker-1-7-deepresearch", "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning", "qwen/qwen3.6-flash", "openai/gpt-5.5-pro", "openai/gpt-5.5", "deepseek/deepseek-v4-pro", "deepseek/deepseek-v4-flash", "qwen/qwen3.6-27b", "xiaomi/mimo-v2.5", "xiaomi/mimo-v2.5-pro", "inclusionai/ling-2.6-flash", "moonshotai/kimi-k2.6", "qwen/qwen3.6-max-preview", "qwen/qwen3.6-35b-a3b", "anthropic/claude-opus-4.7", "z-ai/glm-5.1", "google/gemma-4-26b-a4b", "google/gemma-4-31b-it", "holo/holo3-35b-a3b", "qwen/qwen3.6-plus", "x-ai/grok-4.2-non-reasoning", "x-ai/grok-4.2-reasoning", "arcee-ai/trinity-large-thinking", "z-ai/glm-5v-turbo", "kwaipilot/kat-coder-pro-v2", "bytedance/seed-2.0-pro", "minimax/minimax-m2.7", "openai/gpt-5.4-nano", "openai/gpt-5.4-mini", "mistral/mistral-small-2603", "openai/gpt-oss-safeguard-20b", "z-ai/glm-5-turbo", "qwen/qwen3.5-9b", "bytedance/seed-2.0-lite", "openai/gpt-5.4", "google/gemini-3.1-flash-lite-preview", "qwen/tongyi-deepresearch-30b-a3b", "qwen/qwen3-vl-235b-a22b-instruct", "qwen/qwen3-vl-235b-a22b-thinking", "inception/mercury-2", "qwen/qwen3.5-397b-a17b", "qwen/qwen3.5-122b-a10b", "qwen/qwen3.5-35b-a3b", "qwen/qwen3.5-27b", "qwen/qwen3.5-flash", "openai/gpt-5.3-codex", "bytedance/seed-2.0-mini", "qwen/qwen3.5-plus", "google/gemini-3.1-pro-preview", "google/gemini-3-flash-preview", "anthropic/claude-opus-4.5", "anthropic/claude-opus-4.6", "openai/gpt-4o-mini-tts/text-to-audio", "openai/gpt-4o-mini-transcribe/audio-to-text", "openai/gpt-4o-transcribe/audio-to-text", "openai/gpt-4o-mini", "openai/gpt-4o", "openai/gpt-4.1-mini", "openai/gpt-4.1", "openai/gpt-4", "openai/gpt-35-turbo", "openai/gpt-5.2", "openai/gpt-5.2-chat", "openai/gpt-4.1-nano", "openai/gpt-5-nano", "openai/gpt-5-mini", "openai/gpt-oss-20b", "openai/gpt-oss-120b", "openai/gpt-5.1-codex-mini", "openai/gpt-5", "openai/gpt-5-codex", "openai/gpt-5.1", "openai/gpt-5.1-codex", "openai/gpt-5.1-chat", "openai/gpt-5-pro", "tavily/tavily-search", "tavily/tavily-extract", "google/veo3.1/text-to-video", "wan/wan2.7/text-to-video"]),
    ("internlm", &["intern-s1-pro", "intern-s1", "intern-s1-mini", "internvl3.5-latest", "intern-latest"]),
    ("kimi-coding-apikey", &["k3", "kimi-for-coding", "kimi-for-coding-highspeed"]),
    ("lambda-ai", &["deepseek-r1-671b", "llama3.3-70b-instruct-fp8", "qwen25-coder-32b-instruct"]),
    ("liquid", &["liquid-lfm-40b"]),
    ("llamagate", &["qwen2.5-coder-7b", "deepseek-coder-6.7b", "qwen3-vl-8b"]),
    ("llm-kiwi", &["auto", "hrLLM"]),
    ("longcat", &["LongCat-2.0"]),
    ("maritalk", &["sabia-4", "sabia-4-thinking", "sabiazinho-4"]),
    ("meta-llama", &["Llama-4-Maverick-17B-128E-Instruct-FP8", "Llama-4-Scout-17B-16E-Instruct-FP8", "Llama-3.3-70B-Instruct", "Llama-3.3-8B-Instruct"]),
    ("mixlayer", &["qwen/qwen3.5-4b-free"]),
    ("modal", &["google/gemini-2.0-flash"]),
    ("nano-gpt", &["chatgpt-4o-latest", "claude-3.5-sonnet", "gpt-4o-mini", "fireworks/ember-1", "prism-ml/ternary-bonsai-2-27b", "unbiased/pareto-26.10-preview", "unbiased/pareto", "google/gemma4-31b-splituntied", "llmtech/decider-0.8b-fp8", "llmtech/decider-2b-fp8", "llmtech/decider-4b-nvfp4", "perplexity/pplx-decider-v1.1-27b", "cloudflare/clef", "cloudflare/clef-flash", "liquid/d1", "typesafe/jev-1.13", "typesafe/jev-latest", "inference-net/schematron-v2-small", "inference-net/schematron-v2-turbo", "mistralai/mistral-small-24b-instruct-2501", "lightonai/LightOnOCR-2-1B", "meta/muse-spark-1.3", "meta/muse-spark-1.3-contributor", "inception/mercury-2.5-preview", "ibm-granite/granite-4.2-8b", "tencent/hy4-preview", "z-ai/glm-5.3-flash", "qwen/qwen3.8-max-prime", "google/diffusiongemma", "qwen/qwen3.8-27b-cybersecurity", "google/gemma-4-26b-a4b-it-cybersecurity", "z-ai/glm-5.3-flash-cybersecurity", "z-ai/glm-5.3-flash-apex", "z-ai/glm-5.3-flash-apex-abliterated", "nvidia/nemotron-3.5-content-safety", "TheDrummer/Artemis-v1.1", "z-ai/glm-5.3-flash-uncensored", "z-ai/glm-5.3-uncensored", "qwen/qwen3.8-27b-uncensored", "qwen/qwen3.8-27b-queen", "qwen/qwen3.8-27b-hemmingway", "qwen/qwen3.8-27b-antislop", "qwen/qwen3.8-27b-darkidol", "qwen/qwen3.8-27b-fimi", "qwen/qwen3.8-27b-kimiko", "qwen/qwen3.8-27b-kiwen", "qwen/qwen3.8-27b-novelist", "qwen/qwen3.8-27b-swift", "qwen/qwen3.8-27b-synthia", "gemma-4-12b-it-semancer", "gemma-4-12b-it-station-keeper", "qwen/qwen3.8-27b-fable", "qwen/qwen3.8-27b-uncensored:thinking", "qwen/qwen3.8-27b-obliterated", "qwen/qwen3.8-27b-obliterated:thinking", "Gemma-4-31B-MeroMero-v2", "Gemma-4-31B-MeroMero-v2:thinking", "Gemma-4-26B-A4B-MeroMero", "Gemma-4-26B-A4B-MeroMero:thinking", "gemma-4-26b-a4b-it-musica", "gemma-4-26b-a4b-it-shadowsiren", "gemma-4-26b-a4b-it-chimerax", "gemma-4-26b-a4b-it-chimeraxheretic", "gemma-4-26b-a4b-it-luminous", "gemma-4-26b-a4b-it-darksoul", "gemma-4-26b-a4b-it-moonlight", "gemma-4-26b-a4b-it-opusdistill", "gemma-4-31b-it-fabled", "gemma-4-31b-it-darkidol", "gemma-4-31b-it-garnet", "gemma-4-31b-it-novelist", "gemma-4-31b-it-isometry", "gemma-4-31b-it-gembrain", "gemma-4-31b-it-gemsicle", "gemma-4-31b-it-scarlet", "ornith-ai/ornith-1.5-35b-a3b", "ornith-ai/ornith-1.5-35b-a3b:thinking", "qwen/qwen3.8-27b", "qwen/qwen3.8-27b:thinking", "gemma-4-12b-it", "celeris-1", "heabsy/cyberheabsy", "xiaomi/mimo-v2.6-flash-uncensored", "xiaomi/mimo-v2.6-flash-uncensored:thinking", "xiaomi/mimo-v2.6-flash-abliterated", "pokee-isaac", "abliteration-ai/abliterated-model", "abliteration-ai/abliterated-model-large", "abliteration-ai/abliterated-model-large-v2", "poolside/laguna-s-2.1", "poolside/laguna-s-2.1:thinking", "nvidia/nemotron-3.5-lightning", "nvidia/nemotron-3.5-lightning:thinking", "nvidia/nemotron-3-ultra-550b-a55b", "nvidia/nemotron-3-ultra-550b-a55b:thinking", "TEE/qwen3.8-27b", "TEE/qwen3.6-27b", "liquid/lfm-2.5-2.6b", "meta/muse-glimmer-30b", "meta/muse-spark-1.2-contributor"]),
    ("nara", &["agnes-2.0-flash", "agnes-2.5-flash", "laguna-s-2.1", "minimax-m3-free", "mistral-large", "mistral-medium-3-5", "qwen3.8-27b", "stepfun-3.7-flash", "claude-sonnet-4.5", "claude-fable-5", "claude-opus-4.7", "claude-opus-4.8", "claude-sonnet-4.6", "claude-sonnet-5", "glm-5.1", "glm-5.2", "gpt-5.4", "gpt-5.5", "kimi-k2.6", "kimi-k2.7-code", "mimo-v2.5", "mimo-v2.5-hermes", "mimo-v2.5-pro-hermes", "mimo-v2.5-pro-ultraspeed", "minimax-m3", "claude-haiku-4.5", "deepseek-v4-flash", "deepseek-v4-pro", "qwen3.7-max", "mimo-v2.5-pro", "agnes-video-v2.0", "claude-fable-5.1", "claude-opus-4.7-promo", "claude-opus-5", "claude-opus-5-promo", "deepseek-v4-flash-alibaba", "deepseek-v4-flash-vision-exp", "deepseek-v4-pro-alibaba", "deepseek-v4.1-flash", "deepseek-v4.1-flash-free", "gemini-3.8-flash-high", "glm-5.3", "glm-5.3-flash", "glm-5.3-free", "gpt-5.6-luna", "gpt-5.6-sol", "gpt-5.6-terra", "gpt-6-astra", "grok-4.6", "kimi-k3", "ling-3.0-flash-fin-free", "muse-spark-1.2", "muse-spark-1.2-contributor", "muse-spark-1.3", "muse-spark-1.3-contributor", "muse-spark-1.3-contributor-free", "nemotron-3.5-lightning-free", "qwen3.7-flash", "qwen3.8-2.4t", "qwen3.8-flash", "qwen3.8-flash-free", "qwen3.8-max", "qwen3.8-max-alibaba", "tencent-hy4-preview", "agnes-3-flash", "claude-opus-5.5", "claude-sonnet-5.5", "exo-stealh", "gemini-3.1-pro-high", "gpt-6-luna", "gpt-6-sol", "gpt-6.1-sol", "jev", "ling-3.0-flash-sante-free", "mimo-v2.6-flash", "mimo-v2.6-flash-free", "mimo-v2.6-pro", "nemotron-3-super-free", "nemotron-3-ultra-free", "step-5-preview", "claude-haiku-5.5", "jev-1.14.0", "minimax-m3.1-flash", "minimax-m3.1-flash:free", "deepseek-v4.1-flash-fast", "muse-wonder-1.0"]),
    ("navy", &["llama-3.3-70b-instruct", "gemma-4-31b-it", "deepseek-v4-flash", "deepseek-chat", "mistral-small-latest", "llama-4-scout", "schizogpt", "gpt-6-astra", "gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna", "gpt-5.5", "gpt-5.4", "claude-opus-5", "claude-opus-4.8", "claude-opus-4.7", "claude-opus-4.6", "claude-opus-4.5", "claude-sonnet-5", "claude-sonnet-4.6", "claude-sonnet-4.5", "claude-haiku-4.5", "gemini-3.8-flash", "gemini-3.8-flash-thinking", "gemini-3.7-flash", "gemini-3.7-flash-thinking", "gemini-3.6-flash", "gemini-3.6-flash-thinking", "gemini-3.5-flash", "gemini-3.5-flash-thinking", "gemini-3.5-flash-lite", "gemini-3.5-flash-lite-thinking", "gemini-3.1-pro-preview", "gemini-3.1-flash-lite", "gemini-3.1-flash-lite-thinking", "gemini-3.1-flash-image", "gemini-3.1-flash-lite-image", "gemini-3-pro-image", "gemini-3-flash-preview", "gemini-3-flash-preview-thinking", "gemini-2.5-pro", "gemini-2.5-flash", "gemini-2.5-flash-thinking", "gemini-2.5-flash-lite", "gemini-2.5-flash-image", "gemma-4-26b-a4b-it", "llama-3.1-8b-ludicrous", "deepseek-v4-flash-0731", "deepseek-v4-pro-0813", "deepseek-v4-pro", "deepseek-reasoner", "deepseek-v3.2", "grok-4.6", "grok-4.5", "grok-4.3", "grok-4.20-reasoning", "grok-4.20-non-reasoning", "grok-4.1-fast-reasoning", "grok-4.1-fast-non-reasoning", "grok-code-fast-1", "grok-4", "grok-4-fast-reasoning", "grok-4-fast-non-reasoning", "codestral-2508", "codestral-latest", "mistral-small-2603", "mistral-medium-3-5", "mistral-medium-2508", "mistral-medium-latest", "mistral-large-2512", "mistral-large-latest", "sonar", "sonar-pro", "sonar-reasoning-pro", "sonar-deep-research", "command-a-plus", "command-a", "command-a-vision", "command-a-reasoning", "command-r-7b", "command-r", "command-r-plus", "c4ai-aya-expanse-32b", "c4ai-aya-vision-32b", "gpt-oss-20b", "gpt-oss-120b", "kimi-k3", "kimi-k2.7-code", "kimi-k2.6", "mimo-v2.5", "mimo-v2.5-pro", "minimax-m3", "minimax-m2.7", "glm-5.3", "glm-5.3-flash", "glm-5.2", "glm-5.1", "qwen3.8-27b", "qwen3.6-27b", "qwen3.5-397b-a17b"]),
    ("nlpcloud", &["chatdolphin", "dolphin", "finetuned-llama-3-70b", "llama-3-1-405b", "llama-3-8b-instruct"]),
    ("novita", &["deepseek/deepseek-v4-pro", "deepseek/deepseek-v4-flash", "deepseek/deepseek-v3.2", "moonshotai/kimi-k3", "moonshotai/kimi-k2.7-code", "moonshotai/kimi-k2.6", "zai-org/glm-5.2", "zai-org/glm-5.1", "zai-org/glm-4.7", "minimax/minimax-m3", "minimax/minimax-m2.7", "qwen/qwen3.7-max", "qwen/qwen3.6-plus", "qwen/qwen3.5-397b-a17b", "qwen/qwen3-coder-480b-a35b-instruct", "xiaomimimo/mimo-v2.5-pro", "openai/gpt-oss-120b", "google/gemma-4-31b-it", "meta-llama/llama-3.1-8b-instruct"]),
    ("nscale", &["moonshotai/Kimi-K2.5", "Qwen/Qwen3-235B-A22B-Instruct-2507", "openai/gpt-oss-120b", "openai/gpt-oss-20b", "meta-llama/Llama-4-Scout-17B-16E-Instruct", "meta-llama/Llama-3.3-70B-Instruct"]),
    ("numes", &["z-ai/glm-5.3-flash:free", "z-ai/glm-5.3:free", "deepseek/deepseek-v4.1-flash-1017:free", "moonshotai/kimi-k3.1-pro:free", "dealignai/glm-5.3-flash-uncensored-fp8:free", "dealignai/glm-5.3-uncensored-fp8:free", "deepseek/deepseek-v4.1-flash-1017-uncensored:free", "uniboshi/kimi-k3-abliterated-v1:free", "amazon/nova-2-lite-v1", "amazon/nova-lite-v1", "amazon/nova-micro-v1", "amazon/nova-premier-v1", "amazon/nova-pro-v1", "anthropic/claude-fable-5", "anthropic/claude-fable-5.1", "anthropic/claude-fable-5.2", "anthropic/claude-haiku-4.5", "anthropic/claude-haiku-5.5", "anthropic/claude-opus-4.1", "anthropic/claude-opus-4.5", "anthropic/claude-opus-4.6", "anthropic/claude-opus-4.7", "anthropic/claude-opus-4.8", "anthropic/claude-opus-5", "anthropic/claude-opus-5.5", "anthropic/claude-sonnet-4.5", "anthropic/claude-sonnet-4.6", "anthropic/claude-sonnet-5", "anthropic/claude-sonnet-5.5", "baichuan/baichuan-m2-32b", "baidu/ernie-5.5-flash-preview", "baidu/ernie-light-dt-1.0-intl", "bytedance-seed/seed-2-1-turbo", "bytedance-seed/seed-2.0-lite", "bytedance/seed-1.8", "bytedance/seed-2.0-code", "bytedance/seed-2.0-mini", "bytedance/seed-2.0-pro", "bytedance/ui-tars-1.5-7b", "cohere/command-a", "cohere/command-a-plus", "cohere/command-r-08-2024", "cohere/command-r-plus-08-2024", "cohere/command-r7b-12-2024", "cohere/north-mini-code", "dealignai/deepseek-v4.1-flash-1017-uncensored", "deepseek/deepseek-chat", "deepseek/deepseek-chat-v3-0324", "deepseek/deepseek-chat-v3.1", "deepseek/deepseek-ocr-2", "deepseek/deepseek-r1-0528", "deepseek/deepseek-r1-0528-qwen3-8b", "deepseek/deepseek-r1-turbo", "deepseek/deepseek-v3.1-terminus", "deepseek/deepseek-v3.2", "deepseek/deepseek-v3.2-exp", "deepseek/deepseek-v4-flash", "deepseek/deepseek-v4-flash-0731", "deepseek/deepseek-v4-flash-vision-exp", "deepseek/deepseek-v4-pro", "deepseek/deepseek-v4-pro-0813", "deepseek/deepseek-v4.1-flash", "deepseek/deepseek-v4.1-flash-1017", "deepseek/deepseek-v4.1-flash-1017-ultrafast", "deepseek/deepseek-v4.1-flash:e2ee", "google/gemini-2.5-flash", "google/gemini-2.5-flash-lite", "google/gemini-2.5-pro", "google/gemini-2.5-pro-preview", "google/gemini-3-flash-preview", "google/gemini-3.1-flash-lite", "google/gemini-3.1-flash-lite-preview", "google/gemini-3.1-pro", "google/gemini-3.1-pro-preview", "google/gemini-3.1-pro-preview-customtools", "google/gemini-3.5-flash", "google/gemini-3.5-flash-lite", "google/gemini-3.6-flash", "google/gemini-3.7-flash", "google/gemini-3.8-flash", "google/gemini-4-argon", "google/gemini-4-carbon", "google/gemini-4-hydrogen", "google/gemma-2-27b-it", "google/gemma-3-12b-it", "google/gemma-3-27b-it", "google/gemma-3-4b-it", "google/gemma-4-26b-a4b-it", "google/gemma-4-31b-it", "google/gemma-4-31b-it-turbo", "google/gemma-4-31b-it-ultra", "google/gemma-4-31b-it:e2ee", "gryphe/mythomax-l2-13b", "ibm-granite/granite-4.2-8b", "inclusionai/ling-3.0-flash", "inclusionai/ling-3.0-flash-fin", "inclusionai/ling-3.0-flash-sante", "inclusionai/ling-3.0-flash-vl", "inclusionai/ling-3.0-tiny", "inclusionai/ling-3.1-flash", "inclusionai/ling-3.2-flash", "liquid/lfm-2.5-24b-a2b", "liquid/lfm-3-1.7b", "meituan/longcat-2.0", "meta-llama/llama-3.1-70b-instruct", "meta-llama/llama-3.1-8b-instruct", "meta-llama/llama-3.2-1b-instruct", "meta-llama/llama-3.2-3b-instruct", "meta-llama/llama-3.3-70b-instruct", "meta-llama/llama-4-scout", "meta-llama/llama-guard-4-12b", "meta-llama/meta-llama-3.1-8b-instruct-turbo", "meta/muse-ember", "meta/muse-glimmer-30b", "meta/muse-spark-1.1", "meta/muse-spark-1.2", "meta/muse-spark-1.2-contributor", "meta/muse-spark-1.3", "meta/muse-spark-1.3-contributor", "meta/muse-spark-open", "meta/muse-wonder", "microsoft/phi-4", "microsoft/wizardlm-2-8x22b", "mindai/macaron-v1-tall", "mindai/macaron-v1-venti", "minimax/minimax-m2.5", "minimax/minimax-m2.7", "minimax/minimax-m3", "minimax/minimax-m3.1-flash", "mistralai/codestral-2508", "mistralai/devstral-2512", "mistralai/ministral-14b-2512", "mistralai/ministral-3b-2512", "mistralai/ministral-8b-2512", "mistralai/mistral-large", "mistralai/mistral-large-2407", "mistralai/mistral-large-2512", "mistralai/mistral-large-4-0", "mistralai/mistral-medium-3", "mistralai/mistral-medium-3-5", "mistralai/mistral-medium-3.1", "mistralai/mistral-nemo", "mistralai/mistral-saba", "mistralai/mistral-small-24b-instruct-2501", "mistralai/mistral-small-2603", "mistralai/mistral-small-3.1-24b-instruct", "mistralai/mistral-small-3.2-24b-instruct", "mistralai/mixtral-8x22b-instruct", "mistralai/voxtral-small-24b-2507", "moonshotai/kimi-k2", "moonshotai/kimi-k2-0905", "moonshotai/kimi-k2-instruct", "moonshotai/kimi-k2-thinking", "moonshotai/kimi-k2.5", "moonshotai/kimi-k2.6", "moonshotai/kimi-k2.7-code", "moonshotai/kimi-k3", "moonshotai/kimi-k3.1-pro", "moonshotai/kimi-k3.1-pro-highspeed", "moonshotai/kimi-k3.1-pro:e2ee", "nex-agi/nex-n2.5-mini", "nex-agi/nex-n2.5-pro", "nex-agi/nex-n2.6", "nousresearch/hermes-2-pro-llama-3-8b", "nousresearch/hermes-4-405b", "nvidia/nemotron-3-nano-30b-a3b", "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning", "nvidia/nemotron-3-super-120b-a12b", "nvidia/nemotron-3-ultra-550b-a55b", "nvidia/nemotron-3.5-content-safety", "nvidia/nemotron-3.5-lightning", "nvidia/nemotron-3.5-super-vl", "openai/gpt-3.5-turbo-0613", "openai/gpt-3.5-turbo-16k", "openai/gpt-4", "openai/gpt-4.1", "openai/gpt-4.1-mini", "openai/gpt-4.1-nano", "openai/gpt-4o", "openai/gpt-4o-2024-05-13", "openai/gpt-4o-2024-08-06", "openai/gpt-4o-2024-11-20", "openai/gpt-4o-mini", "openai/gpt-4o-mini-2024-07-18", "openai/gpt-5", "openai/gpt-5-image", "openai/gpt-5-image-mini", "openai/gpt-5-mini", "openai/gpt-5-nano", "openai/gpt-5-pro", "openai/gpt-5.1", "openai/gpt-5.1-codex", "openai/gpt-5.1-codex-max", "openai/gpt-5.1-codex-mini", "openai/gpt-5.2", "openai/gpt-5.2-chat", "openai/gpt-5.2-codex", "openai/gpt-5.2-pro", "openai/gpt-5.3-codex", "openai/gpt-5.4", "openai/gpt-5.4-image-2", "openai/gpt-5.4-mini", "openai/gpt-5.4-nano", "openai/gpt-5.4-pro", "openai/gpt-5.5", "openai/gpt-5.5-pro", "openai/gpt-5.6-luna", "openai/gpt-5.6-luna-pro", "openai/gpt-5.6-sol", "openai/gpt-5.6-sol-pro", "openai/gpt-5.6-terra", "openai/gpt-5.6-terra-pro", "openai/gpt-6-astra", "openai/gpt-6-astra-pro", "openai/gpt-6-luna", "openai/gpt-6-luna-pro", "openai/gpt-6-sol", "openai/gpt-6-sol-pro", "openai/gpt-6.1-sol", "openai/gpt-6.1-sol-pro", "openai/gpt-6.1-terra", "openai/gpt-6.1-terra-pro", "openai/gpt-6.2-astra", "openai/gpt-6.2-astra-pro", "openai/gpt-6.2-sol", "openai/gpt-6.2-sol-pro", "openai/gpt-audio", "openai/gpt-audio-mini", "openai/gpt-chat-latest", "openai/gpt-oss-120b", "openai/gpt-oss-120b:e2ee", "openai/gpt-oss-20b", "openai/gpt-oss-safeguard-20b", "openai/o3", "openai/o3-pro", "paddlepaddle/paddleocr-vl", "perplexity/sonar", "perplexity/sonar-deep-research", "perplexity/sonar-pro", "perplexity/sonar-pro-search", "perplexity/sonar-reasoning-pro", "qwen/qwen-2.5-72b-instruct", "qwen/qwen-2.5-coder-32b-instruct", "qwen/qwen-mt-plus", "qwen/qwen-plus", "qwen/qwen2.5-vl-72b-instruct", "qwen/qwen3-14b", "qwen/qwen3-235b-a22b-2507", "qwen/qwen3-235b-a22b-thinking-2507", "qwen/qwen3-30b-a3b", "qwen/qwen3-30b-a3b-instruct-2507", "qwen/qwen3-32b", "qwen/qwen3-coder", "qwen/qwen3-coder-30b-a3b-instruct", "qwen/qwen3-coder-flash", "qwen/qwen3-coder-next", "qwen/qwen3-next-80b-a3b-instruct", "qwen/qwen3-omni-30b-a3b-thinking", "qwen/qwen3-vl-235b-a22b-instruct", "qwen/qwen3-vl-30b-a3b-instruct", "qwen/qwen3-vl-8b-instruct", "qwen/qwen3.5-122b-a10b", "qwen/qwen3.5-27b", "qwen/qwen3.5-35b-a3b", "qwen/qwen3.5-397b-a17b", "qwen/qwen3.5-9b", "qwen/qwen3.5-flash-02-23", "qwen/qwen3.5-plus-02-15", "qwen/qwen3.5-plus-20260420", "qwen/qwen3.6-27b", "qwen/qwen3.6-35b-a3b", "qwen/qwen3.6-flash", "qwen/qwen3.6-plus", "qwen/qwen3.7-flash", "qwen/qwen3.7-max", "qwen/qwen3.7-plus", "qwen/qwen3.8-2.4t-a95b", "qwen/qwen3.8-27b", "qwen/qwen3.8-flash", "qwen/qwen3.8-max", "qwen/qwen3.8-max-0902", "qwen/qwen3.8-max-prime", "qwen/qwen3.8-omni-flash", "qwen/qwen4-max", "sakana/fugu-max", "sakana/fugu-ultra", "sakana/fugu-ultra-v2", "sakana/sakana-namazu", "sao10k/l3-70b-euryale-v2.1", "sao10k/l3-lunaris-8b", "sao10k/l3.1-euryale-70b", "stepfun/step-3.7-flash", "stepfun/step-5-preview", "tencent/hy-mt2-1.8b", "tencent/hy-mt2-30b-a3b", "tencent/hy-mt2-7b", "tencent/hy3", "tencent/hy3-preview", "tencent/hy4", "tencent/hy4-flash", "tencent/hy4-preview", "thinkingmachines/inkling", "thinkingmachines/inkling-2-small", "thinkingmachines/inkling-small", "upstage/solar-mini4", "upstage/solar-pro4", "writer/palmyra-x5", "x-ai/grok-4.20", "x-ai/grok-4.20-multi-agent", "x-ai/grok-4.3", "x-ai/grok-4.5", "x-ai/grok-4.6", "x-ai/grok-4.7", "x-ai/grok-build-0.1", "xiaomi/mimo-v2.5", "xiaomi/mimo-v2.5-pro", "xiaomi/mimo-v2.6-flash", "xiaomi/mimo-v2.6-pro", "xiaomi/mimo-v2.6-pro-ultraspeed", "z-ai/glm-4.5", "z-ai/glm-4.5-air", "z-ai/glm-4.5v", "z-ai/glm-4.6", "z-ai/glm-4.6v", "z-ai/glm-4.7", "z-ai/glm-4.7-flash", "z-ai/glm-5", "z-ai/glm-5-turbo", "z-ai/glm-5.1", "z-ai/glm-5.2", "z-ai/glm-5.3-flash", "z-ai/glm-5.3-flash:e2ee", "z-ai/glm-5.3-flashx", "z-ai/glm-5.3-flashx-legal", "z-ai/glm-5.3-prime", "z-ai/glm-5.3:e2ee", "z-ai/glm-5v-turbo", "zai-org/autoglm-phone-9b-multilingual"]),
    ("ollama-cloud", &["gpt-oss:20b", "gpt-oss:120b", "deepseek-v4-pro", "deepseek-v4-flash", "kimi-k2.6", "glm-5.1", "glm-5.2", "minimax-m3", "minimax-m2.7", "gemma4:31b", "nemotron-3-super", "qwen3.5:397b"]),
    ("oneminai", &["gpt-4o-mini"]),
    ("opendesign-go", &["deepseek-v4.1-flash", "deepseek-v4-pro", "deepseek-v4-flash", "deepseek-v4-flash-vision-exp", "glm-5.3-flashx", "glm-5.3-flash", "glm-5.2", "kimi-k3", "kimi-k2.7-code", "mimo-v2.6-flash", "mimo-v2.6-pro", "qwen3.7-max", "hy4-preview", "gpt-6.1-sol", "gpt-6-sol", "gpt-6-astra", "gpt-6-luna", "gpt-5.6-terra", "gpt-5.6-sol", "gpt-5.6-luna", "claude-opus-5.5", "claude-opus-5", "claude-opus-4.8", "claude-sonnet-5.5", "claude-sonnet-5", "claude-haiku-5.5", "claude-fable-5.1", "claude-fable-5", "gemini-3.8-flash", "gemini-3.7-flash", "grok-4.7", "grok-4.6", "grok-4.5"]),
    ("openference", &["GLM-5.2", "Qwen3.8 27b", "Llama 3.2 3B"]),
    ("openference-api", &["GLM-5.2", "Qwen3.8 27b", "Llama 3.2 3B"]),
    ("openvecta", &["glm-4.7-flash", "claude-sonnet-4.6", "deepseek-v4-flash", "gpt-oss-120b", "gemma-4-31b", "kimi-k2.6", "llama-3.3-70b-instruct", "llama-4-maverick", "nemotron-3-super-120b"]),
    ("perch", &["deepseek-flash-starter", "ernie-5.5-flash-starter", "glm-5.3-flash-starter", "hy4-flash-starter", "beam-1.0-starter", "deepseek-v4.1-flash-promo", "promo-model", "claude-opus-5.5", "claude-sonnet-5.5", "claude-haiku-5.5", "gemini-4-hydrogen", "gemini-4-carbon", "gemini-4-argon", "gpt-6.2-sol", "gpt-6.1-sol", "gpt-6.1-terra", "gpt-6-luna", "kimi-3.1-pro", "kimi-3", "grok-4.7", "grok-4.6", "glm-5.4", "glm-5.3", "glm-5.3-flash", "deepseek-v4.1-flash-1017", "qwen-3.8-flash", "qwen-3.8-max", "hy4", "ergo-1.0", "claude-fable-5.2", "claude-fable-5.1", "gemini-4-neon", "gpt-6.2-astra", "gpt-6-astra", "auto"]),
    ("pioneer", &["Qwen/Qwen3-32B", "Qwen/Qwen3.6-27B", "Qwen/Qwen3.5-9B", "Qwen/Qwen3-8B", "Qwen/Qwen3-4B-Base", "Qwen/Qwen3-1.7B-Base", "meta-llama/Llama-3.1-8B-Instruct", "meta-llama/Llama-3.2-1B-Instruct", "google/gemma-3-4b-pt", "HuggingFaceTB/SmolLM3-3B-Base"]),
    ("pixrouter", &["anthropic/claude-opus-5.5", "anthropic/claude-sonnet-5.5", "anthropic/claude-fable-5.1", "anthropic/claude-haiku-5.5", "openai/gpt-6-astra", "openai/gpt-6.1-sol", "openai/gpt-6-sol", "openai/gpt-6-luna", "openai/gpt-5.6-sol", "google/gemini-4-argon", "google/gemini-3.8-flash", "deepseek/deepseek-v4-pro", "deepseek/deepseek-v4.1-flash", "qwen/qwen3.8-max-prime", "qwen/qwen3.7-plus", "z-ai/glm-5.3", "minimax/minimax-m3", "x-ai/grok-4.7", "adobe/firefly-image-3", "adobe/firefly-image-4", "adobe/firefly-image-5"]),
    ("plamo", &["plamo-3.0-prime"]),
    ("poe", &["gpt-5.2", "claude-opus-4.8", "gemini-3.0-pro"]),
    ("pollinations", &["openai", "openai-fast", "openai-large", "qwen-coder", "mistral", "gemini", "gemini-flash-lite-3.1", "gemini-fast", "deepseek", "grok", "grok-large", "gemini-search", "midijourney", "midijourney-large", "claude-fast", "claude", "claude-large", "perplexity-fast", "perplexity-reasoning", "kimi", "gemini-large", "nova-fast", "nova", "glm", "minimax", "mistral-large", "polly", "qwen-coder-large", "qwen-large", "qwen-vision", "qwen-safety"]),
    ("predibase", &["llama-3.3-70b"]),
    ("publicai", &["swiss-ai/apertus-70b-instruct", "swiss-ai/Apertus-8B-Instruct-2509", "aisingapore/Qwen-SEA-LION-v4-32B-IT", "aisingapore/Gemma-SEA-LION-v4-27B-IT", "allenai/Olmo-3-32B-Think", "allenai/Olmo-3-7B-Instruct", "utter-project/EuroLLM-22B-Instruct-2512"]),
    ("qwen-cloud-token-plan", &["qwen3.8-max", "qwen3.7-max", "qwen3.7-plus", "qwen3.8-flash", "qwen3.6-flash", "glm-5.2", "deepseek-v4-pro", "deepseek-v4.1-flash", "deepseek-v4-flash-0731"]),
    ("reka", &["reka-flash-3", "reka-flash", "reka-edge-2603"]),
    ("requesty", &["tensorx/glm-5.3-flash", "tensorx/deepseek-v4-flash-0731", "tensorx/kimi-k2.7-code", "tensorx/minimax-m3", "tensorx/qwen3.8", "tensorx/deepseek-v4-pro-0424", "tensorx/glm-5.3", "tensorx/qwen3.8-2.4t-a95b", "tensorx/deepseek-v4-pro-0813", "tensorx/qwen3.8-flash-next", "tensorx/kimi-k3", "tensorx/glm-5.2", "deepseek/deepseek-v4-pro-0813", "deepseek/deepseek-v4.1-flash", "deepseek/deepseek-reasoner", "deepseek/deepseek-chat", "deepinfra/zai-org/GLM-4.5", "deepinfra/nvidia/NVIDIA-Nemotron-3-Super-120B-A12B:flex", "deepinfra/glm-5.2", "deepinfra/meta-llama/Llama-3.3-70B-Instruct-Turbo", "deepinfra/meta-llama/Llama-3.3-70B-Instruct", "deepinfra/Qwen/Qwen2.5-Coder-32B-Instruct", "deepinfra/deepseek-ai/DeepSeek-V3.1", "deepinfra/glm-5.3", "deepinfra/deepseek-v4.1-flash:flex", "deepinfra/zai-org/GLM-5.1:flex", "deepinfra/Qwen/Qwen3-235B-A22B-Instruct-2507", "deepinfra/deepseek-ai/DeepSeek-V3", "deepinfra/XiaomiMiMo/MiMo-V2.5-Pro:flex", "deepinfra/Qwen/Qwen3.5-35B-A3B", "deepinfra/ByteDance/Seed-2.0-pro", "deepinfra/google/gemma-4-26B-A4B-it", "deepinfra/deepseek-ai/DeepSeek-R1", "deepinfra/Qwen/Qwen3.5-2B", "deepinfra/Qwen/Qwen3-Max", "deepinfra/XiaomiMiMo/MiMo-V2.5-Pro", "deepinfra/microsoft/phi-4:flex", "deepinfra/Qwen/Qwen3-32B:flex", "deepinfra/meta-llama/Llama-3.2-90B-Vision-Instruct", "deepinfra/zai-org/GLM-5.1", "deepinfra/Qwen/Qwen3-235B-A22B-Thinking-2507", "deepinfra/Qwen/Qwen3-235B-A22B", "deepinfra/meta-llama/Meta-Llama-3.1-405B-Instruct", "deepinfra/google/gemma-4-31B-it", "deepinfra/moonshotai/Kimi-K2.6", "deepinfra/ByteDance/Seed-1.8", "deepinfra/google/gemma-4-31B-it:flex", "deepinfra/Qwen/Qwen3.5-397B-A17B", "deepinfra/deepseek-v4-flash-0731", "deepinfra/XiaomiMiMo/MiMo-V2.5:flex", "deepinfra/ByteDance/Seed-2.0-code", "deepinfra/Qwen/Qwen3-235B-A22B-Thinking-2507:flex", "deepinfra/moonshotai/Kimi-K2.6:flex", "deepinfra/meta-llama/Meta-Llama-3.1-8B-Instruct-Turbo", "deepinfra/Qwen/Qwen3-Coder-480B-A35B-Instruct", "deepinfra/nvidia/NVIDIA-Nemotron-3-Super-120B-A12B", "deepinfra/Qwen/Qwen3-Coder-480B-A35B-Instruct-Turbo:flex", "deepinfra/Qwen/Qwen3.5-397B-A17B:flex", "deepinfra/deepseek-v4-flash-0731:flex", "deepinfra/deepseek-v4-pro-0424:flex", "deepinfra/deepseek-v4-flash-0424", "deepinfra/deepseek-ai/DeepSeek-V3:flex", "deepinfra/Qwen/Qwen3-Coder-480B-A35B-Instruct-Turbo", "deepinfra/meta-llama/Meta-Llama-3.1-70B-Instruct", "deepinfra/deepseek-v4-pro-0424", "deepinfra/Qwen/Qwen3.5-35B-A3B:flex", "deepinfra/deepseek-v4-flash-0424:flex", "deepinfra/Qwen/Qwen3.5-27B:flex", "deepinfra/google/gemma-4-26B-A4B-it:flex", "deepinfra/Qwen/Qwen3.5-27B", "deepinfra/Qwen/Qwen3-32B", "deepinfra/moonshotai/Kimi-K2.5", "deepinfra/microsoft/phi-4", "deepinfra/deepseek-v4-pro-0813", "deepinfra/deepseek-v4.1-flash", "deepinfra/meta-llama/Llama-3.3-70B-Instruct-Turbo:flex", "deepinfra/deepseek-ai/DeepSeek-V3.1:flex", "deepinfra/qwen3.8", "deepinfra/ByteDance/Seed-2.0-mini", "deepinfra/glm-5.3-flash", "deepinfra/glm-5.2:flex", "deepinfra/nvidia/Nemotron-3-Nano-30B-A3B:flex", "deepinfra/XiaomiMiMo/MiMo-V2.5", "deepinfra/zai-org/GLM-4.5-Air", "deepinfra/deepseek-ai/DeepSeek-R1-Distill-Llama-70B", "deepinfra/nvidia/Nemotron-3-Nano-30B-A3B", "deepinfra/Qwen/Qwen2.5-72B-Instruct", "mistral/mistral-small-latest", "mistral/mistral-small-2603", "mistral/codestral-latest", "mistral/glm-5-2", "mistral/mistral-small-2503", "mistral/open-mistral-7b", "mistral/mistral-medium-3-5", "mistral/leanstral-1-5", "mistral/devstral-small-latest", "mistral/devstral-latest", "mistral/mistral-large-latest", "mistral/mistral-medium-latest", "zai/GLM-4.6"]),
    ("routeway", &["llama-3.3-70b-instruct:free", "nemotron-3-nano-30b-a3b:free", "nemotron-nano-9b-v2:free", "step-3.7-flash:free", "step-3.5-flash:free", "laguna-m.1:free", "laguna-xs.2:free", "llama-3.2-3b-instruct:free"]),
    ("sarvam", &["sarvam-105b", "sarvam-30b", "saarika:v2.5"]),
    ("scaleway", &["qwen3-235b-a22b-instruct-2507", "llama-3.1-70b-instruct", "llama-3.1-8b-instruct", "mistral-small-3.2-24b-instruct-2506", "deepseek-v3-0324", "gpt-oss-120b"]),
    ("sealion", &["aisingapore/Llama-SEA-LION-v3.5-70B-R", "aisingapore/Llama-SEA-LION-v3-70B-IT", "aisingapore/Gemma-SEA-LION-v4-27B-IT", "aisingapore/Qwen-SEA-LION-v4.5-27B-IT", "aisingapore/Qwen-SEA-LION-v4-32B-IT"]),
    ("seekai", &["glm-5.3", "deepseek-ai/DeepSeek-V4-Flash-0731", "deepseek-v4-flash", "z-ai/glm-5.3", "step-3.7-flash:free", "gpt-oss-120b", "glm-5.3-flash-search:free", "doubao-seed-2.0-code", "claude-sonnet-4-20250514", "longcat-2.5-preview", "glm-5.3-flash", "big-pickle", "nemotron-3.5-lightning", "muse-spark-1.2-contributor", "glm-4.7-flash", "gpt-oss-20b", "z-ai/glm-5.3-flash", "space-bunny-alpha:free", "muse-spark-1.3-contributor", "claude-sonnet", "claude-sonnet-4-6", "deepseek-v4-flash:free", "deepseek-v4.1-flash", "jev-1.13", "moonshotai/kimi-k3", "mimo-v2.6-flash", "MiniMax-M2.7-highspeed", "step-5-preview", "exo", "ling-3.0-flash-fin", "glm-5.3:free", "nemotron-3-ultra", "minimax-m2.7:free", "union-alpha"]),
    ("sparkdesk", &["4.0Ultra", "generalv3", "pro-128k", "lite"]),
    ("stepfun", &["step-3.7-flash", "step-3.5-flash", "step-3.5-flash-2603", "step-1o-turbo-vision", "step-1v"]),
    ("tabitoken", &["claude-opus-5", "claude-opus-5-thinking", "claude-opus-4-8", "claude-opus-4-8-thinking"]),
    ("token-kiosk", &["claude-3-5-sonnet", "deepseek-v3", "deepseek-r1", "kimi-k1.5", "minimax-m6"]),
    ("tokenlayer", &["deepseek-v3.2", "claude-fable-5-1", "claude-opus-4-7", "claude-sonnet-4-6", "groq/compound-mini", "gpt-6-astra", "claude-opus-4-6", "gpt-5.5", "claude-opus-4-8", "groq/compound", "llama-3.1-8b-instant", "gpt-5.6-terra", "gpt-5.6-luna", "claude-fable-5", "claude-sonnet-5", "openai/gpt-oss-120b", "gpt-5.6-sol", "deepseek-v3.1", "claude-opus-4.6", "claude-opus-5", "gpt-5.5-pro", "claude-opus-4-7-low"]),
    ("tukenku", &["myt/gpt-5-mini", "myt/gpt-5", "myt/gpt-5.1", "myt/gpt-5.2", "myt/gpt-5.4-mini", "myt/gpt-5.4", "myt/gpt-5.4-nano", "myt/gpt-5.5", "myt/gpt-5.6-luna", "myt/gpt-5.6-terra", "myt/gpt-5.6-sol", "myt/claude-haiku-4-5", "myt/claude-sonnet-4-5", "myt/claude-opus-4-5", "myt/claude-opus-4-6", "myt/claude-sonnet-4-6", "myt/claude-opus-4-7", "myt/claude-opus-4-8", "myt/claude-opus-5", "myt/claude-sonnet-5", "myt/claude-fable-5", "myt/gemini-3-flash-preview", "myt/gemini-3.1-flash-lite", "myt/gemini-3.1-pro-preview", "myt/gemini-3.5-flash-lite", "myt/gemini-3.5-flash", "myt/gemini-3.6-flash", "myt/grok-4.20-reasoning", "myt/grok-4.20-non-reasoning", "myt/grok-4.20-multi-agent", "myt/grok-4.3", "myt/grok-4.5", "myt/kimi-k2.7-code", "myt/kimi-k3", "myt/glm-5.2", "myt/DeepSeek-V4-Flash-0731", "myt/GLM-5.2-Fast", "myt/grok-imagine-video-1.5", "myt/doubao-seedance-2-0-260128", "myt/deepseek-v4-pro-0813", "myt/qwen-mt-flash", "myt/qwen-mt-flash-sp", "qwen3-max", "myt/qwen3-max-preview", "myt/qwen3-vl-plus", "myt/qwen3.5-plus", "myt/qwen3.5-35b-a3b", "myt/qwen3.6-plus", "myt/qwen3.6-flash", "myt/qwen3.6-35b-a3b", "myt/qwen3.6-max-preview", "myt/qwen3.7-plus", "myt/qwen3.7-flash", "myt/qwen3.8-max", "myt/deepseek-v4-flash-0731", "myt/deepseek-v4-flash", "myt/glm-5.1", "myt/glm-5-turbo", "myt/glm-5", "myt/glm-4.7", "myt/kimi-k2.5", "myt/kimi-k2-thinking", "myt/MiniMax-M2.1", "myt/MiniMax-M2.5", "myt/MiniMax-M2.7", "myt/MiniMax-M3", "myt/kling-v2-5-turbo", "myt/kling-v2-6", "myt/kling-v3", "myt/happyhorse-1.0-t2v", "myt/glm-5.3", "grok-4.6", "deepseek-v4-pro", "gemini-3.5-flash", "gpt-5.6-sol", "kimi-k3", "claude-opus-4-8", "mimo-v2.5", "myt/glm-5.3-flash", "deepseek-ai/DeepSeek-V4.1-Flash", "myt/qwen3.8-flash", "myt/deepseek-v4-flash-vision-exp", "myt/claude-fable-5-1", "myt/gemini-3.8-flash", "myt/qwen3-max", "myt/grok-4.6-free", "myt/gemini-3.5-flash-free", "myt/claude-opus-4-8-free", "myt/glm-5.3-free", "myt/MiniMax-M3-free", "myt/qwen3.8-max-free", "myt/mimo-v2.5-free", "myt/gemini-3.7-flash"]),
    ("typesafe", &["jev-latest", "jev-preview", "jev-1.14.0", "jev-1.13.0"]),
    ("typhoon", &["typhoon-v2.5-30b-a3b-instruct"]),
    ("uc-direct", &["claude-opus-5", "claude-opus-5-fast", "claude-fable-5", "claude-opus-4.8", "claude-opus-4.5", "claude-sonnet-4.5", "claude-haiku-4.5", "claude-opus-4.7", "claude-opus-4.6", "claude-sonnet-4.6", "gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna", "gpt-4o", "gpt-4o-mini", "gpt-5.2", "gpt-5.2-codex", "gpt-5.3-codex", "gpt-5.4", "gpt-5.4-mini", "gpt-5.4-pro", "gpt-5.4-nano", "gpt-5.5", "gpt-5.5-pro", "gpt-5-mini", "gpt-5-nano", "openai-gpt-oss-120b", "gemini-3-6-flash", "gemini-3-flash-preview", "gemini-3.1-pro-preview", "gemini-3.1-flash-lite", "gemini-2.5-pro", "gemini-2.5-flash", "gemma-3-27b-it", "grok-4-6", "grok-4.5", "grok-4.20-beta", "grok-4.3", "deepseek-v4-flash-0731", "deepseek-v3.2", "deepseek-v4-pro", "deepseek-v4-flash", "deepseek-r1", "qwen-3-8-2-4t-a95b", "qwen-3-8-max", "qwen-3-6-35b-a3b", "qwen3-235b-a22b-2507", "qwen3-235b-a22b-thinking-2507", "qwen3.5-397b-a17b", "qwen3.6-27b", "qwen3-30b-a3b", "qwen3-5-35b-a3b", "qwen3-5-9b", "qwen3-coder", "qwen3-next-80b-a3b-instruct", "qwen3-vl-235b-a22b-thinking", "qwen3-vl-30b-a3b-thinking", "qwen3.5-flash", "qwen3.5-plus", "kimi-k3", "kimi-k2", "kimi-k2.5", "kimi-k2.6", "kimi-k2-thinking", "glm-5.2", "glm-4.7-flash", "glm-5", "glm-5.1", "glm-4.7", "glm-4.6", "minimax-m2.1", "minimax-m2.5", "minimax-m2.7", "mistral-large", "mistral-small-3.2-24b-instruct", "llama-3.2-3b-instruct", "llama-3.3-70b-instruct", "nvidia-nemotron-3-5-lightning-30b-a3b", "nvidia-nemotron-3-nano-30b-a3b", "hermes-3-llama-3.1-405b", "aion-labs.aion-2-0", "inkling"]),
    ("unorouter", &["agnes-2.5-flash:free", "agnes-3.0-flash:free", "allam-2-7b:free", "beam:free", "bielik-11b-v3.0-instruct:free", "big-pickle:free", "claude-fable-5", "claude-fable-5.1", "claude-fable-5.1[1m]", "claude-fable-5[1m]", "claude-haiku-4-5-20251001", "claude-haiku-4-5-20251001[1m]", "claude-haiku-5-5", "claude-haiku-5-5[1m]", "claude-opus-4-5", "claude-opus-4-5-thinking", "claude-opus-4-5-thinking[1m]", "claude-opus-4-5[1m]", "claude-opus-4-6-thinking", "claude-opus-4-6-thinking[1m]", "claude-opus-4-7-thinking", "claude-opus-4-7-thinking[1m]", "claude-opus-4-8-thinking", "claude-opus-4-8-thinking[1m]", "claude-opus-4.6", "claude-opus-4.6[1m]", "claude-opus-4.7", "claude-opus-4.7[1m]", "claude-opus-4.8", "claude-opus-4.8[1m]", "claude-opus-5", "claude-opus-5-thinking", "claude-opus-5-thinking[1m]", "claude-opus-5.5", "claude-opus-5.5[1m]", "claude-opus-5[1m]", "claude-sonnet-4-5-thinking", "claude-sonnet-4-5-thinking[1m]", "claude-sonnet-4-5[1m]", "claude-sonnet-4-6-thinking", "claude-sonnet-4-6-thinking[1m]", "claude-sonnet-4.5", "claude-sonnet-4.6", "claude-sonnet-4.6[1m]", "claude-sonnet-5", "claude-sonnet-5-5", "claude-sonnet-5-5[1m]", "claude-sonnet-5-thinking", "claude-sonnet-5-thinking[1m]", "claude-sonnet-5[1m]", "codestral-latest:free", "cohere-command-a:free", "deepseek-r1-distill-llama-70b:free", "deepseek-r1-distill-qwen-32b:free", "deepseek-v3-0324", "deepseek-v3.1", "deepseek-v3.1-terminus", "deepseek-v4-flash", "deepseek-v4-flash-0731", "deepseek-v4-pro", "deepseek-v4-pro-0813", "deepseek-v4.1-flash", "deepseek-v4.1-flash-1017", "dots-3-note-preview:free", "gemini-2.5-flash", "gemini-2.5-pro", "gemini-2.5-pro-thinking", "gemini-3-flash", "gemini-3-pro", "gemini-3-pro-preview", "gemini-3.1-flash-lite", "gemini-3.1-flash-lite:free", "gemini-3.1-pro", "gemini-3.1-pro-preview", "gemini-3.5-flash", "gemini-3.5-flash-lite", "gemini-3.5-flash-lite:free", "gemini-3.6-flash:free", "gemini-3.7-flash", "gemini-3.8-flash", "gemini-4-argon", "gemini-flash-lite-latest:free", "gemini-nano-banana-2.1", "gemini-robotics-er-2-preview:free", "gemma-4-12b:free", "gemma-4-26b-a4b-it-chimerax:free", "gemma-4-26b-a4b-it-darksoul:free", "gemma-4-26b-a4b-it-luminous:free", "gemma-4-26b-a4b-it-meromero:free", "gemma-4-26b-a4b-it-moonlight:free", "gemma-4-26b:free", "gemma-4-31b-it:free", "glm-4.5", "glm-4.5-flash:free", "glm-4.6", "glm-4.6v-flash:free", "glm-4.7", "glm-4.7-flash:free", "glm-4.7-thinking", "glm-4:free", "glm-5.1", "glm-5.2", "glm-5.3", "glm-5.3-flash", "glm-5.3-flash-search:free", "glm-5.3-flash-think-search:free", "glm-5.3-flash-thinking:free", "glm-5.3-flash:free", "gpt-4o:free", "gpt-5.5", "gpt-5.6-luna", "gpt-5.6-sol", "gpt-5.6-terra", "gpt-6-astra", "gpt-6-luna", "gpt-6-sol", "gpt-6.1-sol", "gpt-oss-120b:free", "gpt-oss-20b:free", "gpt-oss-safeguard-20b:free", "granite-4.0-micro:free", "grok-4.1-fast", "grok-4.20-non-reasoning", "grok-4.20-reasoning", "grok-4.5", "grok-4.6", "grok-4.7", "grok-beta:free", "intern-s1-mini:free", "intern-s1-pro:free", "intern-s1:free", "intern-s2-preview-35b:free", "intern-s2-preview-397b:free", "intern-s2-preview:free", "intern-s2:free", "ising-calibration-1.5-31b:free", "k2-horizon:free", "kimi-k2.5", "kimi-k2.6", "kimi-k2.7-code", "kimi-k3", "kimi-k3.1-pro", "laguna-xs-2.1:free", "lfm-2.5-2.6b", "lfm-2.5-2.6b:free", "llama-3.1-8b:free", "llama-3.2-11b-vision:free", "llama-3.3-70b:free", "llama-4-scout:free", "longcat-2.0", "lucid-origin:free", "manta-mini-1.0:free", "mercury-2.5:free", "mercury-2:free", "mimo-v2.5", "mimo-v2.5-pro", "mimo-v2.6-flash", "mimo-v2.6-pro", "minicpm5-2b:free", "minimax-m2-her", "minimax-m2.5:free", "minimax-m2.7", "minimax-m3", "mistral-7b-instruct:free", "mistral-large-3", "mistral-large-4", "mistral-nemo:free", "mistral-small", "mistral-small-3.2:free", "mistral-small-4-119b-2603:free", "mistral-small:free", "mn-violet-lotus-12b:free", "muse-glimmer-30b:free", "muse-spark-1.2-contributor", "muse-spark-1.3-contributor", "muse-wonder", "nemotron-3-nano-omni-30b-a3b-reasoning:free", "nemotron-3-super-120b-a12b:free", "nemotron-3-ultra-550b-a55b:free", "nemotron-3.5-bolt-e4b:free", "nemotron-3.5-lightning-30b-a3b:free", "nemotron-3.5-super-vl:free", "nemotron-sea-lion-v4.8-120b-a12b:free", "north-mini-code:free", "or-claude-haiku-5-5", "or-claude-haiku-5-5[1m]", "or-glm-5.3", "or-kimi-k3", "or-kimi-k3.1-pro", "phoenix-1.0:free", "pllum-12b-instruct:free", "qwen-sea-lion-v4-32b-it:free", "qwen-sea-lion-v4.5-27b-it:free", "qwen2.5-coder-32b:free", "qwen2.5-vl-72b-instruct:free", "qwen2.5-vl-7b-instruct-awq:free", "qwen3-coder-plus:free", "qwen3.5-27b-derestricted:free", "qwen3.5-397b-a17b:free", "qwen3.5-4b:free", "qwen3.5-9b:free", "qwen3.6-27b:free", "qwen3.6-35b-a3b:free", "qwen3.7-max", "qwen3.8-27b:free", "qwen3.8-flash", "qwen3.8-max", "qwen3.8-omni-flash", "qwen3:free", "qwq-32b:free", "riva-translate-4b-instruct-v2:free", "sensenova-6.8-flash-lite:free", "step-5-preview", "swe-1-6-slow:free", "typhoon-v2.5-30b-a3b-instruct:free", "villanova-2b-2512-preview-apnea-ft:free", "voyage-4-large:free", "voyage-4-lite:free", "voyage-4:free", "voyage-code-2:free", "voyage-code-4:free", "voyage-finance-2:free", "voyage-law-2:free", "voyage-multilingual-2:free", "xing4.0-29b-a4b:free"]),
    ("upstage", &["solar-pro3", "solar-mini"]),
    ("utim", &["utim/deepseek-v4.1-flash", "utim/kimi-k3", "utim/glm-5.3-flash", "utim/deepseek-v4.1-flash-1017", "utim/minimax-m3", "utim/glm-5.3", "deepseek-v4.1-flash", "kimi-k3", "glm-5.3-flash", "deepseek-v4.1-flash-1017", "minimax-m3", "glm-5.3"]),
    ("v0-vercel", &["v0-1.0-md", "v0-1.5-lg", "v0-1.5-md"]),
    ("volcengine", &["deepseek-v3-2-251201", "doubao-seed-2-0-pro-260215", "doubao-seed-2-0-code-preview-260215", "kimi-k2-5-260127", "glm-4-7-251222", "DeepSeek-V4-Flash", "DeepSeek-V4-Pro"]),
    ("volcengine-agent-plan", &["doubao-seed-evolving", "doubao-seed-2-1-turbo-260628", "doubao-seed-2-0-lite-260215", "doubao-seed-2-0-mini-260215", "deepseek-v4-flash-ga-260731", "kimi-k3", "glm-5-2-260617", "kimi-k2.7-code", "minimax-m3", "deepseek-v4-pro-260425", "minimax-m2.7", "kimi-k2.6"]),
    ("volcengine-coding-plan", &["doubao-seed-2-1-turbo", "doubao-seed-2.0-lite", "deepseek-v4-flash", "glm-5.2", "kimi-k2.7-code", "minimax-m3", "deepseek-v4-pro", "minimax-m2.7", "kimi-k2.6"]),
    ("vsllm", &["[opencode]deepseek-v4-flash", "[opencode]deepseek-v4-pro", "claude-fable-5", "claude-haiku-4-5-20251001", "claude-opus-4-5-20251101", "claude-opus-4-6", "claude-opus-4-6-antigravity", "claude-opus-4-8", "claude-opus-5", "claude-sonnet-4-6", "claude-sonnet-5", "codex-auto-review", "deepseek-flash", "deepseek-v4-flash", "deepseek-v4-pro", "deepseek-v4.1-flash", "doubao-seed-2-0-pro", "ds", "gemini-2.5-pro", "gemini-3-flash-preview", "gemini-3-flash-preview-request", "gemini-3.1-flash-lite", "gemini-3.1-flash-lite-preview", "gemini-3.1-pro-preview", "gemini-3.1-pro-request", "gemini-3.1-pro-request-antigravity", "gemini-3.5-flash", "gemini-3.5-flash-lite", "gemini-3.6-flash-high", "gemini-3.7-flash", "gemini-3.7-flash-api", "gemini-3.8-flash", "gemini-3.8-flash-antigravity", "gemini-3.8-flash-api", "gemini-embedding-001", "glm-4.6v-flash", "glm-4.7-flash", "glm-5.2", "glm-5.2-anthropic", "glm-5.2-fast", "glm-5.2-free", "glm-5.3", "glm-5.3-anthropic", "glm-5.3-flash", "gpt-5.3-codex-spark", "gpt-5.4", "gpt-5.4-mini", "gpt-5.4-openai-compact", "gpt-5.5", "gpt-5.5-openai-compact", "gpt-5.6-luna", "gpt-5.6-sol", "gpt-5.6-terra", "gpt-6-astra", "gpt-oss-120b", "grok-4.5", "grok-4.6", "grok-build-0.1", "grok-composer-2.5-fast", "kimi-k3", "kimi-k3-api", "mimo-v2.5-pro", "mimo-v2.5-tts-voicedesign", "MiniMax-M2.5", "MiniMax-M2.7", "MiniMax-M3", "qwen3.6-flash", "qwen3.6-plus", "qwen3.7-max", "qwen3.7-plus", "qwen3.8-max", "test"]),
    ("wafer", &["DeepSeek-V4-Pro", "MiniMax-M2.7", "Qwen3.5-397B-A17B", "GLM-5.1"]),
    ("wandb", &["openai/gpt-oss-120b", "Qwen/Qwen3-Coder-480B-A35B-Instruct", "deepseek-ai/DeepSeek-V3.1"]),
    ("writer", &["palmyra-x5", "palmyra-x4"]),
    ("xiaomi-mimo-token-plan", &["mimo-v2.5-pro", "mimo-v2.5"]),
    ("xkiro", &["qwen/qwen3-vl-plus:free", "sensenova/sensenova-6.8-flash-lite", "minimax/minimax-m2.7:free", "minimax/minimax-m2.7-highspeed:free", "minimax/minimax-m2.5:free", "minimax/minimax-m3:free", "minimax/minimax-m2.1-highspeed:free", "minimax/minimax-m2.5-highspeed:free", "minimax/minimax-m2.1:free", "minimax/minimax-m2:free", "qwen/qwen3.5-flash:free", "qwen/qwen3.6-plus:free", "qwen/qwen3.5-397b-a17b:free", "qwen/qwen3.5-omni-flash:free", "mistralai/mistral-large-2512", "mistralai/mistral-medium-3.5", "mistralai/mistral-small-2603", "mistralai/codestral-2508", "mistralai/devstral-medium", "mistralai/ministral-8b", "mistralai/ministral-3b", "deepseek/deepseek-v4-pro", "deepseek/deepseek-v3.2", "deepseek/deepseek-chat-v3.1", "qwen/qwen3.7-plus:free", "mistralai/ministral-14b", "qwen/qwen3.6-max-preview:free", "qwen/qwen3.5-plus:free", "qwen/qwen3.5-omni-plus:free", "deepseek/deepseek-v4-flash", "sensenova/sensenova-6.7-flash-lite", "qwen/qwen3.8-max:free", "qwen/qwen3.7-max:free", "qwen/qwen3.6-27b:free", "qwen/qwen3.6-35b-a3b:free", "qwen/qwen3-max:free", "qwen/qwen3-coder-plus:free", "qwen/qwen-plus-2025-07-28:free", "qwen/qwen3-omni-flash:free"]),
    ("yi", &["yi-large"]),
    ("yolo-auto", &["qwen3.6-35b-a3b"]),
    ("zai", &["glm-5.3", "glm-5.3-flash", "glm-5.2", "glm-5.1", "glm-5", "glm-5-turbo", "glm-4.7-flash", "glm-4.7"]),
    ("zenmux", &["google/gemini-3.1-pro-preview", "google/gemini-3-flash-preview", "openai/gpt-5", "anthropic/claude-sonnet-4.5", "anthropic/claude-opus-4.5", "deepseek/deepseek-chat", "x-ai/grok-4.1-fast", "mistralai/mistral-large-2512", "z-ai/glm-4.6v-flash", "inclusionai/ling-3.0-flash-vl", "atria-asi/atria-dawn-preview", "moonshotai/kimi-k2.8-preview", "sakana/fugu-ultra-v2", "deepseek/deepseek-v4.1-flash", "openai/gpt-image-2.5-sunburst", "openai/gpt-image-2.5-flare", "openai/gpt-6-astra", "meta/muse-spark-1.3", "meta/muse-spark-1.3-contributor", "google/gemini-3.8-flash", "minimax/minimax-h3-max", "qwen/qwen3.8-max-0902", "anthropic/claude-fable-5.1", "qwen/qwen3.8-flash", "meta/muse-image-1.0", "z-ai/glm-5.3-flash", "alibaba/wan3.0-video", "alibaba/wan3.0-video-prime", "qwen/qwen3.8-27b", "deepseek/deepseek-v4-flash-vision-exp", "mindai/macaron-v1-tall", "mindai/macaron-v1-venti", "dots-studio/dots3-note-prev", "google/gemini-3.7-flash", "z-ai/glm-5.3", "x-ai/grok-4.6", "qwen/qwen3.8-2.4t-a95b", "deepseek/deepseek-v4-pro", "pixverse/c1", "pixverse/v6", "x-ai/grok-imagine-image-2.0", "sapiens-ai/agnes-2.5-flash", "bytedance/doubao-seedance-2.5", "inclusionai/ling-3.0-tiny", "meta/muse-spark-1.2", "openai/gpt-transcribe", "qwen/qwen-audio-3.0-tts-plus", "x-ai/grok-voice-stt-1.0", "bfl/flux-3-video", "qwen/qwen3.8-max", "sapiens-ai/agnes-2.5-pro", "deepseek/deepseek-v4-flash", "x-ai/grok-voice-tts-1.0", "minimax/minimax-h3", "klingai/kling-3.0-omni", "klingai/kling-3.0", "klingai/kling-3.0-turbo", "qwen/qwen3.7-flash", "anthropic/claude-opus-5", "inclusionai/ling-3.0-flash", "google/gemini-3.6-flash", "google/gemini-3.5-flash-lite", "moonshotai/kimi-k3", "openai/gpt-5.6-luna", "openai/gpt-5.6-terra", "openai/gpt-5.6-sol", "x-ai/grok-4.5", "meta/muse-spark-1.1", "xiaomi/mimo-v2.5-asr", "tencent/hy3", "meituan/longcat-2.0", "anthropic/claude-sonnet-5", "bytedance/doubao-seed-asr-2.0", "bytedance/doubao-seed-2.1-turbo", "bytedance/doubao-seed-2.1-pro", "bytedance/doubao-seed-evolving", "bytedance/doubao-seed-character", "z-ai/glm-5.2", "moonshotai/kimi-k2.7-code-highspeed", "moonshotai/kimi-k2.7-code", "anthropic/claude-fable-5", "qwen/qwen3.7-plus", "minimax/minimax-m3", "stepfun/step-3.7-flash", "anthropic/claude-opus-4.8", "x-ai/grok-build-0.1", "qwen/qwen3.7-max", "google/gemini-embedding-2", "google/gemini-3.5-flash", "inclusionai/ring-2.6-1t", "google/gemini-3.1-flash-lite", "baidu/ernie-5.1", "openai/chat-latest", "x-ai/grok-4.3", "qwen/qwen3.6-max-preview", "openai/gpt-5.5-pro", "openai/gpt-5.5", "google/gemini-3.1-flash-tts-preview", "inclusionai/ling-2.6-1t", "xiaomi/mimo-v2.5-pro"]),
];

// provider id -> (model id, kind) for the models that are not chat models
pub(crate) static MODEL_KINDS: &[(&str, Pairs)] = &[
    ("inceptionlabs", &[("mercury-decide", "systemone")]),
    ("nano-gpt", &[("typesafe/jev-1.13", "systemone"), ("typesafe/jev-latest", "systemone")]),
    ("nara", &[("jev", "systemone"), ("jev-1.14.0", "systemone")]),
    ("sarvam", &[("saarika:v2.5", "stt")]),
    ("typesafe", &[("jev-latest", "systemone"), ("jev-preview", "systemone"), ("jev-1.14.0", "systemone"), ("jev-1.13.0", "systemone")]),
];

// provider id -> (model id, target wire, wires the model accepts) where Busbar declares them
pub(crate) static MODEL_FORMATS: &[(&str, ModelFormats)] = &[
    ("agentrouter", &[("gpt-5.6-sol", WireFormat::OpenAiResponses, &[WireFormat::OpenAiResponses]), ("gpt-6-astra", WireFormat::OpenAiResponses, &[WireFormat::OpenAiResponses]), ("gpt-6.1-sol", WireFormat::OpenAiResponses, &[WireFormat::OpenAiResponses]), ("claude-opus-4-8", WireFormat::Claude, &[WireFormat::Claude]), ("claude-opus-5", WireFormat::Claude, &[WireFormat::Claude])]),
];

// provider id -> (model id, id the upstream expects) where the two differ
pub(crate) static UPSTREAM_IDS: &[(&str, Pairs)] = &[
    ("perch", &[("deepseek-flash-starter", "openrouter-deepseek-deepseek-v4-1-flash-crusoe"), ("ernie-5.5-flash-starter", "qianfan-ernie-5-5-flash-preview"), ("glm-5.3-flash-starter", "openrouter-z-ai-glm-5-3-flash-crusoe"), ("hy4-flash-starter", "opencode-hy4-flash-free"), ("beam-1.0-starter", "openrouter-reflection-beam-1-0-501b-a23b"), ("deepseek-v4.1-flash-promo", "promo-deepseek-v4-1-flash-1017"), ("claude-opus-5.5", "anthropic-claude-opus-5-5"), ("claude-sonnet-5.5", "anthropic-claude-sonnet-5-5"), ("claude-haiku-5.5", "anthropic-claude-haiku-5-5"), ("gemini-4-hydrogen", "gemini-gemini-4-hydrogen"), ("gemini-4-carbon", "gemini-gemini-4-carbon"), ("gemini-4-argon", "gemini-gemini-4-argon"), ("gpt-6.2-sol", "azure-foundry-gpt-6-2-sol"), ("gpt-6.1-sol", "azure-foundry-gpt-6-1-sol"), ("gpt-6.1-terra", "azure-foundry-gpt-6-1-terra"), ("gpt-6-luna", "azure-foundry-gpt-6-luna"), ("kimi-3.1-pro", "openrouter-moonshotai-kimi-k3-1-pro"), ("kimi-3", "azure-foundry-fw-kimi-k3"), ("grok-4.7", "azure-foundry-grok-4-7"), ("grok-4.6", "bedrock-mantle-xai-grok-4-6"), ("glm-5.4", "openrouter-z-ai-glm-5-4-crusoe"), ("glm-5.3", "openrouter-z-ai-glm-5-3-crusoe"), ("glm-5.3-flash", "openrouter-z-ai-glm-5-3-flash-crusoe-pro"), ("deepseek-v4.1-flash-1017", "openrouter-deepseek-deepseek-v4-1-flash-crusoe-pro"), ("qwen-3.8-flash", "openrouter-qwen-qwen3-8-flash"), ("qwen-3.8-max", "openrouter-qwen-qwen3-8-max-0902"), ("hy4", "openrouter-tencent-hy4"), ("ergo-1.0", "openrouter-amazon-ergo-1-0"), ("claude-fable-5.2", "anthropic-claude-fable-5-2"), ("claude-fable-5.1", "openrouter-anthropic-claude-fable-5-1"), ("gemini-4-neon", "gemini-gemini-4-neon"), ("gpt-6.2-astra", "azure-foundry-gpt-6-2-astra"), ("gpt-6-astra", "azure-foundry-gpt-6-astra")]),
    ("blackbox", &[("claude-fable-5", "blackboxai/anthropic/claude-fable-5"), ("claude-opus-4.8", "blackboxai/anthropic/claude-opus-4.8"), ("claude-sonnet-4.6", "blackboxai/anthropic/claude-sonnet-4.6"), ("gpt-5.5", "blackboxai/openai/gpt-5.5"), ("gpt-5.4-pro", "blackboxai/openai/gpt-5.4-pro"), ("gpt-5.4", "blackboxai/openai/gpt-5.4"), ("gpt-5.3-codex", "blackboxai/openai/gpt-5.3-codex"), ("gpt-5.4-nano", "blackboxai/openai/gpt-5.4-nano"), ("deepseek-v4-flash", "blackboxai/deepseek/deepseek-v4-flash"), ("grok-4.3", "blackboxai/x-ai/grok-4.3")]),
    ("deepseek", &[("deepseek-v4-pro-max", "deepseek-v4-pro"), ("deepseek-v4-pro-none", "deepseek-v4-pro"), ("deepseek-v4.1-flash", "deepseek-flash")]),
    ("xiaomi-mimo", &[("mimo-v2.6-pro", "xiaomi/mimo-v2.6-pro"), ("mimo-v2.6-flash", "xiaomi/mimo-v2.6-flash"), ("mimo-v2.6-pro-ultraspeed", "xiaomi/mimo-v2.6-pro-ultraspeed")]),
];
