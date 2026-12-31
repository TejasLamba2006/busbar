//! The engine routes a key with Busbar rules (a model list or a client account) may call: only
//! those that apply both rules. Every other route, including one added later, is closed to such a
//! key until it is listed here.

/// Whether the route at `path` (with or without its `/v1` prefix) enforces the model list and the
/// client account of the calling key.
pub fn enforces_key_rules(path: &str) -> bool {
    let mut path = path;
    while let Some(rest) = path.strip_prefix("/v1").filter(|rest| rest.starts_with('/')) {
        path = rest;
    }
    // Exact routes, one entry each; a route added under a listed prefix is not listed with it.
    if matches!(
        path,
        "/chat/completions"
            | "/api/chat"
            | "/messages"
            | "/messages/count_tokens"
            | "/responses"
            | "/responses/compact"
            | "/embeddings"
            | "/multimodal-embeddings"
            | "/rerank"
            | "/systemone"
            | "/search"
            | "/scrape"
            | "/web/fetch"
            | "/images/generations"
            | "/images/edits"
            | "/audio/speech"
            | "/audio/speech/stream"
            | "/audio/transcriptions/stream"
            | "/audio/transcriptions"
            | "/audio/translations"
            | "/audio/music"
            | "/audio/sound-generation"
            | "/audio/voices"
            | "/me/status"
            | "/me/sessions"
            | "/videos/generations"
            | "/videos/edits"
            | "/videos/extensions"
            | "/models"
            | "/models/info"
            | "/api/models"
            | "/api/models/info"
            | "/api/v1/models"
            | "/api/v1/models/info"
            | "/v1beta/models"
    ) {
        return true;
    }
    // They only say that this server does not run batches, which every caller may hear.
    if path == "/batches" || path.starts_with("/batches/") {
        return true;
    }
    // `/videos/{id}`: one segment.
    if path
        .strip_prefix("/videos/")
        .is_some_and(|id| !id.is_empty() && !id.contains('/'))
    {
        return true;
    }
    // Catch-all routes (`/models/{*model}` and its aliases, `/v1beta/models/{*suffix}`). The
    // catalog sync is a separate operator route under the same prefix.
    path != "/api/models/catalog-sync"
        && ["/models/", "/api/models/", "/api/v1/models/", "/v1beta/models/"]
            .iter()
            .any(|prefix| path.len() > prefix.len() && path.starts_with(prefix))
}

/// Engine routes that show or change what belongs to the whole gateway, whoever calls. Keys are
/// given to other people, so no key may call them.
pub fn is_operator_route(path: &str) -> bool {
    let mut path = path;
    while let Some(rest) = path.strip_prefix("/v1").filter(|rest| rest.starts_with('/')) {
        path = rest;
    }
    path == "/api/models/catalog-sync"
        || ["/usage", "/files", "/headroom", "/mcp", "/cli-tools", "/api/modality-bridge"]
            .iter()
            .any(|prefix| path.strip_prefix(prefix).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
}

#[cfg(test)]
mod tests {
    use super::{enforces_key_rules as listed, is_operator_route};

    #[test]
    fn operator_routes_are_the_gateway_wide_ones() {
        for path in ["/usage/stats", "/v1/usage/stream", "/v1/files/x/content", "/files", "/mcp", "/headroom/stop", "/api/models/catalog-sync"] {
            assert!(is_operator_route(path), "{path}");
            assert!(!listed(path), "{path}");
        }
        for path in ["/v1/chat/completions", "/v1/models", "/api/tags", "/me/status", "/filesystem", "/v1/messages"] {
            assert!(!is_operator_route(path), "{path}");
        }
    }

    #[test]
    fn only_listed_routes_are_open_and_the_v1_prefix_changes_nothing() {
        for open in [
            "/chat/completions",
            "/v1/chat/completions",
            "/v1/v1/messages",
            "/v1beta/models/x:generateContent",
            "/models/info",
            "/api/v1/models/a/b",
            "/videos/job-1",
            "/videos/generations",
            "/v1/batches",
            "/batches/b/cancel",
            "/models/a/b",
        ] {
            assert!(listed(open), "{open}");
        }
        for closed in [
            "/files",
            "/v1/files/f/content",
            "/mcp",
            "/usage/stats",
            "/headroom/start",
            "/cli-tools/all-statuses",
            "/api/tags",
            "/tags",
            "/api/models/catalog-sync",
            "/api/modality-bridge/video/extract",
            "/chat/completions/x",
            "/v1betax",
            "/videos",
            "/videos/job-1/extra",
            "/videos/",
            "/models/",
            "/v1beta/models/",
            "/modelsx",
            "",
        ] {
            assert!(!listed(closed), "{closed}");
        }
    }
}
