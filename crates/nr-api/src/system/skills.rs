use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
};

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct FeaturedSkill {
    name: &'static str,
    repo: &'static str,
    why: &'static str,
    install: &'static str,
}
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

type SkillCache = HashMap<String, (Instant, Vec<SkillSearchResult>)>;

static CACHE: LazyLock<Mutex<SkillCache>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

use crate::ApiState;

#[derive(Deserialize)]
struct SearchQuery {
    q: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SkillSearchResult {
    name: String,
    full_name: String,
    description: Option<String>,
    url: String,
    stars: i64,
    owner: String,
    avatar: String,
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/skills/search", get(search))
        .route("/api/skills/featured", get(featured))
}

async fn search(
    State(state): State<ApiState>,
    Query(query): Query<SearchQuery>,
) -> axum::response::Response {
    answer_search(&state.http, &api_base(), query.q.as_deref()).await
}

async fn answer_search(
    client: &reqwest::Client,
    api_base: &str,
    query: Option<&str>,
) -> axum::response::Response {
    let query = query.unwrap_or_default().trim();
    if query.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"q is required"}))).into_response();
    }
    if query.len() > 64 {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"q must be at most 64 characters"}))).into_response();
    }
    match find_skills(client, query, api_base).await {
        Ok(results) => (StatusCode::OK, Json(json!({"query":query,"results":results}))).into_response(),
        Err(error) => (StatusCode::BAD_GATEWAY, Json(json!({"error":error}))).into_response(),
    }
}

fn api_base() -> String {
    std::env::var("GITHUB_API_MIRROR")
        .ok()
        .map(|mirror| mirror.trim().trim_end_matches('/').to_owned())
        .filter(|mirror| !mirror.is_empty())
        .unwrap_or_else(|| "https://api.github.com".to_owned())
}


async fn find_skills(
    client: &reqwest::Client,
    query: &str,
    api_base: &str,
) -> Result<Vec<SkillSearchResult>, String> {
    if let Some((fetched, results)) = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(query.to_ascii_lowercase().as_str())
        && fetched.elapsed() < Duration::from_secs(60)
    {
        return Ok(results.clone());
    }
    let response = client
        .get(format!(
            "{}/search/repositories?q={}&sort=stars&order=desc&per_page=20",
            api_base.trim_end_matches('/'),
            url::form_urlencoded::byte_serialize(format!("topic:agent-skills {query}").as_bytes())
                .collect::<String>()
        ))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "9router")
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|_| "skills search: github unreachable".to_owned())?;
    if response.status() == StatusCode::FORBIDDEN {
        return Err("github search rate limit reached — set GITHUB_TOKEN to raise it".into());
    }
    if response.status() != StatusCode::OK {
        return Err(format!("github search answered {}", response.status().as_u16()));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|_| "skills search: bad github payload".to_owned())?;
    if bytes.len() > 1_048_576 {
        return Err("skills search: bad github payload".into());
    }
    let payload = serde_json::from_slice::<serde_json::Value>(&bytes)
        .map_err(|_| "skills search: bad github payload".to_owned())?;
    let results = payload
        .get("items")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| SkillSearchResult {
            name: item
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            full_name: item
                .get("full_name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            description: item
                .get("description")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            url: item
                .get("html_url")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            stars: item
                .get("stargazers_count")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or_default(),
            owner: item
                .pointer("/owner/login")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            avatar: item
                .pointer("/owner/avatar_url")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        })
        .collect::<Vec<_>>();
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() >= 128 {
        cache.clear();
    }
    cache.insert(
        query.to_ascii_lowercase(),
        (Instant::now(), results.clone()),
    );
    Ok(results)
}


async fn featured() -> impl IntoResponse {
    const SKILLS: [FeaturedSkill; 8] = [
        FeaturedSkill {
            name: "Anthropic Official Skills",
            repo: "anthropics/skills",
            why: "Core & tool use",
            install: "claude skill add anthropics/skills",
        },
        FeaturedSkill {
            name: "REA (Reverse Engineer Anything)",
            repo: "morluto/rea",
            why: "Reverse engineering",
            install: "npx skills add morluto/rea",
        },
        FeaturedSkill {
            name: "Ponytail (Lazy Senior Dev)",
            repo: "DietrichGebert/ponytail",
            why: "Engineering & minimalism",
            install: "npx skills add DietrichGebert/ponytail",
        },
        FeaturedSkill {
            name: "Production Engineering Skills",
            repo: "addyosmani/agent-skills",
            why: "Architecture & testing",
            install: "npx skills add addyosmani/agent-skills",
        },
        FeaturedSkill {
            name: "Open Design Workspace",
            repo: "nexu-io/open-design",
            why: "Design & UI/UX",
            install: "npx skills add nexu-io/open-design",
        },
        FeaturedSkill {
            name: "Taste & Art Direction",
            repo: "Leonxlnx/taste-skill",
            why: "Design & taste",
            install: "npx skills add Leonxlnx/taste-skill",
        },
        FeaturedSkill {
            name: "Archify Diagrams",
            repo: "tt-a1i/archify",
            why: "Diagram & architecture",
            install: "npx skills add tt-a1i/archify",
        },
        FeaturedSkill {
            name: "Awesome Claude Skills",
            repo: "ComposioHQ/awesome-claude-skills",
            why: "Claude & tooling",
            install: "npx skills add ComposioHQ/awesome-claude-skills",
        },
    ];
    (StatusCode::OK, Json(json!({"skills":SKILLS})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    async fn answer(base: &str, query: &str) -> (StatusCode, serde_json::Value) {
        let response = answer_search(&reqwest::Client::new(), base, Some(query)).await;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null))
    }

    /// The searcher must restrict the query to the agent-skills topic, or the dashboard
    /// searches the whole of GitHub.
    fn assert_topic_filter(uri: &axum::http::Uri) {
        let q = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
            .find(|(key, _)| key == "q")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        assert!(q.contains("topic:agent-skills"), "search query {q:?} lacks the topic filter");
    }

    async fn server(
        handler: impl Fn(axum::http::Uri, Arc<AtomicUsize>) -> (StatusCode, &'static str)
        + Clone
        + Send
        + Sync
        + 'static,
    ) -> (String, Arc<AtomicUsize>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let app_hits = hits.clone();
        let app = Router::new().fallback(move |uri: axum::http::Uri| {
            let count = app_hits.clone();
            let handler = handler.clone();
            async move {
                assert_topic_filter(&uri);
                handler(uri, count)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, hits)
    }

    // go: internal/handlers/dashboard/skills_search_test.go::TestHandleSkillsSearchNormalizesHits
    #[tokio::test]
    async fn normalizes_hits() {
        let (base, _) = server(|_, _| (StatusCode::OK, r#"{"items":[{"name":"rea","full_name":"morluto/rea","description":"Reverse engineer anything","html_url":"https://github.com/morluto/rea","stargazers_count":42,"owner":{"login":"morluto","avatar_url":"https://avatirs/x"}}]}"#)).await;
        let query = format!("c12-normal-{}", uuid::Uuid::new_v4());
        let (status, payload) = answer(&base, &query).await;
        assert_eq!(status, StatusCode::OK, "{payload}");
        assert_eq!(payload["query"], query);
        let results = payload["results"].as_array().unwrap();
        assert_eq!(results.len(), 1, "{payload}");
        let result = &results[0];
        assert_eq!(result["fullName"], "morluto/rea");
        assert_eq!(result["stars"], 42);
        assert_eq!(result["owner"], "morluto");
        assert_eq!(result["url"], "https://github.com/morluto/rea");
        assert_eq!(result["avatar"], "https://avatirs/x");
    }

    // go: internal/handlers/dashboard/skills_search_test.go::TestHandleSkillsSearchSurfacesGitHubFailures
    #[tokio::test]
    async fn surfaces_github_failures() {
        let (limited_base, _) = server(|_, _| (StatusCode::FORBIDDEN, r#"{"message":"rate limited"}"#)).await;
        let (status, body) = answer(&limited_base, &format!("c12-h403-{}", uuid::Uuid::new_v4())).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
        assert!(body.to_string().contains("rate limit"), "{body}");
        let (broken_base, _) = server(|_, _| (StatusCode::INTERNAL_SERVER_ERROR, "oops")).await;
        let (status, body) = answer(&broken_base, &format!("c12-h500-{}", uuid::Uuid::new_v4())).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
        let (invalid_base, _) = server(|_, _| (StatusCode::OK, "oops")).await;
        let invalid = find_skills(&reqwest::Client::new(), &format!("c12-invalid-{}", uuid::Uuid::new_v4()), &invalid_base).await.unwrap_err();
        assert_eq!(invalid, "skills search: bad github payload");
        let limited = find_skills(&reqwest::Client::new(), &format!("c12-forbidden-{}", uuid::Uuid::new_v4()), &limited_base).await.unwrap_err();
        assert!(limited.contains("rate limit"));
        let (broken_base, _) = server(|_, _| (StatusCode::INTERNAL_SERVER_ERROR, "oops")).await;
        let broken = find_skills(&reqwest::Client::new(), &format!("c12-broken-{}", uuid::Uuid::new_v4()), &broken_base).await.unwrap_err();
        assert_eq!(broken, "github search answered 500");
    }

    // go: internal/handlers/dashboard/skills_search_test.go::TestSkillsSearchCachesPerQuery
    #[tokio::test]
    async fn caches_per_query() {
        let (base, hits) = server(|_, count| {
            count.fetch_add(1, Ordering::SeqCst);
            (StatusCode::OK, r#"{"items":[]}"#)
        }).await;
        let query = format!("c12-cache-{}", uuid::Uuid::new_v4());
        let client = reqwest::Client::new();
        for _ in 0..3 {
            find_skills(&client, &query, &base).await.unwrap();
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        find_skills(&client, &format!("{query}-other"), &base).await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    // go: internal/handlers/dashboard/skills_search_test.go::TestSkillsSearchBuildsEncodedQuery
    #[tokio::test]
    async fn builds_encoded_query() {
        let (base, _) = server(|uri, _| {
            let decoded = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                .find(|(key, _)| key == "q")
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default();
            assert!(decoded.contains("agent skills&more"), "decoded q={decoded:?}");
            (StatusCode::OK, r#"{"items":[]}"#)
        }).await;
        find_skills(&reqwest::Client::new(), "agent skills&more", &base).await.unwrap();
    }
}
