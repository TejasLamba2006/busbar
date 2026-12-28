//! Free-lane upstream sessions (Go `opencode_session.go`).
//!
//! The free tier accounts its quota per `x-opencode-session`. A client that sends a native
//! `ses_` session owns that conversation and is never rotated behind its back; every other hint
//! is quoted under a router-minted stable session, so one upstream session serves one client
//! conversation AND a spent one can be rotated (#5559).

use sha2::{Digest as _, Sha256};

use super::opencode::identity::{
    expire_stable_session, is_canonical_session, rotate_project, stable_session_id,
};

/// The request facts a session decision reads (Go `*Request`).
#[derive(Clone, Copy, Default)]
pub(crate) struct SessionReq<'a> {
    pub session_id: &'a str,
    pub connection_id: &'a str,
    pub proxy_url: Option<&'a str>,
}

/// Go `opencodeProxyFrom`: the proxy the request's egress is bound to, without a trailing slash.
/// The stealth client does not use the ambient transport, so an operator's proxy has to be
/// carried across explicitly or it is silently bypassed on the free lane.
pub(crate) fn proxy_from(proxy_url: Option<&str>) -> String {
    proxy_url
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_owned()
}

/// Longest client-supplied session id kept verbatim in a stable-session cache key (UUIDs are 36).
const MAX_CLIENT_SESSION_KEY_BYTES: usize = 64;

/// Go `boundClientSessionKey`: the id is a raw header value retained for the whole cache TTL, so
/// an unbounded one would let a single request pin arbitrary heap (#1559); longer ids collapse
/// to their sha256 hex digest.
pub(crate) fn bound_client_session_key(session_id: &str) -> String {
    if session_id.len() <= MAX_CLIENT_SESSION_KEY_BYTES {
        return session_id.to_owned();
    }
    hex::encode(Sha256::digest(session_id.as_bytes()))
}

/// Go `opencodeStableSessionKey`: the stable-session key a free-lane request resolves to, or
/// `""` when the session belongs entirely to the client (a keyed lane, or a native `ses_` id).
/// A non-empty key marks a session the router owns and may rotate after a 429. Proxy scope keeps
/// egress IPs independent.
pub(crate) fn stable_key(req: &SessionReq<'_>, free: bool) -> String {
    if !free {
        return String::new();
    }
    let mut key = if req.session_id.is_empty() {
        if req.connection_id.is_empty() {
            "opencode:default".to_owned()
        } else {
            format!("opencode:conn:{}", req.connection_id)
        }
    } else if is_canonical_session(req.session_id) {
        return String::new();
    } else {
        format!(
            "opencode:client:{}",
            bound_client_session_key(req.session_id)
        )
    };
    let proxy = proxy_from(req.proxy_url);
    if !proxy.is_empty() {
        key.push_str(":proxy:");
        key.push_str(&proxy);
    }
    key
}

/// Go `opencodeSessionHint`: the upstream session a free-lane request travels with. Keyed lanes
/// keep their per-request behaviour (quota is accounted per key, not per session).
pub(crate) fn hint(req: &SessionReq<'_>, free: bool) -> String {
    if !free {
        return String::new();
    }
    if !req.session_id.is_empty() && is_canonical_session(req.session_id) {
        return req.session_id.to_owned();
    }
    stable_session_id(&stable_key(req, free))
}

pub(crate) type Hook<'a> = Box<dyn Fn() + Send + Sync + 'a>;

/// Go `rotateOpencodeStableSession`: expires the session that just failed and installs a fresh
/// one. The expiry is conditional on `failed`, so a rotation that loses a race against an
/// already-rotated request keeps the newer session and its fresh budget.
pub(crate) fn rotate_stable_session<'a>(
    stable_key: String,
    failed: String,
    install: impl Fn(String) + Send + Sync + 'a,
) -> Option<Hook<'a>> {
    if stable_key.is_empty() {
        return None;
    }
    Some(Box::new(move || {
        expire_stable_session(&stable_key, &failed);
        let fresh = stable_session_id(&stable_key);
        if fresh != failed {
            // The gate counts free quota per project too: a fresh session on the spent
            // project is refused again.
            rotate_project(&failed, &fresh);
            install(fresh);
        }
    }))
}

/// Go `opencodeSessionRotation`: the rotation hook for every router-owned session, including a
/// brand-new one (a first request answering 429 is replayed once on a fresh session). Client-
/// supplied native ids and keyed lanes stay client-owned and get none.
pub(crate) fn rotation<'a>(
    req: &SessionReq<'_>,
    free: bool,
    failed: &str,
    install: impl Fn(String) + Send + Sync + 'a,
) -> Option<Hook<'a>> {
    rotate_stable_session(stable_key(req, free), failed.to_owned(), install)
}

/// Go `forgetOpencodeStableSession`: drops the stable session a failed request traveled on so
/// the next request mints a fresh one. A client-owned session or keyed lane yields no hook.
pub(crate) fn forget<'a>(req: &SessionReq<'_>, free: bool, failed: &str) -> Option<Hook<'a>> {
    let key = stable_key(req, free);
    if key.is_empty() {
        return None;
    }
    let failed = failed.to_owned();
    Some(Box::new(move || {
        expire_stable_session(&key, &failed);
    }))
}

#[cfg(test)]
mod project_tests {
    use busbar_core::ClientFormat;
    use busbar_providers::registry::ProviderFormat;
    use serde_json::json;

    use crate::{
        Executor,
        go_tests::{
            exec::{drain, exec},
            support::{Reply, mock},
        },
        providers::opencode::OpenCodeExecutor,
    };

    #[tokio::test]
    async fn a_spent_free_bucket_is_replayed_on_a_fresh_session_and_project() {
        let upstream = mock(|hit, _| {
            if hit == 1 {
                return Reply::new(429, r#"{"type":"error","error":{"type":"FreeUsageLimitError","message":"Rate limit exceeded"}}"#)
                    .header("content-type", "application/json");
            }
            Reply::new(200, "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n")
                .header("content-type", "text/event-stream")
        })
        .await;
        let mut request = exec(
            "opencode",
            "glm-5.3-flash-free",
            &upstream.url,
            ProviderFormat::OpenAi,
            ClientFormat::Chat,
            json!({"model":"glm-5.3-flash-free","messages":[{"role":"user","content":"hi"}]}),
            true,
        );
        request.connection_id = "project-rotation".into();
        let response = OpenCodeExecutor.execute(request).await.expect("replayed");
        let (reply, _) = drain(response).await;
        assert!(reply.contains("ok"), "{reply}");
        let sent = upstream.requests();
        assert_eq!(sent.len(), 2);
        for name in ["x-opencode-session", "x-opencode-project"] {
            assert_ne!(sent[0].headers[name], sent[1].headers[name], "{name} was reused");
        }
    }
}
