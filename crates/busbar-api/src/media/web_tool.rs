use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, Method, Request},
    response::Response,
};
use serde_json::{Value, json};

use crate::ApiState;

pub(crate) async fn run_search(
    state: &ApiState,
    key: Option<&busbar_db::repo::ApiKey>,
    query: &str,
) -> Result<String, String> {
    let query = query.trim();
    if query.is_empty() {
        return Err("web search: empty query".into());
    }
    let model = super::search::default_combo(state, "search-combo", "webSearch", "tavily/search");
    run(
        state,
        key,
        "/v1/search",
        &model,
        json!({"query":query,"max_results":5}),
    )
    .await
}

pub(crate) async fn run_fetch(
    state: &ApiState,
    key: Option<&busbar_db::repo::ApiKey>,
    target: &str,
) -> Result<String, String> {
    let target = target.trim();
    if target.is_empty() {
        return Err("web fetch: empty url".into());
    }
    let model = super::search::default_combo(state, "fetch-combo", "webFetch", "jina-reader");
    run(
        state,
        key,
        "/v1/web/fetch",
        &model,
        json!({"url":target,"format":"markdown"}),
    )
    .await
}

async fn run(
    state: &ApiState,
    key: Option<&busbar_db::repo::ApiKey>,
    endpoint: &str,
    model: &str,
    payload: Value,
) -> Result<String, String> {
    let mut payload = payload;
    if let Some(object) = payload.as_object_mut() {
        object.insert("model".into(), Value::String(model.to_owned()));
    }
    if endpoint == "/v1/web/fetch" {
        let target = payload
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default();
        super::forward::validate_target_url(target)
            .await
            .map_err(|error| format!("web fetch: {error}"))?;
    }
    let body = Bytes::from(
        serde_json::to_vec(&payload).map_err(|error| format!("web tool {endpoint}: {error}"))?,
    );
    let recorded = body.clone();
    let mut request = Request::builder()
        .method(Method::POST)
        .uri(format!("http://gateway.internal{endpoint}"))
        .header("content-type", "application/json")
        .body(Body::from(body))
        .map_err(|error| format!("web tool {endpoint}: {error}"))?;
    // The forwarder gates and scopes on this, exactly as for the caller's own `/v1/search`.
    if let Some(key) = key {
        request
            .extensions_mut()
            .insert(busbar_auth::AuthenticatedApiKey(key.clone()));
    }
    let kind = if endpoint == "/v1/search" { "webSearch" } else { "webFetch" };
    let response = super::forward::forward_request(
        state,
        request,
        kind,
        |_, config| {
            let url = if endpoint == "/v1/search" {
                config.search_url?
            } else {
                config.fetch_url?
            };
            let method = if endpoint == "/v1/search" {
                config.search_method
            } else {
                config.fetch_method
            };
            Some((
                std::borrow::Cow::Borrowed(url),
                if method == Some(busbar_providers::registry::HttpMethod::Get) {
                    "GET"
                } else {
                    "POST"
                },
            ))
        },
    );
    let response = super::meter::record(
        state,
        key,
        &HeaderMap::new(),
        endpoint.to_owned(),
        kind,
        &recorded,
        response,
    )
    .await;
    collect_tool_response(endpoint, response).await
}

async fn collect_tool_response(endpoint: &str, response: Response) -> Result<String, String> {
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 10 * 1024 * 1024)
        .await
        .map_err(|_| format!("web tool {endpoint}: response read failed"))?;
    let output = String::from_utf8_lossy(&body).into_owned();
    if !status.is_success() {
        let truncated = output.chars().take(300).collect::<String>();
        return Err(format!(
            "web tool {endpoint}: status {}: {truncated}",
            status.as_u16()
        ));
    }
    if output.trim().is_empty() {
        return Err(format!("web tool {endpoint}: empty result"));
    }
    Ok(output)
}

/// The gateway's own search and fetch lanes for the OpenCode hosted-web loop (Go `chatH.WebSearch`
/// / `WebFetch` in `router_routes.go`).
struct GatewayWebTools(ApiState);

impl GatewayWebTools {
    /// The key of the request this tool call serves. A call with no request behind it (none
    /// reaches here today) runs as the operator; a key that cannot be read refuses the call.
    fn caller(&self) -> Result<Option<busbar_db::repo::ApiKey>, String> {
        let Some(id) = busbar_chat::request_key::current_key_id() else {
            return Ok(None);
        };
        match self.0.repo.get_api_key_by_id(&id) {
            Ok(Some(key)) => Ok(Some(key)),
            _ => Err("web tool: the request's API key is unavailable".into()),
        }
    }
}

#[async_trait::async_trait]
impl busbar_executor::WebTools for GatewayWebTools {
    async fn search(&self, query: &str) -> Result<String, String> {
        let key = self.caller()?;
        run_search(&self.0.scoped(key.as_ref()), key.as_ref(), query).await
    }

    async fn fetch(&self, url: &str) -> Result<String, String> {
        let key = self.caller()?;
        run_fetch(&self.0.scoped(key.as_ref()), key.as_ref(), url).await
    }

    async fn call(&self, endpoint: &'static str, payload: Value) -> Result<String, String> {
        let key = self.caller()?;
        let model = payload
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        run(&self.0.scoped(key.as_ref()), key.as_ref(), endpoint, &model, payload).await
    }
}

/// Wires the hosted-web loop to the gateway's media lanes; call once at startup.
pub fn install_web_tools(state: ApiState) {
    busbar_executor::set_web_tools(Some(std::sync::Arc::new(GatewayWebTools(state))));
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{Router, extract::Request, routing::post};
    use busbar_executor::WebTools;

    use super::GatewayWebTools;
    use crate::media::test_support::{seed_connection, serve, state};

    // go: internal/handlers/media/web_tool.go::RunWebSearch (hosted-web loop reaches the search lane in-process)
    #[tokio::test]
    async fn hosted_web_search_runs_the_search_lane_against_the_upstream() {
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let record = seen.clone();
        let upstream = Router::new().fallback(post(move |request: Request| {
            let record = record.clone();
            async move {
                let bytes = axum::body::to_bytes(request.into_body(), 1 << 20)
                    .await
                    .unwrap();
                record
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&bytes).into_owned());
                axum::Json(
                    serde_json::json!({"results":[{"title":"Rust","url":"https://rust-lang.org"}]}),
                )
            }
        }));
        let address = serve(upstream).await;
        let (_dir, state) = state();
        seed_connection(
            &state,
            "tavily-1",
            "tavily",
            "apikey",
            1,
            serde_json::json!({"apiKey":"tvly-test","baseUrl":format!("http://{address}"),"allowPrivateNetworking":true}),
        );
        let tools = GatewayWebTools(state);

        let output = tools.search("  rust language ").await.unwrap();

        assert!(output.contains("rust-lang.org"), "{output}");
        {
            let bodies = seen.lock().unwrap();
            assert_eq!(bodies.len(), 1);
            assert!(bodies[0].contains("rust language"), "{}", bodies[0]);
        }
        assert_eq!(
            tools.search("   ").await.unwrap_err(),
            "web search: empty query"
        );
        assert_eq!(tools.fetch("").await.unwrap_err(), "web fetch: empty url");
    }

    #[tokio::test]
    async fn a_redirected_search_obeys_the_callers_model_list() {
        let (_dir, state) = state();
        seed_connection(&state, "tavily-acl", "tavily", "apikey", 1, serde_json::json!({"apiKey":"tvly-test"}));
        state
            .repo
            .create_api_key(busbar_db::repo::CreateApiKeyParams {
                id: "acl".into(),
                key: "test-api-key".into(),
                name: None,
                machine_id: None,
                key_display: None,
                token_quota: 0,
                context_limit: 0,
            })
            .unwrap();
        let mut key = state.repo.get_api_key_by_id("acl").unwrap().unwrap();
        key.extra.insert("accessRestricted".into(), serde_json::json!(1));
        key.extra.insert("accessAllow".into(), serde_json::json!(r#"["openai/gpt-4o"]"#));
        let refused = super::run(
            &state,
            Some(&key),
            "/v1/search",
            "tavily/search",
            serde_json::json!({"query":"rust"}),
        )
        .await
        .unwrap_err();
        assert!(refused.contains("status 403"), "{refused}");
    }
}
