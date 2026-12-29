use busbar_providers::registry::{AuthScheme, ProviderConfig};
use serde_json::Value;
use url::Url;

pub(crate) fn forward_ollama_dimensions(body: &[u8]) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    let Some(object) = value.as_object_mut() else {
        return body.to_vec();
    };
    if object
        .get("dimensions")
        .and_then(Value::as_i64)
        .is_some_and(|dimensions| dimensions > 0)
    {
        return body.to_vec();
    }
    object.remove("dimensions");
    serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec())
}

pub(crate) fn forward_gemini_dimensions(body: &[u8]) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    let Some(object) = value.as_object_mut() else {
        return body.to_vec();
    };
    let Some(dimensions) = object
        .get("dimensions")
        .and_then(Value::as_i64)
        .filter(|value| *value > 0)
    else {
        return body.to_vec();
    };
    object.insert("outputDimensionality".into(), Value::from(dimensions));
    serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec())
}

pub(crate) fn wrap_input(body: &[u8]) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    let Some(object) = value.as_object_mut() else {
        return body.to_vec();
    };
    let Some(input) = object.get("input") else {
        return body.to_vec();
    };
    if input.is_array() {
        return body.to_vec();
    }
    object.insert("input".into(), Value::Array(vec![input.clone()]));
    serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec())
}

const NVIDIA_ASYMMETRIC_MODELS: [&str; 14] = [
    "nvidia/nemotron-3.5-embed-8b",
    "nemotron-3.5-embed-8b",
    "nvidia/nemotron-3.5-embed-1b",
    "nemotron-3.5-embed-1b",
    "nvidia/nemotron-3-embed-1b",
    "nemotron-3-embed-1b",
    "nvidia/nv-embedqa-mistral-7b-v2",
    "nv-embedqa-mistral-7b-v2",
    "nvidia/embed-qa-4",
    "embed-qa-4",
    "nvidia/llama-3.2-nemoretriever-1b-vlm-embed-v1",
    "llama-3.2-nemoretriever-1b-vlm-embed-v1",
    "nvidia/llama-3.2-nv-embedqa-1b-v1",
    "llama-3.2-nv-embedqa-1b-v1",
];

pub(crate) fn nvidia_asymmetric_model(model: &str) -> bool {
    NVIDIA_ASYMMETRIC_MODELS
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(model))
}

pub(crate) fn forward_nvidia_input_type(body: &[u8]) -> Vec<u8> {
    let Ok(mut payload) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    let Some(object) = payload.as_object_mut() else {
        return body.to_vec();
    };
    let input_type = object
        .get("input_type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let input_type = if matches!(input_type.as_str(), "query" | "passage") {
        input_type
    } else {
        "query".into()
    };
    object.insert("input_type".into(), Value::String(input_type));
    serde_json::to_vec(&payload).unwrap_or_else(|_| body.to_vec())
}

/// How to call a provider the user added for embeddings; the registry only knows built-in ones.
/// Its server may be on the local network, as for chat.
pub(super) fn custom_node(provider: &str) -> Option<&'static ProviderConfig> {
    static NODE: ProviderConfig = ProviderConfig {
        auth_header: Some("Authorization"),
        auth_scheme: Some(AuthScheme::Bearer),
        local_by_design: true,
        ..ProviderConfig::EMPTY
    };
    ["openai-compatible-", "custom-embedding-"]
        .iter()
        .any(|prefix| provider.starts_with(prefix))
        .then_some(&NODE)
}

/// The embeddings address under a base URL, which may name the chat or embeddings route itself.
pub(super) fn custom_node_url(base: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    if base.ends_with("/embeddings") {
        return base.to_owned();
    }
    let has_path = url::Url::parse(base).is_ok_and(|url| url.path() != "/");
    embedding_url(&if has_path { base.to_owned() } else { format!("{base}/v1") })
}

pub(crate) fn embedding_url(base: &str) -> String {
    if let Some((prefix, _)) = base.split_once("/chat/completions") {
        return format!("{prefix}/embeddings");
    }
    format!("{}/embeddings", base.trim_end_matches('/'))
}

pub(crate) fn ollama_embedding_url(base: &str) -> String {
    // Go `buildOllamaEmbeddingsURL`: each suffix is stripped once, in this order.
    let host = base.trim().trim_end_matches('/');
    let host = host.strip_suffix("/chat/completions").unwrap_or(host);
    let host = host.strip_suffix("/v1/embeddings").unwrap_or(host);
    let host = host.strip_suffix("/v1").unwrap_or(host);
    format!("{host}/v1/embeddings")
}

pub(crate) const GEMINI_NATIVE_DEFAULT_BASE: &str =
    "https://generativelanguage.googleapis.com/v1beta";

pub(crate) fn gemini_native_base(base: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    let Ok(mut url) = Url::parse(base) else {
        return String::new();
    };
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return String::new();
    }
    let segments: Vec<&str> = url
        .path_segments()
        .map(|parts| parts.collect())
        .unwrap_or_default();
    let root_len = segments
        .iter()
        .position(|segment| is_gemini_version_segment(segment))
        .map_or(0, |index| index + 1);
    let root = if root_len == 0 {
        "v1beta".to_owned()
    } else {
        let mut path = segments[..root_len].to_vec();
        path[root_len - 1] = "v1beta";
        path.join("/")
    };
    url.set_path(&format!("/{root}"));
    url.set_query(None);
    url.set_fragment(None);
    url.set_username("").ok();
    url.set_password(None).ok();
    url.to_string().trim_end_matches('/').to_owned()
}

pub(crate) fn gemini_native_base_from(connection_base: &str, config_base: &str) -> String {
    for base in [connection_base, config_base] {
        let normalized = gemini_native_base(base);
        if !normalized.is_empty() {
            return normalized;
        }
    }
    GEMINI_NATIVE_DEFAULT_BASE.to_owned()
}

/// The OpenAI-compatible embeddings lane (`…/v1beta/openai/embeddings`) from any stored Gemini
/// spelling; the native embedContent route is a different body shape (Go `geminiOpenAIEmbeddingsURL`).
pub(crate) fn gemini_openai_embeddings_url(base: &str) -> String {
    let root = gemini_native_base(base);
    let root = if root.is_empty() {
        GEMINI_NATIVE_DEFAULT_BASE.to_owned()
    } else {
        root
    };
    format!("{root}/openai/embeddings")
}

pub(crate) fn strip_gemini_provider_prefix(model: &str) -> &str {
    model
        .strip_prefix("gemini/")
        .or_else(|| model.strip_prefix("gm/"))
        .unwrap_or(model)
}

fn is_gemini_version_segment(segment: &str) -> bool {
    let Some(version) = segment.strip_prefix('v') else {
        return false;
    };
    let version = version
        .strip_suffix("beta")
        .or_else(|| version.strip_suffix("alpha"))
        .unwrap_or(version);
    !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit())
}

pub(crate) fn rerank_url(base: &str) -> String {
    for lane in ["/chat/completions", "/embeddings"] {
        if let Some((prefix, _)) = base.split_once(lane) {
            return format!("{prefix}/rerank");
        }
    }
    format!("{}/rerank", base.trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::{
        embedding_url, forward_gemini_dimensions, forward_nvidia_input_type,
        forward_ollama_dimensions, nvidia_asymmetric_model, rerank_url, wrap_input,
    };
    use serde_json::Value;

    #[test]
    fn transforms_embedding_payloads_only_when_required() {
        assert_eq!(
            serde_json::from_slice::<Value>(&forward_gemini_dimensions(br#"{"dimensions":384}"#))
                .unwrap()["outputDimensionality"],
            384
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&forward_ollama_dimensions(br#"{"dimensions":0}"#))
                .unwrap()
                .get("dimensions"),
            None
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&wrap_input(br#"{"input":"hello"}"#)).unwrap()["input"]
                [0],
            "hello"
        );
        assert_eq!(
            wrap_input(br#"{"input":["hello"]}"#),
            br#"{"input":["hello"]}"#
        );
        assert!(nvidia_asymmetric_model("NVIDIA/NEMOTRON-3.5-EMBED-8B"));
        assert_eq!(
            serde_json::from_slice::<Value>(&forward_nvidia_input_type(br#"{"input":"x"}"#))
                .unwrap()["input_type"],
            "query"
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&forward_nvidia_input_type(
                br#"{"input_type":" PASSAGE "}"#
            ))
            .unwrap()["input_type"],
            "passage"
        );
    }

    // go: internal/handlers/media/media_test.go::TestBuildEmbeddingsURL
    #[test]
    fn builds_embedding_lane_urls() {
        for (base, expected) in [
            (
                "https://api.openai.com/v1/chat/completions",
                "https://api.openai.com/v1/embeddings",
            ),
            (
                "https://api.openai.com/v1",
                "https://api.openai.com/v1/embeddings",
            ),
            (
                "https://api.openai.com/v1/",
                "https://api.openai.com/v1/embeddings",
            ),
            (
                "https://api.openai.com",
                "https://api.openai.com/embeddings",
            ),
        ] {
            assert_eq!(embedding_url(base), expected, "{base}");
        }
    }

    // go: internal/handlers/media/rerank_test.go::TestBuildRerankURL
    #[test]
    fn derives_rerank_sibling_endpoint() {
        assert_eq!(
            rerank_url("https://api.example/v1/chat/completions"),
            "https://api.example/v1/rerank"
        );
    }
}
