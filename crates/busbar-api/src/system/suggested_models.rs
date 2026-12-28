use axum::{
    Json, Router,
    extract::Query,
    http::StatusCode,
    response::IntoResponse,
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::media::guard::{self, Reach};
use crate::ApiState;

#[derive(Deserialize)]
struct SuggestionQuery {
    url: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Model {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_length: Option<i64>,
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/providers/suggested-models", get(suggested_models))
}

async fn suggested_models(Query(query): Query<SuggestionQuery>) -> axum::response::Response {
    if query.url.is_empty() || query.kind.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"Missing url or type"})),
        )
            .into_response();
    }
    if !matches!(
        query.kind.as_str(),
        "openrouter-free"
            | "opencode-free"
            | "mimo-free"
            | "airforce-free"
            | "minimax-code"
            | "nous-free"
            | "commandcode-free"
            | "commandcode-all"
            | "vercel-free"
            | "free-pi"
    ) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"Unknown filter type"})),
        )
            .into_response();
    }
    // The URL is the caller's and every catalogue is public: internal targets are refused
    // whatever `ALLOW_PRIVATE_NETWORKING` says, at dial time and on every redirect.
    if guard::assert_public_url(&query.url).await.is_err() {
        return (StatusCode::OK, Json(json!({"data":[]}))).into_response();
    }
    let Ok(response) = guard::client(Reach::Public)
        .get(&query.url)
        // Cloudflare-fronted catalogues refuse a library identity.
        .header(axum::http::header::USER_AGENT, feed_user_agent(&query.kind))
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
    else {
        return (StatusCode::OK, Json(json!({"data":[]}))).into_response();
    };
    if !response.status().is_success() {
        return (StatusCode::OK, Json(json!({"data":[]}))).into_response();
    }
    let Ok(bytes) = response.bytes().await else {
        return (StatusCode::OK, Json(json!({"data":[]}))).into_response();
    };
    if bytes.len() > 32 * 1024 * 1024 {
        return (StatusCode::OK, Json(json!({"data":[]}))).into_response();
    }
    let Ok(payload) = serde_json::from_slice::<Value>(&bytes) else {
        return (StatusCode::OK, Json(json!({"data":[]}))).into_response();
    };
    (StatusCode::OK, Json(json!({"data":suggestions(&payload, &query.kind)}))).into_response()
}

fn feed_user_agent(kind: &str) -> &'static str {
    if kind == "free-pi" {
        busbar_providers::free_pi::USER_AGENT
    } else {
        busbar_policy::constants::DEFAULT_CLIENT_USER_AGENT
    }
}

/// The models of one catalogue answer that pass the `kind` filter.
fn suggestions(payload: &Value, kind: &str) -> Vec<Model> {
    if kind == "nous-free" {
        return busbar_providers::nous::normalize_nous_free_models(payload)
            .into_iter()
            .map(|m| Model {
                id: m.id,
                name: m.name,
                context_length: m.context_length,
            })
            .collect();
    }
    let mut data = model_rows(payload, kind)
        .into_iter()
        .filter_map(|row| filter_model(&row, kind))
        .collect::<Vec<_>>();
    match kind {
        "openrouter-free" => data.sort_by_key(|m| std::cmp::Reverse(m.context_length.unwrap_or(0))),
        "airforce-free" | "commandcode-free" | "commandcode-all" | "vercel-free" => {
            data.sort_by(|a, b| a.id.cmp(&b.id));
        }
        _ => {}
    }
    data
}

fn model_rows(payload: &Value, kind: &str) -> Vec<Value> {
    if kind == "minimax-code" && payload.get("providers").is_some() {
        return vec![payload.clone()];
    }
    payload
        .as_array()
        .cloned()
        .or_else(|| payload.get("data").and_then(Value::as_array).cloned())
        .or_else(|| payload.get("models").and_then(Value::as_array).cloned())
        .unwrap_or_default()
}

fn number_as_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|number| number as i64))
}

fn filter_model(row: &Value, kind: &str) -> Option<Model> {
    let id = row.get("id").and_then(Value::as_str).unwrap_or_default();
    if id.is_empty() {
        return None;
    }
    let name = row
        .get("name")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .unwrap_or(id)
        .to_owned();
    let context_length = row
        .get("context_length")
        .or_else(|| row.get("context_window"))
        .and_then(number_as_i64);
    let matches = match kind {
        "openrouter-free" => {
            row.get("context_length")
                .and_then(Value::as_i64)
                .is_some_and(|n| n >= 200_000)
                && row.pointer("/pricing/prompt").and_then(Value::as_str) == Some("0")
                && row.pointer("/pricing/completion").and_then(Value::as_str) == Some("0")
        }
        "opencode-free" => {
            id != "deepseek-v4-flash-free"
                && (id.ends_with("-free")
                    || busbar_providers::models::is_catalog_free_model("opencode", id))
        }
        "mimo-free" => id.starts_with("mimo") || name.to_ascii_lowercase().contains("mimo"),
        "airforce-free" => {
            (row.get("tier").and_then(Value::as_str) == Some("free") || id.ends_with(":free"))
                && row.get("supports_chat").and_then(Value::as_bool) == Some(true)
                && row
                    .get("media_type")
                    .and_then(Value::as_str)
                    .is_none_or(|v| matches!(v, "chat" | "text"))
        }
        "commandcode-free" => id.ends_with(":free") || id.ends_with("-free"),
        "commandcode-all" | "free-pi" => true,
        "minimax-code" => row
            .get("providers")
            .and_then(Value::as_array)
            .is_some_and(|providers| {
                providers.iter().any(|provider| {
                    provider.get("providerId").and_then(Value::as_str) == Some("minimax")
                })
            }),
        "vercel-free" => {
            context_length.is_some_and(|n| n >= 200_000)
                && row.pointer("/pricing/input").and_then(Value::as_str) == Some("0")
                && row.pointer("/pricing/output").and_then(Value::as_str) == Some("0")
        }
        _ => false,
    };
    matches.then_some(Model {
        id: id.to_owned(),
        name,
        context_length,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suggested(feed: &str, kind: &str) -> Value {
        let payload = serde_json::from_str(feed).expect("feed fixture");
        json!(suggestions(&payload, kind))
    }

    fn ids(data: &Value) -> Vec<String> {
        data.as_array()
            .expect("data array")
            .iter()
            .map(|m| m["id"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    // go: internal/handlers/suggestedmodels_test.go::TestSuggestedModelsVercelFree
    #[test]
    fn vercel_free() {
        // The real /v1/models shape: price keys input/output, window context_window; the four
        // baseten/convai rows are zero-priced at 8k-16k context, exactly what the 200k floor excludes.
        let data = suggested(
            r#"{"object":"list","data":[
            {"id":"nvidia/nemotron-3.5-lightning-free","name":"Nemotron 3.5 Lightning","context_window":1000000,"pricing":{"input":"0","output":"0"}},
            {"id":"poolside/laguna-s-2.1-free","name":"Laguna S 2.1","context_window":256000,"pricing":{"input":"0","output":"0"}},
            {"id":"reflection/beam","name":"Beam 1.0","context_window":1048576,"pricing":{"input":"0","output":"0"}},
            {"id":"stealth/glyph-cluster","name":"Glyph Cluster","context_window":256000,"pricing":{"input":"0","output":"0"}},
            {"id":"baseten/elephant-1","name":"Elephant 1","context_window":16384,"pricing":{"input":"0","output":"0"}},
            {"id":"convaiinnovations/laya","name":"Laya","context_window":8192,"pricing":{"input":"0","output":"0"}},
            {"id":"openai/gpt-5.5","name":"GPT-5.5","context_window":400000,"pricing":{"input":"0.0000012","output":"0.0000096"}},
            {"id":"anthropic/claude-sonnet-5","name":"Claude Sonnet 5","context_window":1000000,"pricing":{"input":"0.000003","output":"0.000015"}}
            ]}"#,
            "vercel-free",
        );
        assert_eq!(
            ids(&data),
            [
            "nvidia/nemotron-3.5-lightning-free",
            "poolside/laguna-s-2.1-free",
            "reflection/beam",
            "stealth/glyph-cluster",
            ]
        );
        // The window is read from context_window, not context_length: beam is the widest row.
        assert_eq!(data[2]["contextLength"], 1048576, "expected beam contextLength 1048576");
    }

    // go: internal/handlers/suggestedmodels_test.go::TestSuggestedModelsCommandCodeFree
    #[test]
    fn command_code_free() {
        // No pricing block: the ":free"/"-free" id suffix is the only signal.
        let data = suggested(
            r#"{"object":"list","data":[
            {"id":"reflection/beam:free","name":"Beam 1.0","context_length":1048576,"supported_endpoints":["/chat/completions"]},
            {"id":"stealth/glyph-cluster:free","name":"Glyph Cluster","context_length":262144},
            {"id":"poolside/laguna-s-2.1-free","name":"Laguna S 2.1","context_length":262144},
            {"id":"minimax/minimax-m3.1-flash","name":"MiniMax M3.1 Flash","context_length":1000000},
            {"id":"MiniMaxAI/MiniMax-M3","name":"MiniMax M3","context_length":1000000},
            {"id":"claude-sonnet-5-5","name":"Claude Sonnet 5.5","context_length":1000000}
            ]}"#,
            "commandcode-free",
        );
        assert_eq!(
            ids(&data),
            ["poolside/laguna-s-2.1-free", "reflection/beam:free", "stealth/glyph-cluster:free"]
        );
        // Sorted by id, so the second row carries beam's context window.
        assert_eq!(data[1]["contextLength"], 1048576, "expected beam contextLength 1048576");
    }

    // go: internal/handlers/suggestedmodels_test.go::TestSuggestedModelsOpencodeFree
    #[test]
    fn opencode_free() {
        let data = suggested(
            r#"{"data":[
            {"id":"muse-spark-free"},
            {"id":"big-pickle"},
            {"id":"deepseek-v4-flash-free"},
            {"id":"gpt-paid"}
            ]}"#,
            "opencode-free",
        );
        let found = ids(&data);
        assert!(
            found.contains(&"muse-spark-free".to_owned()) && found.contains(&"big-pickle".to_owned()),
            "expected free models, got {data}"
        );
        assert!(
            !found.contains(&"deepseek-v4-flash-free".to_owned()) && !found.contains(&"gpt-paid".to_owned()),
            "dead/paid models should be filtered, got {data}"
        );
    }

    // go: internal/handlers/suggestedmodels_test.go::TestSuggestedModelsOpenRouterFree
    #[test]
    fn open_router_free() {
        let data = suggested(
            r#"{"data":[
            {"id":"a-free","name":"A","pricing":{"prompt":"0","completion":"0"},"context_length":250000},
            {"id":"b-paid","name":"B","pricing":{"prompt":"0.01","completion":"0"},"context_length":300000},
            {"id":"c-short","name":"C","pricing":{"prompt":"0","completion":"0"},"context_length":32000}
            ]}"#,
            "openrouter-free",
        );
        assert_eq!(ids(&data), ["a-free"], "expected only a-free, got {data}");
        assert_eq!(data[0]["contextLength"], 250000, "expected contextLength 250000, got {}", data[0]);
    }

    // go: internal/handlers/suggestedmodels_test.go::TestSuggestedModelsNousFree
    #[test]
    fn nous_free() {
        let data = suggested(
            r#"{"data":[
            {"id":"vendor/free-chat","name":"Free Chat","context_length":262144,"pricing":{"prompt":"0","completion":"0"},"architecture":{"output_modalities":["text"]}},
            {"id":"vendor/paid-chat","context_length":262144,"pricing":{"prompt":"0.01","completion":"0"},"architecture":{"output_modalities":["text"]}},
            {"id":"vendor/short-chat","context_length":131072,"pricing":{"prompt":"0","completion":"0"},"architecture":{"output_modalities":["text"]}},
            {"id":"vendor/embedding","context_length":262144,"pricing":{"prompt":"0","completion":"0"},"architecture":{"output_modalities":["embeddings"]}}
            ]}"#,
            "nous-free",
        );
        assert_eq!(ids(&data), ["vendor/free-chat"], "expected only vendor/free-chat, got {data}");
        assert_eq!(data[0]["contextLength"], 262144, "expected contextLength 262144, got {}", data[0]);
        // Nous's catalogue is behind Cloudflare, which refuses a library identity with 403.
        assert_eq!(
            feed_user_agent("nous-free"),
            busbar_policy::constants::DEFAULT_CLIENT_USER_AGENT,
            "feed User-Agent"
        );
    }
}
