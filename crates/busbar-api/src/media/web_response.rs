use bytes::Bytes;
use serde_json::{Value, json};

pub(crate) fn normalize_fetch_response(provider: &str, body: Bytes) -> Bytes {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let Some(object) = value.as_object_mut() else {
        return body;
    };
    match provider {
        "firecrawl" => {
            if let Some(data) = object.get("data").and_then(Value::as_object)
                && let Some(markdown) = data.get("markdown").and_then(Value::as_str)
            {
                let normalized = json!({"content":{"format":"markdown","text":markdown,"length":markdown.len()},"metadata":data.get("metadata").cloned().unwrap_or(Value::Null)});
                return serde_json::to_vec(&normalized).map_or(body, Bytes::from);
            }
        }
        "tavily" => {
            if let Some(result) = object
                .get("results")
                .and_then(Value::as_array)
                .and_then(|results| results.first())
            {
                let content = result
                    .get("raw_content")
                    .and_then(Value::as_str)
                    .or_else(|| result.get("content").and_then(Value::as_str));
                if let Some(content) = content {
                    let normalized = json!({"content":{"format":"markdown","text":content,"length":content.len()},"metadata":{"title":result.get("title"),"url":result.get("url")}});
                    return serde_json::to_vec(&normalized).map_or(body, Bytes::from);
                }
            }
        }
        _ => {}
    }
    if let Some(content) = object.get("content").and_then(Value::as_str) {
        let content = content.to_owned();
        object.insert(
            "content".into(),
            json!({"format":"markdown","text":content,"length":content.len()}),
        );
        return serde_json::to_vec(&value).map_or(body, Bytes::from);
    }
    body
}
