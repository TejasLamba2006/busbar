use std::time::Instant;

use axum::{
    Json,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use busbar_db::repo::ProviderConnection;
use serde_json::{Value, json};
use url::Url;

use super::search_shared::{DEFAULT_MAX_RESULTS, MAX_SEARCH_RESULTS};
use crate::ApiState;

/// Runs provider-native search lanes. Generic forwarding owns candidate selection,
/// retries, and model-scoped cooldown writes.
pub(crate) async fn attempt_native(
    state: &ApiState,
    connection: &ProviderConnection,
    model: &str,
    body: &[u8],
    client_headers: &HeaderMap,
) -> Option<(Response, bool, Option<(String, i64, i64)>)> {
    match connection.provider.as_str() {
        "antigravity" => Some(antigravity(state, connection, model, body, client_headers).await),
        "xquik" => Some(xquik(state, connection, body).await),
        _ => None,
    }
}

async fn antigravity(
    state: &ApiState,
    connection: &ProviderConnection,
    model: &str,
    body: &[u8],
    _client_headers: &HeaderMap,
) -> (Response, bool, Option<(String, i64, i64)>) {
    let request: Value = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(_) => return (bad_request("invalid search request"), false, None),
    };
    let Some(query) = search_query(&request) else {
        return (bad_request("missing query in search request"), false, None);
    };
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    let credential = credential(&data);
    if credential.is_empty() {
        return (
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error":{"message":"no API key found for antigravity connection"}})),
            )
                .into_response(),
            true,
            None,
        );
    }
    let project = data
        .get("projectId")
        .or_else(|| data.pointer("/providerSpecificData/projectId"))
        .or_else(|| data.pointer("/providerSpecificData/project_id"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let Some(project) = project else {
        return (
            bad_request("Antigravity account has no projectId — reconnect the account"),
            false,
            None,
        );
    };
    let Some(config) = busbar_providers::registry::get("antigravity") else {
        return (bad_request("unknown provider: antigravity"), false, None);
    };
    let base = data
        .get("baseUrl")
        .and_then(Value::as_str)
        .or(config.base_url)
        .unwrap_or("https://daily-cloudcode-pa.googleapis.com")
        .trim_end_matches('/');
    let normalized_model = busbar_translator::gemini::antigravity::normalize_antigravity_model(model);
    let mut upstream_model = if model.is_empty() || matches!(model, "antigravity" | "search") {
        "gemini-2.5-flash".to_owned()
    } else {
        normalized_model
    };
    if upstream_model == "gemini-3-flash-agent" {
        upstream_model = "gemini-2.5-flash".into();
    }
    let url = format!("{base}/v1internal:generateContent");
    let private_allowed = !private_networking_disabled()
        || data.get("allowPrivateNetworking").and_then(Value::as_bool) == Some(true);
    let request_body = json!({
        "project": project,
        "model": upstream_model,
        "userAgent": "antigravity",
        "requestType": "search",
        "request": {
            "contents": [{"role":"user","parts":[{"text":query}]}],
            "tools": [{"googleSearch":{}}],
            "generationConfig": {"temperature":1.0,"maxOutputTokens":8192}
        }
    });
    let started = Instant::now();
    if private_networking_disabled()
        && super::forward::validate_target_url(&url).await.is_err()
        && !private_allowed
    {
        return (
            super::forward::error(StatusCode::FORBIDDEN, "search base URL is not allowed"),
            false,
            None,
        );
    }
    crate::media::meter::note_connection(connection);
    let client = match super::forward_conn::connection_client(
        state,
        &connection.provider,
        &data,
        config.local_by_design,
        &url,
    ) {
        Ok(client) => client,
        Err(message) => {
            return (super::forward::error(StatusCode::BAD_GATEWAY, message), true, None);
        }
    };
    let response = client
        .post(url)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {credential}"))
        .header(
            header::USER_AGENT,
            busbar_providers::antigravity_profile::ANTIGRAVITY_CLI_USER_AGENT,
        )
        .json(&request_body)
        .send()
        .await;
    match response {
        Err(error) => (
            super::forward::error(
                StatusCode::BAD_GATEWAY,
                format!("antigravity search upstream request: {error}"),
            ),
            true,
            None,
        ),
        Ok(response) => {
            let status =
                StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            // Go reads an error body up to 1 MiB and a served one without a bound; 16 MiB is ample.
            let cap = if status.is_success() { 16 << 20 } else { 1 << 20 };
            let bytes = match super::forward_conn::read_capped(response, cap).await {
                Ok(bytes) => bytes,
                Err(_) => {
                    return (
                        super::forward::error(
                            StatusCode::BAD_GATEWAY,
                            "read antigravity search response failed",
                        ),
                        true,
                        None,
                    );
                }
            };
            if !status.is_success() {
                let message = match String::from_utf8_lossy(&bytes) {
                    text if text.is_empty() => status.to_string(),
                    text => text.into_owned(),
                };
                let backoff = data
                    .get("backoffLevel")
                    .and_then(Value::as_u64)
                    .unwrap_or_default() as u32;
                let classification = busbar_providers::errors::classify_error(
                    status.as_u16(),
                    &message,
                    backoff,
                    Some(&bytes),
                );
                let retryable = classification.should_fallback;
                let lock = retryable.then(|| {
                    (
                        connection.id.clone(),
                        classification.cooldown_ms.div_ceil(1000).max(1) as i64,
                        classification.new_backoff_level as i64,
                    )
                });
                return (
                    upstream_error(
                        status,
                        format!(
                            "antigravity search upstream returned {}: {message}",
                            status.as_u16()
                        ),
                    ),
                    retryable,
                    lock,
                );
            }
            let parsed: Value = match serde_json::from_slice(&bytes) {
                Ok(value) => value,
                Err(error) => {
                    return (
                        super::forward::error(
                            StatusCode::BAD_GATEWAY,
                            format!("decode antigravity response: {error}"),
                        ),
                        true,
                        None,
                    );
                }
            };
            let limit = request
                .get("max_results")
                .and_then(Value::as_i64)
                .filter(|value| *value > 0)
                .unwrap_or(i64::from(DEFAULT_MAX_RESULTS))
                .clamp(1, i64::from(MAX_SEARCH_RESULTS)) as usize;
            let response = antigravity_response(
                &parsed,
                &query,
                &upstream_model,
                limit,
                started.elapsed().as_millis() as u64,
            );
            crate::media::stt::finish_success(state, connection, "websearch:antigravity");
            (response, false, None)
        }
    }
}

async fn xquik(
    state: &ApiState,
    connection: &ProviderConnection,
    body: &[u8],
) -> (Response, bool, Option<(String, i64, i64)>) {
    let request: Value = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(_) => return (bad_request("invalid search request"), false, None),
    };
    let Some(query) = search_query(&request) else {
        return (bad_request("missing query in search request"), false, None);
    };
    let options = request.get("provider_options");
    let query_type = options
        .and_then(|v| v.get("queryType"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !query_type.is_empty() && !matches!(query_type, "Latest" | "Top") {
        return (
            bad_request("Xquik queryType must be Latest or Top"),
            false,
            None,
        );
    }
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    let credential = credential(&data);
    if credential.is_empty() {
        return (
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error":{"message":"no API key found for Xquik connection"}})),
            )
                .into_response(),
            true,
            None,
        );
    }
    let base = data
        .get("baseUrl")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or("https://xquik.com/api/v1/x/tweets/search");
    let target = if base.ends_with("/api/v1/x/tweets/search") {
        base.to_owned()
    } else {
        format!("{}/api/v1/x/tweets/search", base.trim_end_matches('/'))
    };
    let mut url = match Url::parse(&target) {
        Ok(url) => url,
        Err(_) => return (bad_request("invalid Xquik URL"), false, None),
    };
    let limit = request
        .get("max_results")
        .and_then(Value::as_i64)
        .filter(|n| *n > 0)
        .unwrap_or(i64::from(DEFAULT_MAX_RESULTS))
        .clamp(1, i64::from(MAX_SEARCH_RESULTS));
    {
        let mut params = url.query_pairs_mut();
        params.append_pair("q", &query);
        params.append_pair("limit", &limit.to_string());
        if !query_type.is_empty() {
            params.append_pair("queryType", query_type);
        }
        if let Some(cursor) = options
            .and_then(|v| v.get("cursor"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            params.append_pair("cursor", cursor);
        }
        if let Some(language) = request
            .get("language")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            params.append_pair("language", language);
        }
    }
    let started = Instant::now();
    let target_url = url.to_string();
    let private_allowed = !private_networking_disabled()
        || data.get("allowPrivateNetworking").and_then(Value::as_bool) == Some(true);
    if private_networking_disabled()
        && super::forward::validate_target_url(&target_url)
            .await
            .is_err()
        && !private_allowed
    {
        return (
            super::forward::error(StatusCode::FORBIDDEN, "search URL is not allowed"),
            false,
            None,
        );
    }
    let local_by_design =
        busbar_providers::registry::get("xquik").is_some_and(|config| config.local_by_design);
    crate::media::meter::note_connection(connection);
    let client = match super::forward_conn::connection_client(
        state,
        &connection.provider,
        &data,
        local_by_design,
        &target_url,
    ) {
        Ok(client) => client,
        Err(message) => {
            return (super::forward::error(StatusCode::BAD_GATEWAY, message), true, None);
        }
    };
    let response = client
        .get(url)
        .header(header::ACCEPT, "application/json")
        .header("x-api-key", credential)
        .send()
        .await;
    match response {
        Err(_) => (
            super::forward::error(StatusCode::BAD_GATEWAY, "Xquik upstream request failed"),
            true,
            None,
        ),
        Ok(response) => {
            let status =
                StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let bytes = match response.bytes().await {
                Ok(bytes) => bytes,
                Err(_) => {
                    return (
                        super::forward::error(
                            StatusCode::BAD_GATEWAY,
                            "read Xquik response failed",
                        ),
                        true,
                        None,
                    );
                }
            };
            if !status.is_success() {
                let message = String::from_utf8_lossy(&bytes[..bytes.len().min(500)]).into_owned();
                let classification = busbar_providers::errors::classify_error_for_provider(
                    status.as_u16(),
                    &message,
                    0,
                    "xquik",
                    Some(&bytes),
                );
                let retryable = classification.should_fallback;
                let lock = retryable.then(|| {
                    (
                        connection.id.clone(),
                        classification.cooldown_ms.div_ceil(1000).max(1) as i64,
                        classification.new_backoff_level as i64,
                    )
                });
                return (
                    upstream_error(
                        status,
                        format!(
                            "Xquik upstream error (status {}): {message}",
                            status.as_u16()
                        ),
                    ),
                    retryable,
                    lock,
                );
            }
            let parsed: Value = match serde_json::from_slice(&bytes) {
                Ok(value) => value,
                Err(_) => {
                    return (
                        super::forward::error(
                            StatusCode::BAD_GATEWAY,
                            "decode Xquik response failed",
                        ),
                        true,
                        None,
                    );
                }
            };
            let response = xquik_response(
                &parsed,
                &query,
                limit as usize,
                started.elapsed().as_millis() as u64,
            );
            crate::media::stt::finish_success(state, connection, "websearch:xquik");
            (response, false, None)
        }
    }
}

fn antigravity_response(
    value: &Value,
    query: &str,
    model: &str,
    limit: usize,
    elapsed_ms: u64,
) -> Response {
    let root = value.get("response").unwrap_or(value);
    let candidate = root
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|v| v.first());
    let mut answer = String::new();
    if let Some(parts) = candidate
        .and_then(|v| v.pointer("/content/parts"))
        .and_then(Value::as_array)
    {
        for part in parts {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                answer.push_str(text);
            }
        }
    }
    let metadata = candidate.and_then(|v| v.get("groundingMetadata"));
    let chunks = metadata
        .and_then(|v| v.get("groundingChunks"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let supports = metadata
        .and_then(|v| v.get("groundingSupports"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut sources: Vec<(String, String, Vec<String>, Vec<String>)> = Vec::new();
    let mut indexes = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        let web = chunk.get("web");
        let url = web
            .and_then(|v| v.get("uri"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| web.and_then(|v| v.get("url")).and_then(Value::as_str))
            .unwrap_or_default();
        if url.is_empty() {
            indexes.push(None);
            continue;
        }
        let index = sources
            .iter()
            .position(|source| source.0 == url)
            .unwrap_or_else(|| {
                sources.push((
                    url.to_owned(),
                    web.and_then(|v| v.get("title"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    Vec::new(),
                    Vec::new(),
                ));
                sources.len() - 1
            });
        indexes.push(Some(index));
    }
    for support in supports {
        let segment = support.get("segment");
        let grounded = segment
            .and_then(|v| v.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let expanded = segment
            .and_then(|v| v.get("startIndex"))
            .and_then(Value::as_u64)
            .zip(
                segment
                    .and_then(|v| v.get("endIndex"))
                    .and_then(Value::as_u64),
            )
            .map(|(start, end)| expand_segment(&answer, start as usize, end as usize))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| grounded.to_owned());
        if let Some(indices) = support
            .get("groundingChunkIndices")
            .and_then(Value::as_array)
        {
            for index in indices
                .iter()
                .filter_map(Value::as_u64)
                .filter_map(|index| indexes.get(index as usize).copied().flatten())
            {
                if !grounded.is_empty() && !sources[index].2.iter().any(|s| s == grounded) {
                    sources[index].2.push(grounded.to_owned());
                }
                if !expanded.is_empty() && !sources[index].3.iter().any(|s| s == &expanded) {
                    sources[index].3.push(expanded.clone());
                }
            }
        }
    }
    let results: Vec<Value> = sources.into_iter().take(limit).enumerate().map(|(index,(url,title,snippets,contexts))| {
        let snippet = if snippets.is_empty() { title.clone() } else { snippets.join(" | ") };
        let content = if contexts.is_empty() { snippet.clone() } else { contexts.join("\n\n") };
        json!({"title":title,"url":url,"snippet":snippet,"position":index+1,"score":null,"published_at":null,"favicon_url":null,"content":content,"metadata":{},"citation":{"provider":"antigravity","retrieved_at":chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis,true),"rank":index+1},"provider_raw":null})
    }).collect();
    let tokens = root
        .pointer("/usageMetadata/totalTokenCount")
        .or_else(|| value.pointer("/usageMetadata/totalTokenCount"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let fields = [
        ("provider", json!("antigravity")),
        ("query", json!(query)),
        ("results", json!(results)),
        ("answer", json!({"source":"antigravity","text":answer,"model":model})),
        ("usage", json!({"queries_used":1,"search_cost_usd":0,"llm_tokens":tokens})),
        ("metrics", json!({"response_time_ms":elapsed_ms,"upstream_latency_ms":elapsed_ms,"total_results_available":null})),
        ("errors", json!([])),
    ];
    let mut encoded = String::from("{");
    for (index, (key, value)) in fields.into_iter().enumerate() {
        if index > 0 {
            encoded.push(',');
        }
        encoded.push_str(&serde_json::to_string(key).expect("static key serializes"));
        encoded.push(':');
        encoded.push_str(&serde_json::to_string(&value).expect("JSON value serializes"));
    }
    encoded.push('}');
    (StatusCode::OK, [(header::CONTENT_TYPE, "application/json")], encoded).into_response()
}

fn xquik_response(value: &Value, query: &str, limit: usize, elapsed_ms: u64) -> Response {
    let tweets = value
        .get("tweets")
        .and_then(Value::as_array)
        .filter(|v| !v.is_empty())
        .or_else(|| value.get("data").and_then(Value::as_array))
        .cloned()
        .unwrap_or_default();
    let results: Vec<Value> = tweets.iter().take(limit).enumerate().map(|(index,tweet)| {
        let id = tweet.get("id").and_then(Value::as_str).unwrap_or_default();
        let author = tweet.get("author");
        let username = author.and_then(|v| v.get("username")).and_then(Value::as_str).filter(|s| !s.is_empty());
        let (title,url,display_url,author_name) = username.map(|name| (format!("@{name} on X"),format!("https://x.com/{name}/status/{id}"),format!("x.com/{name}/status/{id}"),Some(format!("@{name}")))).unwrap_or_else(|| ("X post".to_owned(),format!("https://x.com/i/web/status/{id}"),format!("x.com/i/web/status/{id}"),None));
        let text = tweet.get("text").and_then(Value::as_str).unwrap_or_default();
        let media = tweet.get("media").and_then(Value::as_array).and_then(|items| items.iter().find_map(|item| item.get("mediaUrl").or_else(||item.get("url")).and_then(Value::as_str).filter(|s| !s.is_empty())));
        let published = tweet.get("createdAt").and_then(Value::as_str).or_else(|| tweet.get("created_at").and_then(Value::as_str));
        json!({"title":title,"url":url,"display_url":display_url,"snippet":text,"position":index+1,"published_at":published,"favicon_url":null,"content":{"format":"text","text":text,"length":text.len()},"metadata":{"author":author_name,"source_type":"x_post","image_url":media},"citation":{"provider":"xquik","rank":index+1}})
    }).collect();
    let next = value
        .get("next_cursor")
        .filter(|cursor| cursor.as_str().is_some_and(|s| !s.is_empty()))
        .cloned()
        .unwrap_or(Value::Null);
    (StatusCode::OK, Json(json!({"provider":"xquik","query":query,"results":results,"usage":{"queries_used":1,"search_cost_usd":null,"provider_credits_used":results.len()},"pagination":{"has_more":value.get("has_next_page").and_then(Value::as_bool).unwrap_or(false),"next_cursor":next},"answer":null,"metrics":{"response_time_ms":elapsed_ms,"upstream_latency_ms":elapsed_ms,"total_results_available":null},"errors":[]}))).into_response()
}

fn private_networking_disabled() -> bool {
    !super::guard::private_networking_allowed()
}

fn search_query(request: &Value) -> Option<String> {
    request
        .get("query")
        .and_then(Value::as_str)
        .and_then(super::search_shared::sanitize_query)
        .or_else(|| {
            request
                .get("prompt")
                .and_then(Value::as_str)
                .and_then(super::search_shared::sanitize_query)
        })
}

fn credential(data: &Value) -> &str {
    data.get("apiKey")
        .and_then(Value::as_str)
        .or_else(|| data.get("accessToken").and_then(Value::as_str))
        .unwrap_or_default()
}

fn expand_segment(text: &str, start: usize, end: usize) -> String {
    if start > end || start >= text.len() {
        return String::new();
    }
    let start = (start.saturating_sub(150)).min(text.len());
    let end = end.saturating_add(250).min(text.len());
    let start = (0..=start)
        .rev()
        .find(|index| text.is_char_boundary(*index))
        .unwrap_or(0);
    let end = (end..=text.len())
        .find(|index| text.is_char_boundary(*index))
        .unwrap_or(text.len());
    let mut result = text[start..end].trim().to_owned();
    if start > 0 {
        result.insert_str(0, "...");
    }
    if end < text.len() {
        result.push_str("...");
    }
    result
}

fn bad_request(message: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error":{"message":message,"type":"invalid_request_error","code":"bad_request"}}))).into_response()
}

fn upstream_error(status: StatusCode, message: String) -> Response {
    (
        status,
        Json(json!({"error":{"message":message,"type":"server_error","code":"upstream_error"}})),
    )
        .into_response()
}
