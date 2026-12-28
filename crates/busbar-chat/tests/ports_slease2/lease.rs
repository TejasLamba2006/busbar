//! Exclusive connection leases through the chat route (Go `exclusive_lease.go`).

use std::sync::Arc;

use axum::{
    Extension, Router,
    body::Body,
    http::{HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use futures::StreamExt;
use busbar_auth::AuthenticatedApiKey;
use busbar_chat::lanes::lease;
use busbar_db::repo::CreateApiKeyParams;
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tower::ServiceExt;

use crate::common::{Fixture, fixture};

/// An upstream whose streamed answers stay open until the gate opens; every request records the
/// credential it arrived with, which names the account that served it.
struct Hold {
    url: String,
    gate: Arc<Semaphore>,
    accounts: Arc<Mutex<Vec<String>>>,
}

impl Hold {
    fn open(&self) {
        self.gate.add_permits(1000);
    }
    fn served_by(&self) -> Vec<String> {
        self.accounts.lock().clone()
    }
}

async fn hold() -> Hold {
    let gate = Arc::new(Semaphore::new(0));
    let accounts = Arc::new(Mutex::new(Vec::new()));
    let (g, a) = (gate.clone(), accounts.clone());
    let app = Router::new().fallback(move |request: Request<Body>| {
        let (g, a) = (g.clone(), a.clone());
        async move {
            a.lock().push(
                request
                    .headers()
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .trim_start_matches("Bearer sk-")
                    .to_owned(),
            );
            let body = axum::body::to_bytes(request.into_body(), 1 << 20)
                .await
                .unwrap_or_default();
            let streamed = serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|value| value["stream"].as_bool())
                .unwrap_or(false);
            if !streamed {
                return (
                    [("content-type", "application/json")],
                    json!({"id":"c","object":"chat.completion","model":"m","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}).to_string(),
                )
                    .into_response();
            }
            let stream = async_stream::stream! {
                yield Ok::<Bytes, std::convert::Infallible>(Bytes::from_static(
                    b"data: {\"choices\":[{\"delta\":{\"content\":\"he\"}}]}\n\n",
                ));
                let _ = g.acquire().await;
                yield Ok(Bytes::from_static(
                    b"data: {\"choices\":[{\"delta\":{\"content\":\"llo\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n",
                ));
            };
            Response::builder()
                .header("content-type", "text/event-stream")
                .body(Body::from_stream(stream))
                .expect("response")
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("hold upstream") });
    Hold { url, gate, accounts }
}

fn owner(letter: char) -> String {
    format!("vlo_{}", letter.to_string().repeat(43))
}

/// A key as the auth middleware leaves it on the request; `metadata` is the row's JSON text.
fn app_for(f: &Fixture, id: &str, metadata: Option<Value>) -> Router {
    f.repo
        .create_api_key(CreateApiKeyParams {
            id: id.into(),
            key: format!("sk-key-{id}-0123456789"),
            name: Some(id.into()),
            machine_id: Some("m".into()),
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("create key");
    if let Some(metadata) = metadata {
        f.repo.set_api_key_metadata(id, &metadata.to_string()).expect("metadata");
    }
    let key = f.repo.get_api_key_by_id(id).expect("read").expect("row");
    f.app().layer(Extension(AuthenticatedApiKey(key)))
}

fn leasing(allowed: &[&str]) -> Option<Value> {
    Some(json!({"scopes":["lease:exclusive"],"allowedConnections":allowed}))
}

async fn post(
    app: &Router,
    stream: bool,
    headers: &[(&str, &str)],
) -> Response {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/chat/completions")
        .header("content-type", "application/json");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let body = json!({"model":"openai/gpt-4o","stream":stream,"messages":[{"role":"user","content":"hi"}]});
    app.clone()
        .oneshot(builder.body(Body::from(body.to_string())).expect("request"))
        .await
        .expect("route")
}

fn lease_headers<'a>(owner: &'a str, generation: Option<&'a str>) -> Vec<(&'a str, &'a str)> {
    let mut headers = vec![(lease::OWNER_HEADER, owner)];
    if let Some(generation) = generation {
        headers.push((lease::GENERATION_HEADER, generation));
    }
    headers
}

async fn read(response: Response) -> (StatusCode, HeaderMap, Value, String) {
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 24).await.unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    (parts.status, parts.headers, serde_json::from_str(&text).unwrap_or(Value::Null), text)
}

// go: internal/handlers/chat/exclusive_lease_test.go::TestExclusiveLease_UnmanagedTrafficSkipsLeasedConnection
#[tokio::test]
async fn a_second_session_gets_the_other_account_and_a_third_is_told_to_wait() {
    let up = hold().await;
    let f = fixture();
    f.upstream_conn("openai", "ls1-a", 1, &up.url);
    f.upstream_conn("openai", "ls1-b", 2, &up.url);
    let app = app_for(&f, "ls1", leasing(&["ls1-a", "ls1-b"]));
    let (o1, o2, o3) = (owner('a'), owner('b'), owner('c'));

    let first = post(&app, true, &lease_headers(&o1, None)).await;
    assert_eq!(first.status(), 200);
    // Unmanaged traffic rotates past the leased account to the free one.
    let (status, _, _, text) = read(post(&app, false, &[]).await).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(up.served_by(), ["ls1-a", "ls1-b"], "unmanaged traffic took the free account");
    let second = post(&app, true, &lease_headers(&o2, None)).await;
    assert_eq!(second.status(), 200);
    assert_eq!(up.served_by(), ["ls1-a", "ls1-b", "ls1-b"], "each session got its own account");

    // Every account is leased: the third session and unmanaged traffic both wait.
    for headers in [lease_headers(&o3, None), vec![]] {
        let (status, headers, body, text) = read(post(&app, false, &headers).await).await;
        assert_eq!(status, 429, "{text}");
        assert_eq!(body["error"]["code"], "LEASE_CAPACITY_UNAVAILABLE", "{text}");
        let wait: u64 = headers["retry-after"].to_str().unwrap().parse().expect("seconds");
        assert!((1..=120).contains(&wait), "retry-after {wait}");
    }
    assert_eq!(up.served_by().len(), 3, "a refused request never reached an upstream");

    // A pin on a leased account refuses as well.
    let (status, _, body, text) = read(post(&app, false, &[("x-connection-id", "ls1-a")]).await).await;
    assert_eq!(status, 409, "{text}");
    assert_eq!(body["error"]["code"], "LEASE_CAPACITY_UNAVAILABLE");
    assert!(body["error"]["message"].as_str().unwrap().contains("exclusively leased"), "{text}");

    // The first stream ends: its account is free for unmanaged traffic again, the other stays leased.
    up.open();
    read(first).await;
    let (status, _, _, text) = read(post(&app, false, &[]).await).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(up.served_by().last().map(String::as_str), Some("ls1-a"));
    assert!(lease::holder_of("ls1-b").is_some());
    read(second).await;
    assert!(lease::holder_of("ls1-b").is_none());
}

// go: internal/handlers/chat/exclusive_lease_test.go::TestExclusiveLease_OwnerSticksAndFence
#[tokio::test]
async fn a_fenced_request_keeps_its_account_and_a_stale_fence_is_refused() {
    let up = hold().await;
    let f = fixture();
    f.upstream_conn("openai", "ls2-a", 1, &up.url);
    f.upstream_conn("openai", "ls2-b", 2, &up.url);
    let app = app_for(&f, "ls2", leasing(&["ls2-a", "ls2-b"]));
    let who = owner('d');

    let held = post(&app, true, &lease_headers(&who, None)).await;
    assert_eq!(held.status(), 200);
    assert_eq!(up.served_by(), ["ls2-a"]);
    let generation = lease::active_for(&who).expect("lease held").generation.to_string();

    // Same owner again: the lease pins to the same connection.
    let again = post(&app, true, &lease_headers(&who, None)).await;
    assert_eq!(again.status(), 200);
    assert_eq!(up.served_by(), ["ls2-a", "ls2-a"], "the owner moved: the lease must stick");

    // Request mode with the right generation stays pinned.
    let fenced = post(&app, true, &lease_headers(&who, Some(&generation))).await;
    assert_eq!(fenced.status(), 200);
    assert_eq!(up.served_by(), ["ls2-a", "ls2-a", "ls2-a"], "the fenced request left its account");

    // Request mode without a lease: 409 LEASE_REQUIRED.
    let (status, _, body, _) = read(post(&app, false, &lease_headers(&owner('e'), Some("1"))).await).await;
    assert_eq!((status.as_u16(), body["error"]["code"].as_str()), (409, Some("LEASE_REQUIRED")));

    // Request mode with a stale generation: 409 LEASE_FENCE_STALE.
    let stale = (generation.parse::<u64>().unwrap() + 98).to_string();
    let (status, _, body, _) = read(post(&app, false, &lease_headers(&who, Some(&stale))).await).await;
    assert_eq!((status.as_u16(), body["error"]["code"].as_str()), (409, Some("LEASE_FENCE_STALE")));
    assert!(lease::holder_of("ls2-a").is_some(), "a refused fence leaves the lease alone");

    // Request mode pinned at another connection: 409 LEASE_CONNECTION_MISMATCH.
    let mut headers = lease_headers(&who, Some(&generation));
    headers.push(("x-connection-id", "ls2-b"));
    let (status, _, body, _) = read(post(&app, false, &headers).await).await;
    assert_eq!((status.as_u16(), body["error"]["code"].as_str()), (409, Some("LEASE_CONNECTION_MISMATCH")));
    assert_eq!(up.served_by().len(), 3, "a refused request never reached an upstream");

    // Releasing at request end frees the connection for unmanaged traffic.
    up.open();
    for response in [held, again, fenced] {
        read(response).await;
    }
    assert!(lease::holder_of("ls2-a").is_none());
    let (status, _, _, text) = read(post(&app, false, &[]).await).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(up.served_by().last().map(String::as_str), Some("ls2-a"), "ls2-a is free again");
}

#[tokio::test]
async fn a_fence_on_another_connection_is_a_mismatch() {
    let up = hold().await;
    let f = fixture();
    f.upstream_conn("openai", "ls3-a", 1, &up.url);
    f.upstream_conn("openai", "ls3-b", 2, &up.url);
    let app = app_for(&f, "ls3", leasing(&["ls3-a", "ls3-b"]));
    let who = owner('f');
    let held = post(&app, true, &lease_headers(&who, None)).await;
    let generation = lease::active_for(&who).expect("lease").generation.to_string();
    let mut headers = lease_headers(&who, Some(&generation));
    headers.push(("x-connection-id", "ls3-b"));
    let (status, _, body, _) = read(post(&app, false, &headers).await).await;
    assert_eq!((status.as_u16(), body["error"]["code"].as_str()), (409, Some("LEASE_CONNECTION_MISMATCH")));
    up.open();
    read(held).await;
}

#[tokio::test]
async fn the_lease_ends_with_the_stream_and_with_a_client_hang_up() {
    let up = hold().await;
    let f = fixture();
    f.upstream_conn("openai", "ls4-a", 1, &up.url);
    let app = app_for(&f, "ls4", leasing(&["ls4-a"]));

    // Hang-up after the first chunk.
    let response = post(&app, true, &lease_headers(&owner('g'), None)).await;
    assert_eq!(response.status(), 200);
    assert!(lease::holder_of("ls4-a").is_some());
    let mut body = response.into_body().into_data_stream();
    let first = body.next().await.expect("first chunk").expect("chunk");
    assert!(String::from_utf8_lossy(&first).contains("he"));
    assert!(lease::holder_of("ls4-a").is_some(), "mid-stream the lease is held");
    drop(body);
    assert!(lease::holder_of("ls4-a").is_none(), "a hang-up releases the account");

    // Hang-up before any byte was read.
    let response = post(&app, true, &lease_headers(&owner('h'), None)).await;
    assert_eq!(response.status(), 200, "the account is free for the next session");
    assert!(lease::holder_of("ls4-a").is_some());
    drop(response);
    assert!(lease::holder_of("ls4-a").is_none());

    // A stream that runs to its end.
    up.open();
    let response = post(&app, true, &lease_headers(&owner('i'), None)).await;
    assert_eq!(response.status(), 200);
    read(response).await;
    assert!(lease::holder_of("ls4-a").is_none(), "the end of the stream releases the account");

    // A buffered answer releases before the client sees the body.
    let (status, ..) = read(post(&app, false, &lease_headers(&owner('j'), None)).await).await;
    assert_eq!(status, 200);
    assert!(lease::holder_of("ls4-a").is_none());
}

#[tokio::test]
async fn a_request_without_the_lease_header_behaves_as_before() {
    let up = hold().await;
    let f = fixture();
    f.upstream_conn("openai", "ls5-a", 1, &up.url);
    let scoped = app_for(&f, "ls5s", leasing(&["ls5-a"]));
    let plain = app_for(&f, "ls5p", None);

    let (status, _, _, text) = read(post(&scoped, false, &[]).await).await;
    assert_eq!(status, 200, "{text}");
    // Lease headers on a key without the scope are ignored, whatever they contain.
    let (status, _, _, text) = read(post(&plain, false, &lease_headers("garbage", Some("zero"))).await).await;
    assert_eq!(status, 200, "{text}");
    assert!(lease::holder_of("ls5-a").is_none(), "nothing was leased");
    assert_eq!(up.served_by(), ["ls5-a", "ls5-a"]);

    // Two unmanaged streams share the account.
    let one = post(&scoped, true, &[]).await;
    let two = post(&scoped, true, &[]).await;
    assert_eq!((one.status().as_u16(), two.status().as_u16()), (200, 200));
    up.open();
    read(one).await;
    read(two).await;
}

// go: internal/handlers/chat/exclusive_lease_test.go::TestExclusiveLease_KeyScopes
#[tokio::test]
async fn lease_headers_are_validated_at_the_entry() {
    let up = hold().await;
    let f = fixture();
    f.upstream_conn("openai", "ls6-a", 1, &up.url);
    let scoped = app_for(&f, "ls6s", leasing(&["ls6-a"]));
    let no_list = app_for(&f, "ls6n", Some(json!({"scopes":["lease:exclusive"]})));
    let narrow = app_for(&f, "ls6w", leasing(&["somewhere-else"]));
    let good = owner('k');

    let refuse = |body: Value, code: &str, kind: &str| {
        assert_eq!(body["error"]["code"], code, "{body}");
        assert_eq!(body["error"]["type"], kind, "{body}");
    };
    let (status, _, body, _) = read(post(&no_list, false, &lease_headers(&good, None)).await).await;
    assert_eq!(status, 403);
    refuse(body, "LEASE_KEY_CONFIGURATION_INVALID", "permission_error");
    let (status, _, body, _) = read(post(&scoped, false, &[(lease::GENERATION_HEADER, "1")]).await).await;
    assert_eq!(status, 400);
    refuse(body, "LEASE_CONTEXT_REQUIRED", "invalid_request_error");
    let (status, _, body, _) = read(post(&scoped, false, &lease_headers("vlo_short", None)).await).await;
    assert_eq!(status, 400);
    refuse(body, "LEASE_CONTEXT_INVALID", "invalid_request_error");
    for generation in ["0", "+1", "01", "1.5"] {
        let (status, _, body, _) = read(post(&scoped, false, &lease_headers(&good, Some(generation))).await).await;
        assert_eq!(status, 400, "generation {generation}");
        refuse(body, "LEASE_CONTEXT_INVALID", "invalid_request_error");
    }
    // A connection outside the key's allowlist is refused, and never reaches the upstream.
    let hits = up.served_by().len();
    let (status, _, body, _) = read(post(&narrow, false, &lease_headers(&good, None)).await).await;
    assert_eq!((status.as_u16(), body["error"]["code"].as_str()), (403, Some("LEASE_CONNECTION_NOT_ALLOWED")));
    assert_eq!(up.served_by().len(), hits);
    // A lease on a pinned connection outside the allowlist is refused the same way.
    let pinned = app_for(&f, "ls6p", leasing(&["somewhere-else"]));
    let mut headers = lease_headers(&good, None);
    headers.push(("x-connection-id", "ls6-a"));
    let (status, _, body, text) = read(post(&pinned, false, &headers).await).await;
    assert_eq!((status.as_u16(), body["error"]["code"].as_str()), (403, Some("LEASE_CONNECTION_NOT_ALLOWED")), "{text}");
    assert_eq!(up.served_by().len(), hits);
    assert!(lease::holder_of("ls6-a").is_none());
}
