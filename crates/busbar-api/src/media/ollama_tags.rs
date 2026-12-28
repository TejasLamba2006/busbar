use axum::{Json, Router, extract::State, routing::get};
use chrono::{SecondsFormat, TimeZone, Utc};
use serde::Serialize;

use crate::ApiState;

#[derive(Serialize)]
struct Tag {
    name: String,
    model: String,
    modified_at: String,
    size: i64,
    digest: String,
    details: Details,
}

#[derive(Serialize)]
struct Details {
    format: &'static str,
    family: String,
    parameter_size: &'static str,
    quantization_level: &'static str,
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/tags", get(tags).options(cors_preflight))
        .route("/tags", get(tags).options(cors_preflight))
}

async fn tags(
    State(_state): State<ApiState>,
) -> (
    [(axum::http::HeaderName, axum::http::HeaderValue); 3],
    Json<serde_json::Value>,
) {
    let modified_at = Utc
        .with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
        .single()
        .expect("valid fixed timestamp")
        .to_rfc3339_opts(SecondsFormat::Secs, true);
    let models = busbar_providers::models::provider_models_for("ollama").unwrap_or_default();
    let models = models
        .iter()
        .map(|name| Tag {
            name: name.clone(),
            model: name.clone(),
            modified_at: modified_at.clone(),
            size: 0,
            digest: String::new(),
            details: Details {
                format: "gguf",
                family: ollama_family(name),
                parameter_size: "cloud",
                quantization_level: "cloud",
            },
        })
        .collect::<Vec<_>>();
    (
        [
            (
                axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
                axum::http::HeaderValue::from_static("*"),
            ),
            (
                axum::http::header::ACCESS_CONTROL_ALLOW_METHODS,
                axum::http::HeaderValue::from_static("GET, OPTIONS"),
            ),
            (
                axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS,
                axum::http::HeaderValue::from_static("Content-Type, Authorization"),
            ),
        ],
        Json(serde_json::json!({"models":models})),
    )
}

async fn cors_preflight() -> [(axum::http::HeaderName, axum::http::HeaderValue); 3] {
    [
        (
            axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN,
            axum::http::HeaderValue::from_static("*"),
        ),
        (
            axum::http::header::ACCESS_CONTROL_ALLOW_METHODS,
            axum::http::HeaderValue::from_static("GET, OPTIONS"),
        ),
        (
            axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS,
            axum::http::HeaderValue::from_static("Content-Type, Authorization"),
        ),
    ]
}

fn ollama_family(id: &str) -> String {
    let name = id.split(':').next().unwrap_or(id);
    let family = name.rsplit('/').next().unwrap_or(name);
    if family.is_empty() {
        id.to_owned()
    } else {
        family.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::ollama_family;

    // go: internal/handlers/media/ollama_tags_test.go::TestOllamaFamilyStripsOnlyRegistryDecoration
    #[test]
    fn family_strips_only_registry_decoration() {
        for (input, expected) in [
            ("gpt-oss:120b", "gpt-oss"),
            ("kimi-k2.5", "kimi-k2.5"),
            ("glm-5", "glm-5"),
            ("minimax-m2.5", "minimax-m2.5"),
            ("glm-4.7-flash", "glm-4.7-flash"),
            ("qwen3.5", "qwen3.5"),
            ("deepseek-v4.1-flash:cloud", "deepseek-v4.1-flash"),
            ("clef", "clef"),
            ("clef-flash", "clef-flash"),
            ("", ""),
        ] {
            assert_eq!(ollama_family(input), expected, "{input}");
        }
    }

    #[test]
    fn family_strips_provider_and_tag_without_truncating_versions() {
        assert_eq!(ollama_family("provider/kimi-k2.5:cloud"), "kimi-k2.5");
        assert_eq!(ollama_family("llama3"), "llama3");
        assert_eq!(ollama_family(":cloud"), ":cloud");
    }
}
