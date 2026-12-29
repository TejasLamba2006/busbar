//! What an address without a route answers.

#[path = "it/common.rs"]
mod common;

use axum::http::Method;
use common::Env;

#[tokio::test]
async fn an_unknown_api_address_is_a_json_404() {
    let env = Env::new();
    for (method, path) in [
        (Method::POST, "/v1/moderations"),
        (Method::GET, "/v1/responses/resp_1"),
        (Method::GET, "/api/no-such-route"),
        (Method::POST, "/moderations"),
    ] {
        let reply = env.req(method.clone(), path).api_key(&env.api_key).send().await;
        assert_eq!(reply.status, 404, "{method} {path}: {}", reply.text());
        assert_eq!(reply.json()["error"]["code"], "unknown_url", "{method} {path}");
    }
    assert_ne!(env.get("/dashboard/usage").await.status, 404, "the dashboard's own pages stay");
}
