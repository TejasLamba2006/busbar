use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub const API_TYPE: &str = "custom-json";
pub const MAX_TEMPLATE_BYTES: usize = 64 * 1024;
const MAX_DEPTH: usize = 32;
const BLOCKED: &[&str] = &["__proto__", "prototype", "constructor"];
const BLOCKED_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "content-type",
    "connection",
    "transfer-encoding",
    "authorization",
    "cookie",
];
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthType {
    Bearer,
    ApiKey,
    None,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    pub method: String,
    pub auth_type: AuthType,
    pub auth_header: String,
    pub headers: BTreeMap<String, String>,
    pub request_template: Value,
    pub response_path: String,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            method: "POST".into(),
            auth_type: AuthType::Bearer,
            auth_header: "X-API-Key".into(),
            headers: BTreeMap::new(),
            request_template: json!({"model":"{{model}}","messages":"{{messages}}"}),
            response_path: "choices[0].message.content".into(),
        }
    }
}

/// Normalize and validate custom JSON node configuration and endpoint.
pub fn normalize(raw: &[u8], endpoint: &str) -> Result<Config, String> {
    let value: Value =
        serde_json::from_slice(raw).map_err(|_| "custom JSON configuration is required")?;
    if !value.is_object() {
        return Err("custom JSON configuration is required".into());
    }
    let url = url::Url::parse(endpoint.trim())
        .map_err(|_| "a complete HTTP(S) endpoint URL is required")?;
    if !["http", "https"].contains(&url.scheme()) || url.host_str().is_none() {
        return Err("a complete HTTP(S) endpoint URL is required".into());
    }
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return Err("use an HTTP(S) endpoint without URL credentials or a fragment".into());
    }
    let mut c = Config::default();
    let o = value
        .as_object()
        .ok_or("custom JSON configuration is required")?;
    if let Some(v) = o.get("method") {
        c.method = v
            .as_str()
            .ok_or("invalid custom JSON HTTP method")?
            .to_owned()
    }
    if let Some(v) = o.get("authType") {
        c.auth_type = serde_json::from_value(v.clone())
            .map_err(|_| "invalid custom JSON authentication type")?
    }
    if let Some(v) = o.get("authHeader") {
        c.auth_header = v.as_str().ok_or("invalid API key header name")?.to_owned()
    }
    if let Some(v) = o.get("requestTemplate") {
        if !v.is_object() {
            return Err("request template must be a JSON object".into());
        }
        if serde_json::to_vec(v)
            .map_err(|_| "request template must be a JSON object")?
            .len()
            > MAX_TEMPLATE_BYTES
        {
            return Err("request template exceeds 64 KB".into());
        }
        validate_template(v, 0)?;
        c.request_template = v.clone()
    }
    if let Some(v) = o.get("headers") {
        let hs = v
            .as_object()
            .ok_or("custom headers must be a JSON object with at most 20 entries")?;
        if hs.len() > 20 {
            return Err("custom headers must be a JSON object with at most 20 entries".into());
        }
        for (k, v) in hs {
            if !valid_header(k)
                || BLOCKED_HEADERS.contains(&k.to_ascii_lowercase().as_str())
                || BLOCKED.contains(&k.as_str())
            {
                return Err(format!("header cannot be configured: {k}"));
            }
            let s = v.as_str().ok_or(format!("invalid header value: {k}"))?;
            if s.len() > 8192 || s.contains(['\r', '\n']) {
                return Err(format!("invalid header value: {k}"));
            }
            c.headers.insert(k.clone(), s.into());
        }
    }
    if let Some(v) = o.get("responsePath") {
        c.response_path = v
            .as_str()
            .ok_or("response field path is required (use $ for the entire JSON response)")?
            .trim()
            .into()
    }
    if !["POST", "PUT", "PATCH"].contains(&c.method.as_str()) {
        return Err("invalid custom JSON HTTP method".into());
    }
    if c.response_path.is_empty() {
        return Err("response field path is required (use $ for the entire JSON response)".into());
    }
    path_parts(&c.response_path)?;
    if c.auth_type == AuthType::ApiKey
        && (!valid_header(&c.auth_header)
            || BLOCKED_HEADERS.contains(&c.auth_header.to_ascii_lowercase().as_str()))
    {
        return Err("invalid API key header name".into());
    }
    if c.auth_type != AuthType::ApiKey && !valid_header(&c.auth_header) {
        c.auth_header = "X-API-Key".into()
    }
    Ok(c)
}
fn valid_header(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
fn path_parts(path: &str) -> Result<Vec<String>, String> {
    let p = path.trim();
    if p == "$" {
        return Ok(Vec::new());
    }
    let p = p.strip_prefix("$.").unwrap_or(p);
    let re = Regex::new(r"\[(\d+)\]").map_err(|e| e.to_string())?;
    let normalized = re.replace_all(p, ".$1");
    if !Regex::new(r"^[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)*$")
        .map_err(|e| e.to_string())?
        .is_match(&normalized)
    {
        return Err(format!("invalid field path: {path}"));
    }
    let parts: Vec<String> = normalized.split('.').map(str::to_owned).collect();
    if parts.iter().any(|x| BLOCKED.contains(&x.as_str())) {
        return Err("unsafe field path".into());
    }
    Ok(parts)
}
fn validate_template(v: &Value, depth: usize) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("request template is nested too deeply".into());
    }
    match v {
        Value::String(s) => {
            let re = Regex::new(r"\{\{\s*([^{}]+?)\s*\}\}").map_err(|e| e.to_string())?;
            for c in re.captures_iter(s) {
                let p = path_parts(&c[1])?;
                if p.is_empty()
                    || !["prompt", "messages", "model", "stream", "request"]
                        .contains(&p[0].as_str())
                {
                    return Err(format!("unknown template variable: {}", &c[1]));
                }
            }
            if (s.contains("{{") || s.contains("}}")) && re.find_iter(s).count() == 0 {
                return Err("invalid template placeholder".into());
            }
        }
        Value::Array(a) => {
            for x in a {
                validate_template(x, depth + 1)?
            }
        }
        Value::Object(o) => {
            for (k, x) in o {
                if BLOCKED.contains(&k.as_str()) {
                    return Err("unsafe template key".into());
                }
                validate_template(x, depth + 1)?
            }
        }
        _ => {}
    }
    Ok(())
}

/// Render request template from OpenAI chat request body.
pub fn build_request(config: &Config, model: &str, body: &[u8]) -> Result<Vec<u8>, String> {
    let request: Value = if body.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(body).map_err(|e| format!("customjson.BuildRequest: {e}"))?
    };
    let messages = request
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let prompt = messages
        .iter()
        .rev()
        .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        .map_or_else(String::new, |m| match m.get("content") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(parts)) => parts
                .iter()
                .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        });
    let vars =
        json!({"prompt":prompt,"messages":messages,"model":model,"stream":false,"request":request});
    let out = render(&config.request_template, &vars, 0)?;
    serde_json::to_vec(&out).map_err(|e| e.to_string())
}
fn render(v: &Value, vars: &Value, depth: usize) -> Result<Value, String> {
    if depth > MAX_DEPTH {
        return Err("request template is nested too deeply".into());
    }
    match v {
        Value::String(s) => {
            let exact = Regex::new(r"^\{\{\s*([^{}]+?)\s*\}\}$").map_err(|e| e.to_string())?;
            if let Some(c) = exact.captures(s) {
                return lookup(vars, &path_parts(&c[1])?)
                    .cloned()
                    .ok_or_else(|| format!("missing template value: {}", &c[1]));
            }
            let re = Regex::new(r"\{\{\s*([^{}]+?)\s*\}\}").map_err(|e| e.to_string())?;
            let mut out = s.clone();
            for c in re.captures_iter(s) {
                let value = lookup(vars, &path_parts(&c[1])?)
                    .ok_or_else(|| format!("missing template value: {}", &c[1]))?;
                let text = value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string());
                out = out.replace(&c[0], &text)
            }
            Ok(Value::String(out))
        }
        Value::Array(a) => Ok(Value::Array(
            a.iter()
                .map(|x| render(x, vars, depth + 1))
                .collect::<Result<_, _>>()?,
        )),
        Value::Object(o) => {
            let mut m = Map::new();
            for (k, x) in o {
                if BLOCKED.contains(&k.as_str()) {
                    return Err("unsafe template key".into());
                }
                m.insert(k.clone(), render(x, vars, depth + 1)?);
            }
            Ok(Value::Object(m))
        }
        _ => Ok(v.clone()),
    }
}
fn lookup<'a>(v: &'a Value, parts: &[String]) -> Option<&'a Value> {
    let mut cur = v;
    for p in parts {
        cur = if let Some(o) = cur.as_object() {
            o.get(p)?
        } else {
            cur.as_array()?.get(p.parse::<usize>().ok()?)?
        }
    }
    Some(cur)
}

/// Build outbound headers including configured API key placement.
pub fn headers(config: &Config, api_key: &str) -> Result<BTreeMap<String, String>, String> {
    if config.auth_type != AuthType::None && api_key.is_empty() {
        return Err("API key is required for this custom JSON endpoint".into());
    }
    let mut h = config.headers.clone();
    h.insert("Content-Type".into(), "application/json".into());
    h.insert("Accept".into(), "application/json".into());
    match config.auth_type {
        AuthType::Bearer => {
            h.insert("Authorization".into(), format!("Bearer {api_key}"));
        }
        AuthType::ApiKey => {
            h.retain(|k, _| !k.eq_ignore_ascii_case(&config.auth_header));
            h.insert(config.auth_header.clone(), api_key.into());
        }
        AuthType::None => {}
    }
    Ok(h)
}
/// Extract configured response field as text or JSON encoding.
pub fn extract_text(config: &Config, data: &[u8]) -> Result<String, String> {
    let value: Value = serde_json::from_slice(data).map_err(|_| "invalid JSON response")?;
    let got = lookup(&value, &path_parts(&config.response_path)?)
        .ok_or_else(|| format!("response field not found: {}", config.response_path))?;
    if got.is_null() {
        return Err(format!(
            "response field not found: {}",
            config.response_path
        ));
    }
    Ok(got
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| got.to_string()))
}
/// Determine whether provider-specific config selects custom JSON.
pub fn is_connection(data: &Map<String, Value>) -> bool {
    data.get("apiType").and_then(Value::as_str) == Some(API_TYPE)
}
/// Revalidate connection provider-specific data and return config and endpoint.
pub fn from_connection(data: &Map<String, Value>) -> Result<(Config, String), String> {
    let endpoint = data
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let raw = data.get("customJson").cloned().unwrap_or(Value::Null);
    let bytes = serde_json::to_vec(&raw).map_err(|e| format!("customjson.FromConnection: {e}"))?;
    Ok((normalize(&bytes, &endpoint)?, endpoint))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalizes_and_renders_typed_values() {
        let c=normalize(br#"{"requestTemplate":{"model":"{{model}}","messages":"{{messages}}","prompt":"Hello {{prompt}}"}}"#,"https://api.example.com/run").unwrap();
        let out: Value = serde_json::from_slice(
            &build_request(&c, "m", br#"{"messages":[{"role":"user","content":"hi"}]}"#).unwrap(),
        )
        .unwrap();
        assert_eq!(out["model"], "m");
        assert_eq!(out["messages"][0]["content"], "hi");
        assert_eq!(out["prompt"], "Hello hi");
    }
    #[test]
    fn blocks_unsafe_paths_headers_and_bad_endpoint() {
        assert!(normalize(br#"{"responsePath":"__proto__.x"}"#, "https://example.com").is_err());
        assert!(
            normalize(
                br#"{"headers":{"Authorization":"x"}}"#,
                "https://example.com"
            )
            .is_err()
        );
        assert!(normalize(br#"{}"#, "file:///x").is_err());
    }
    #[test]
    fn reads_array_index_response() {
        let c = Config::default();
        assert_eq!(
            extract_text(&c, br#"{"choices":[{"message":{"content":"ok"}}]}"#).unwrap(),
            "ok"
        );
    }
}
