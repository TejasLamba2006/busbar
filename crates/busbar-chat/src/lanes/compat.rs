//! Custom provider node (openai-compatible / anthropic-compatible / custom-embedding)
//! URL and wire resolution.

use busbar_providers::registry::ProviderFormat;

/// Wire contract of one custom node type: the lane its baseUrl prefix completes
/// to, and the format its upstream speaks (`None` = OpenAI Chat Completions).
/// Lane and format are declared together so they cannot drift apart.
pub struct NodeWire {
    pub node_type: &'static str,
    pub lane: &'static str,
    pub format: Option<ProviderFormat>,
}

pub const NODE_WIRES: &[NodeWire] = &[
    // A stored apiType of "responses" moves the lane to /responses.
    NodeWire {
        node_type: "openai-compatible",
        lane: "/chat/completions",
        format: None,
    },
    NodeWire {
        node_type: "anthropic-compatible",
        lane: "/messages",
        format: Some(ProviderFormat::Claude),
    },
    // The embeddings handler swaps /chat/completions for /embeddings off this URL.
    NodeWire {
        node_type: "custom-embedding",
        lane: "/chat/completions",
        format: None,
    },
];

/// Routes a configured URL may already name; a base ending in one is an endpoint, not a prefix.
const NAMED_ROUTES: &[&str] = &[
    "/chat/completions",
    "/messages",
    "/responses",
    "/completions",
    "/chat",
    "/embeddings",
    "/api/chat",
    "/api/generate",
];

fn node_wire_of(provider: &str) -> Option<&'static NodeWire> {
    NODE_WIRES.iter().find(|wire| {
        provider
            .strip_prefix(wire.node_type)
            .is_some_and(|rest| rest.starts_with('-'))
    })
}

pub fn is_compatible_node_provider(provider: &str) -> bool {
    node_wire_of(provider).is_some()
}

/// The format a custom node's upstream speaks (`None` = OpenAI Chat Completions).
pub fn compatible_node_format(provider: &str) -> Option<ProviderFormat> {
    node_wire_of(provider).and_then(|wire| wire.format)
}

/// The route a node of this type and apiType serves. An openai-compatible node
/// without a stored apiType reads its id, as upstream does.
pub fn compatible_node_lane(provider: &str, api_type: &str) -> &'static str {
    if provider == "openai-compatible-chat-nous" {
        return "/chat/completions";
    }
    let Some(wire) = node_wire_of(provider) else {
        return "/chat/completions";
    };
    if wire.format.is_none()
        && (api_type == "responses" || (api_type.is_empty() && provider.contains("responses")))
    {
        return "/responses";
    }
    wire.lane
}

/// Busbar `needsResponsesForTools`: gpt-5.4 and newer refuse function tools on Chat Completions
/// ("use /v1/responses") and reject the effort values that would lift it.
pub fn needs_responses_for_tools(model: &str, body: &serde_json::Value) -> bool {
    let has_tools = body
        .get("tools")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|tools| !tools.is_empty());
    has_tools
        && model.to_ascii_lowercase().split('/').any(|part| {
            let Some(version) = part.strip_prefix("gpt-") else {
                return false;
            };
            let digits = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
            match version.as_bytes() {
                [b'6'..=b'9', ..] => true,
                [b'5', b'.' | b'-', minor @ b'0'..=b'9', ..] => *minor >= b'4' || digits(&version[2..]) >= 2,
                _ => digits(version) >= 2,
            }
        })
}

fn is_version_prefix(segment: &str) -> bool {
    let Some(rest) = segment.strip_prefix('v') else {
        return false;
    };
    let digits = rest.strip_suffix("beta").unwrap_or(rest);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// Path after the authority, trimmed of slashes; `None` when there is no scheme.
fn path_of(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    Some(
        rest.split_once('/')
            .map_or("", |(_, path)| path)
            .trim_matches('/'),
    )
}

/// Completes a configured endpoint into the chat-completions route and leaves one
/// that already names a route untouched. A bare host gains `/v1`; a path ending in
/// a version prefix gains the route; any other trailing segment is an endpoint the
/// operator chose.
pub fn chat_completions_url(base_url: &str) -> String {
    let url = base_url.trim().trim_end_matches('/');
    if url.is_empty() {
        return base_url.to_owned();
    }
    if NAMED_ROUTES.iter().any(|route| url.ends_with(route)) {
        return url.to_owned();
    }
    let Some(path) = path_of(url) else {
        return format!("{url}/v1/chat/completions");
    };
    let last = path.rsplit('/').next().unwrap_or_default();
    if path.is_empty() {
        format!("{url}/v1/chat/completions")
    } else if is_version_prefix(last) {
        format!("{url}/chat/completions")
    } else {
        url.to_owned()
    }
}

/// Completes a custom node's baseUrl PREFIX into the lane its type and apiType
/// name; a URL that already names a lane is used as-is, and a non-node provider
/// takes the shared chat-completions rule.
pub fn compatible_node_lane_url(provider: &str, api_type: &str, base_url: &str) -> String {
    if !is_compatible_node_provider(provider) {
        return chat_completions_url(base_url);
    }
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return base_url.to_owned();
    }
    if NAMED_ROUTES.iter().any(|route| base.ends_with(route)) {
        return base.to_owned();
    }
    let lane = compatible_node_lane(provider, api_type);
    // A URL naming no path still needs the /v1 that makes the prefix an API root.
    if path_of(base).is_none_or(str::is_empty) {
        format!("{base}/v1{lane}")
    } else {
        format!("{base}{lane}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // go: internal/handlers/chat/compatible_node_lane_test.go::TestCompatibleNodeBaseURLGetsItsLane
    #[test]
    fn compatible_node_base_url_gets_its_lane() {
        let cases = [
            (
                "openai-compatible-chat-amd",
                "chat",
                "https://developer.amd.com.cn/radeon/api/v1",
                "https://developer.amd.com.cn/radeon/api/v1/chat/completions",
            ),
            (
                "openai-compatible-chat-amd",
                "chat",
                "https://developer.amd.com.cn/radeon/api/v1/",
                "https://developer.amd.com.cn/radeon/api/v1/chat/completions",
            ),
            (
                "openai-compatible-chat-amd",
                "chat",
                "https://api.example.com",
                "https://api.example.com/v1/chat/completions",
            ),
            (
                "openai-compatible-chat-amd",
                "chat",
                "https://api.example.com/v1",
                "https://api.example.com/v1/chat/completions",
            ),
            (
                "openai-compatible-responses-amd",
                "responses",
                "https://developer.amd.com.cn/radeon/api/v1",
                "https://developer.amd.com.cn/radeon/api/v1/responses",
            ),
            (
                "anthropic-compatible-acme",
                "",
                "https://api.example.com/proxy/v1",
                "https://api.example.com/proxy/v1/messages",
            ),
            (
                "custom-embedding-emb",
                "",
                "https://api.example.com/proxy/v1",
                "https://api.example.com/proxy/v1/chat/completions",
            ),
            (
                "openai-compatible-chat-amd",
                "chat",
                "https://api.example.com/radeon/api/v1/chat/completions",
                "https://api.example.com/radeon/api/v1/chat/completions",
            ),
            (
                "anthropic-compatible-acme",
                "",
                "https://api.example.com/proxy/v1/messages",
                "https://api.example.com/proxy/v1/messages",
            ),
            (
                "openai-compatible-chat-amd",
                "chat",
                "https://api.example.com/v1/completions",
                "https://api.example.com/v1/completions",
            ),
            (
                "openai-compatible-chat-amd",
                "chat",
                "https://api.example.com/v1/chat",
                "https://api.example.com/v1/chat",
            ),
            (
                "openai-compatible-chat-ollama",
                "chat",
                "http://192.168.1.10:11434/api/chat",
                "http://192.168.1.10:11434/api/chat",
            ),
            (
                "openai-compatible-chat-ollama",
                "chat",
                "http://192.168.1.10:11434/api/generate",
                "http://192.168.1.10:11434/api/generate",
            ),
            (
                "openai-compatible-responses-acme",
                "",
                "https://api.example.com/api/v1",
                "https://api.example.com/api/v1/responses",
            ),
            (
                "ollama-local",
                "",
                "http://192.168.1.10:11434",
                "http://192.168.1.10:11434/v1/chat/completions",
            ),
        ];
        for (provider, api_type, base, want) in cases {
            assert_eq!(
                compatible_node_lane_url(provider, api_type, base),
                want,
                "{provider} {api_type} {base}"
            );
        }
    }

    // go: internal/providers/compatible_nodes_test.go::TestCompatibleNodeWiresStayCoherent
    #[test]
    fn compatible_node_wires_declare_lane_and_format() {
        assert!(!NODE_WIRES.is_empty());
        for wire in NODE_WIRES {
            assert!(wire.lane.is_empty() || wire.lane.starts_with('/'), "{}: {}", wire.node_type, wire.lane);
            assert_eq!(wire.lane == "/messages", wire.format == Some(ProviderFormat::Claude), "{}: lane/format mismatch", wire.node_type);
            let provider = format!("{}-e2e", wire.node_type);
            assert!(is_compatible_node_provider(&provider), "{provider}");
            assert_eq!(compatible_node_format(&provider), wire.format);
            assert_eq!(compatible_node_lane(&provider, ""), wire.lane);
            let responses = compatible_node_lane(&provider, "responses");
            if wire.format.is_none() {
                assert_eq!(responses, "/responses", "{provider}");
            } else {
                assert_eq!(responses, wire.lane, "a format-declared wire is fixed");
            }
        }
        assert!(!is_compatible_node_provider("gemini-compatible-e2e"));
        assert_eq!(compatible_node_format("gemini-compatible-e2e"), None);
    }
}
