use busbar_providers::{models, models_list, registry};

// go: internal/providers/aggregators_test.go::TestAggregatorProviders
#[test]
fn aggregator_providers() {
    struct Case {
        id: &'static str,
        base_url: &'static str,
        models: &'static [&'static str],
        aliases: &'static [&'static str],
        models_list: &'static str,
        auth_header: &'static str,
        auth_scheme: registry::AuthScheme,
    }

    let cases = [
        Case {
            id: "tokenharbor",
            base_url: "https://tokenharbor.ai/v1/chat/completions",
            models: &[
                "claude-opus-5.5",
                "claude-sonnet-5",
                "gpt-6-astra",
                "gpt-6-sol",
                "grok-4.7",
                "mimo-v2.6-flash:free",
                "mimo-v2.5:free",
                "qwen3.8-flash:free",
                "deepseek-v4.1-flash:free",
                "deepseek-v4-flash:free",
            ],
            aliases: &["th", "thh"],
            models_list: "https://tokenharbor.ai/v1/models",
            auth_header: "Authorization",
            auth_scheme: registry::AuthScheme::Bearer,
        },
        Case {
            id: "dahl",
            base_url: "https://inference.dahl.global/v1/chat/completions",
            models: &[
                "zai-org/GLM-5.3-Flash",
                "deepseek-ai/DeepSeek-V4-Flash-0731",
                "MiniMaxAI/MiniMax-M2.7",
            ],
            aliases: &["dahl-inference"],
            models_list: "https://inference.dahl.global/v1/models",
            auth_header: "Authorization",
            auth_scheme: registry::AuthScheme::Bearer,
        },
        Case {
            id: "atria",
            base_url: "https://api.atria-asi.ai/v1/chat/completions",
            models: &["Atria-Dawn-Preview"],
            aliases: &["atria-asi"],
            models_list: "https://api.atria-asi.ai/v1/models",
            auth_header: "Authorization",
            auth_scheme: registry::AuthScheme::Bearer,
        },
        Case {
            id: "agnes",
            base_url: "https://apihub.agnes-ai.com/v1/chat/completions",
            models: &[
                "agnes-2.5-flash",
                "agnes-2.5-pro",
                "agnes-2.5-pro-beta",
                "agnes-3.0-flash",
                "agnes-3.0-pro",
            ],
            aliases: &["agnes-ai"],
            models_list: "https://apihub.agnes-ai.com/v1/models",
            auth_header: "Authorization",
            auth_scheme: registry::AuthScheme::Bearer,
        },
        Case {
            id: "bai",
            base_url: "https://api.b.ai/v1/chat/completions",
            models: &[],
            aliases: &["b-ai"],
            models_list: "https://api.b.ai/v1/models",
            auth_header: "Authorization",
            auth_scheme: registry::AuthScheme::Bearer,
        },
        Case {
            id: "muse",
            base_url: "https://api.meta.ai/v1/chat/completions",
            models: &[
                "muse-spark-1.3",
                "muse-spark-1.2",
                "muse-spark-1.1",
                "muse-spark-1.3-contributor",
                "muse-spark-1.2-contributor",
            ],
            aliases: &[
                "muse-ai",
                "meta-model-api",
                "muse-code",
                "muse-subscription",
            ],
            models_list: "https://api.meta.ai/v1/models",
            auth_header: "Authorization",
            auth_scheme: registry::AuthScheme::Bearer,
        },
        Case {
            id: "v1m",
            base_url: "",
            models: &["rev-latest", "v1m-decision-engine"],
            aliases: &["systemone"],
            models_list: "",
            auth_header: "Authorization",
            auth_scheme: registry::AuthScheme::Bearer,
        },
        Case {
            id: "nace",
            base_url: "",
            models: &["drex-max", "drex-v2.0"],
            aliases: &["drex"],
            models_list: "",
            auth_header: "Authorization",
            auth_scheme: registry::AuthScheme::Bearer,
        },
        Case {
            id: "sumopod",
            base_url: "https://ai.sumopod.com/v1/chat/completions",
            models: &[
                "MiniMax-M2.7-highspeed",
                "MiniMax-M3",
                "MiniMax-M3.1-Flash-Preview",
                "claude-fable-5-1",
                "claude-haiku-4-5",
                "claude-opus-4-8",
                "claude-opus-5",
                "claude-opus-5-5",
                "claude-sonnet-5",
                "deepseek-flash",
                "deepseek-v4-flash",
                "deepseek-v4-flash-0731:netra",
                "deepseek-v4-flash-vision-exp",
                "deepseek-v4-pro",
                "deepseek-v4.1-flash:netra",
                "gemini/gemini-3-flash-preview",
                "gemini/gemini-3.1-flash-lite",
                "gemini/gemini-3.1-pro-preview",
                "gemini/gemini-3.5-flash",
                "gemini/gemini-3.5-flash-lite",
                "gemini/gemini-3.7-flash",
                "gemini/gemini-3.8-flash",
                "glm-5",
                "glm-5-turbo",
                "glm-5.1",
                "glm-5.2",
                "glm-5.3-flash",
                "glm-5v-turbo",
                "gpt-4.1",
                "gpt-4.1-mini",
                "gpt-4.1-nano",
                "gpt-4o",
                "gpt-4o-mini",
                "gpt-5",
                "gpt-5-mini",
                "gpt-5-nano",
                "gpt-5.4",
                "gpt-5.4-mini",
                "gpt-5.4-nano",
                "gpt-5.6-luna",
                "gpt-5.6-sol",
                "gpt-5.6-terra",
                "gpt-6-luna",
                "grok-4.7",
                "hy3",
                "kimi-k3",
                "mimo-v2.5",
                "mimo-v2.5-pro",
                "mimo-v2.6-flash",
                "mimo-v2.6-pro",
                "mimo-v2.6-pro-ultraspeed",
                "qwen3.6-flash",
                "qwen3.7-flash-2026-07-15",
                "qwen3.7-max",
                "qwen3.7-plus",
                "qwen3.8-flash",
                "qwen3.8-max",
                "seed-2-0-code",
                "seed-2-0-lite",
                "seed-2-0-mini",
                "seed-2-0-pro",
            ],
            aliases: &["sp"],
            models_list: "https://ai.sumopod.com/v1/models",
            auth_header: "Authorization",
            auth_scheme: registry::AuthScheme::Bearer,
        },
        Case {
            id: "tinyfish",
            base_url: "https://api.tinyfish.ai",
            models: &[],
            aliases: &[],
            models_list: "",
            auth_header: "x-api-key",
            auth_scheme: registry::AuthScheme::Raw,
        },
        Case {
            id: "nous",
            base_url: "https://inference-api.nousresearch.com/v1/chat/completions",
            models: &[
                "meituan/longcat-2.0:free",
                "meituan/longcat-2.5-preview:free",
                "stepfun/step-5-preview:free",
                "upstage/solar-mini4:free",
                "stepfun/step-3.7-flash:free",
                "poolside/laguna-s-2.1:free",
                "poolside/laguna-xs-2.1:free",
                "stealth/missingno",
            ],
            aliases: &["nous-portal", "nous-research", "ns"],
            models_list: "https://inference-api.nousresearch.com/v1/models",
            auth_header: "Authorization",
            auth_scheme: registry::AuthScheme::Bearer,
        },
        Case {
            id: "free-pi",
            base_url: "https://api.freepi.ai/v1/chat/completions",
            // The full list is Busbar's registry; only two ids are spot-checked.
            models: &["particle", "claude-opus-5.6"],
            aliases: &["fp", "freepi"],
            models_list: "https://api.freepi.ai/client-version",
            auth_header: "Authorization",
            auth_scheme: registry::AuthScheme::Bearer,
        },
    ];

    for case in cases {
        let canonical = registry::resolve_alias(case.id);
        let config =
            registry::get(canonical).unwrap_or_else(|| panic!("missing provider {}", case.id));
        assert_eq!(
            config.base_url.unwrap_or_default(),
            case.base_url,
            "{} BaseURL",
            case.id
        );
        assert_eq!(
            config.auth_header.unwrap_or_default(),
            case.auth_header,
            "{} auth header",
            case.id
        );
        assert_eq!(
            config.auth_scheme,
            Some(case.auth_scheme),
            "{} auth scheme",
            case.id
        );

        let catalog = models::provider_models_for(case.id).unwrap_or(&[]);
        if case.id != "free-pi" {
            assert_eq!(catalog.len(), case.models.len(), "{} catalog size", case.id);
        }
        for model in case.models {
            assert!(
                catalog.iter().any(|candidate| candidate == model),
                "{} missing catalog model {model}",
                case.id
            );
        }
        for alias in case.aliases {
            assert_eq!(registry::resolve_alias(alias), case.id, "alias {alias}");
        }
        assert_eq!(registry::resolve_alias(case.id), case.id);
        assert_eq!(models_list::models_list_url(case.id), case.models_list);
    }
}
