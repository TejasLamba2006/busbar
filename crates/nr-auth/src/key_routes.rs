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

#[cfg(test)]
mod tests {
    use super::enforces_key_rules as listed;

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
            "/models/a/b",
        ] {
            assert!(listed(open), "{open}");
        }
        for closed in [
            "/files",
            "/v1/files/f/content",
            "/batches/b/cancel",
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
