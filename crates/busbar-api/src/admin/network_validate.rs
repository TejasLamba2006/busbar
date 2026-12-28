//! Proxy-pool request decoding and validation with Go's field-level error reasons.

use std::collections::HashSet;

use busbar_db::repo::{Obj, ProxyPool, ProxyPoolData};
use serde_json::Value;

const VALID_TYPES: &str = "http, socks5, vercel, cloudflare, deno, netlify";

#[derive(Debug, PartialEq)]
pub(super) struct FieldError {
    pub field: String,
    pub reason: String,
}

fn fail<T>(field: &str, reason: impl Into<String>) -> Result<T, FieldError> {
    Err(FieldError {
        field: field.to_owned(),
        reason: reason.into(),
    })
}

struct Scanner<'a> {
    bytes: &'a [u8],
    at: usize,
    path: Vec<String>,
}

impl Scanner<'_> {
    fn path(&self) -> String {
        let mut out = String::new();
        for (index, token) in self.path.iter().enumerate() {
            if token.starts_with('[') {
                out.push_str(token);
            } else {
                if index > 0 {
                    out.push('.');
                }
                out.push_str(token);
            }
        }
        out
    }

    fn syntax<T>(&self, message: &str) -> Result<T, FieldError> {
        fail(
            &self.path(),
            format!("malformed JSON at byte {}: {message}", self.at),
        )
    }

    fn skip_space(&mut self) {
        while self
            .bytes
            .get(self.at)
            .is_some_and(|b| b" \t\r\n".contains(b))
        {
            self.at += 1;
        }
    }

    fn expect(&mut self, byte: u8, what: &str) -> Result<(), FieldError> {
        self.skip_space();
        if self.bytes.get(self.at) == Some(&byte) {
            self.at += 1;
            Ok(())
        } else {
            self.syntax(what)
        }
    }

    fn string(&mut self) -> Result<String, FieldError> {
        let start = self.at;
        if self.bytes.get(self.at) != Some(&b'"') {
            return self.syntax("invalid character at start of string");
        }
        self.at += 1;
        while let Some(&byte) = self.bytes.get(self.at) {
            match byte {
                b'"' => {
                    self.at += 1;
                    return serde_json::from_slice::<String>(&self.bytes[start..self.at])
                        .or_else(|_| self.syntax("invalid string"));
                }
                b'\\' => self.at += 2,
                _ => self.at += 1,
            }
        }
        self.at = self.bytes.len();
        self.syntax("unexpected end of JSON input")
    }

    fn value(&mut self) -> Result<(), FieldError> {
        self.skip_space();
        match self.bytes.get(self.at) {
            None => self.syntax("unexpected end of JSON input"),
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => self.string().map(|_| ()),
            Some(_) => {
                let start = self.at;
                while self
                    .bytes
                    .get(self.at)
                    .is_some_and(|b| !b",]} \t\r\n".contains(b))
                {
                    self.at += 1;
                }
                if serde_json::from_slice::<Value>(&self.bytes[start..self.at]).is_ok() {
                    Ok(())
                } else {
                    self.at = start;
                    self.syntax("invalid character at start of value")
                }
            }
        }
    }

    fn object(&mut self) -> Result<(), FieldError> {
        self.at += 1;
        let mut seen = HashSet::new();
        self.skip_space();
        if self.bytes.get(self.at) == Some(&b'}') {
            self.at += 1;
            return Ok(());
        }
        loop {
            self.skip_space();
            let key_at = self.at;
            let name = self.string()?;
            self.path.push(name.clone());
            if !seen.insert(name) {
                self.at = key_at;
                return fail(
                    &self.path(),
                    format!("duplicate JSON object key at byte {key_at}"),
                );
            }
            self.expect(b':', "expected colon after object name")?;
            self.value()?;
            self.path.pop();
            self.skip_space();
            match self.bytes.get(self.at) {
                Some(b',') => self.at += 1,
                Some(b'}') => {
                    self.at += 1;
                    return Ok(());
                }
                _ => return self.syntax("expected comma or closing brace"),
            }
        }
    }

    fn array(&mut self) -> Result<(), FieldError> {
        self.at += 1;
        self.skip_space();
        if self.bytes.get(self.at) == Some(&b']') {
            self.at += 1;
            return Ok(());
        }
        let mut index = 0;
        loop {
            self.path.push(format!("[{index}]"));
            self.value()?;
            self.path.pop();
            index += 1;
            self.skip_space();
            match self.bytes.get(self.at) {
                Some(b',') => self.at += 1,
                Some(b']') => {
                    self.at += 1;
                    return Ok(());
                }
                _ => return self.syntax("expected comma or closing bracket"),
            }
        }
    }
}

fn kind_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::String(_) => "string",
        Value::Number(_) => "number",
        Value::Object(_) => "object",
        Value::Array(_) => "array",
    }
}

/// Parses the body into an object, reporting syntax errors, duplicate keys and
/// non-object roots the way Go's decoder does.
fn parse_object(body: &[u8]) -> Result<Obj, FieldError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return fail("", "request body is empty; expected a JSON object");
    }
    let mut scanner = Scanner {
        bytes: body,
        at: 0,
        path: Vec::new(),
    };
    scanner.value()?;
    scanner.skip_space();
    if scanner.at < body.len() {
        return scanner.syntax("unexpected trailing data after top-level value");
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(other) => fail(
            "",
            format!(
                "request body must be a JSON object, got {}",
                kind_name(&other)
            ),
        ),
        Err(_) => fail("", "invalid JSON body"),
    }
}

fn typed_string(object: &Obj, key: &str) -> Result<Option<String>, FieldError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(other) => fail(key, format!("expected string, got {}", kind_name(other))),
    }
}

fn typed_bool(object: &Obj, key: &str) -> Result<Option<bool>, FieldError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(*flag)),
        Some(other) => fail(key, format!("expected boolean, got {}", kind_name(other))),
    }
}

fn typed_strings(object: &Obj, key: &str) -> Result<Option<Vec<String>>, FieldError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(index, item)| match item {
                Value::String(text) => Ok(text.clone()),
                Value::Null => Ok(String::new()),
                other => fail(
                    &format!("{key}[{index}]"),
                    format!("expected string, got {}", kind_name(other)),
                ),
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(other) => fail(
            key,
            format!("expected array of strings, got {}", kind_name(other)),
        ),
    }
}

/// Relay pools hand traffic to a hosted function; everything else is dialed.
fn is_relay(pool_type: &str) -> bool {
    matches!(pool_type, "vercel" | "cloudflare" | "deno" | "netlify")
}

fn parse_type(raw: &str) -> Option<String> {
    let value = raw.trim().to_ascii_lowercase();
    matches!(
        value.as_str(),
        "http" | "socks5" | "vercel" | "cloudflare" | "deno" | "netlify"
    )
    .then_some(value)
}

fn resolve_single_url(proxy_url: &str, urls: &[String]) -> Result<String, FieldError> {
    let mut proxy_url = proxy_url.trim().to_owned();
    if let Some(index) = urls.iter().position(|u| u.trim().is_empty()) {
        return fail(&format!("urls[{index}]"), "must be a non-empty proxy URL");
    }
    if urls.len() > 1 {
        return fail(
            "urls",
            "only a single proxy URL is supported per pool; use proxyUrl",
        );
    }
    if let Some(only) = urls.first() {
        let only = only.trim();
        if proxy_url.is_empty() {
            proxy_url = only.to_owned();
        } else if only != proxy_url {
            return fail(
                "urls",
                "conflicts with proxyUrl; provide either proxyUrl or matching urls",
            );
        }
    }
    Ok(proxy_url)
}

fn validate_url(raw: &str, pool_type: &str, field: &str) -> Result<(), FieldError> {
    let parsed = url::Url::parse(raw)
        .ok()
        .filter(|u| u.host_str().is_some_and(|h| !h.is_empty()));
    let Some(parsed) = parsed else {
        return fail(
            field,
            "must be a valid URL with scheme and host (e.g. http://host:port or socks5://host:port)",
        );
    };
    let scheme = parsed.scheme().to_ascii_lowercase();
    if is_relay(pool_type) {
        if scheme != "http" && scheme != "https" {
            return fail(
                field,
                format!(
                    "relay type \"{pool_type}\" requires an http or https URL, got scheme \"{}\"",
                    parsed.scheme()
                ),
            );
        }
    } else if pool_type == "socks5" {
        if scheme != "socks5" && scheme != "socks5h" {
            return fail(
                field,
                format!(
                    "type \"{pool_type}\" requires a socks5 or socks5h URL, got scheme \"{}\"",
                    parsed.scheme()
                ),
            );
        }
    } else if !matches!(scheme.as_str(), "http" | "https" | "socks5" | "socks5h") {
        return fail(
            field,
            format!(
                "unsupported proxy scheme \"{}\"; expected http, https, socks5, or socks5h",
                parsed.scheme()
            ),
        );
    }
    Ok(())
}

pub(super) fn validate_create(body: &[u8]) -> Result<ProxyPoolData, FieldError> {
    let object = parse_object(body)?;
    let name = typed_string(&object, "name")?.unwrap_or_default();
    let proxy_url = typed_string(&object, "proxyUrl")?.unwrap_or_default();
    let urls = typed_strings(&object, "urls")?.unwrap_or_default();
    let raw_type = typed_string(&object, "type")?.unwrap_or_default();
    let no_proxy = typed_string(&object, "noProxy")?.unwrap_or_default();
    let strict = typed_bool(&object, "strictProxy")?;
    let active = typed_bool(&object, "isActive")?;

    let resolved_url = resolve_single_url(&proxy_url, &urls)?;
    if resolved_url.is_empty() {
        return fail("proxyUrl", "is required");
    }
    let mut pool_type = String::new();
    if !raw_type.trim().is_empty() {
        pool_type = parse_type(&raw_type).ok_or_else(|| FieldError {
            field: "type".into(),
            reason: format!("must be one of: {VALID_TYPES}"),
        })?;
    }
    let field = if proxy_url.trim().is_empty() && urls.len() == 1 {
        "urls[0]"
    } else {
        "proxyUrl"
    };
    validate_url(&resolved_url, &pool_type, field)?;
    if pool_type.is_empty() {
        let scheme = url::Url::parse(&resolved_url)
            .map(|u| u.scheme().to_ascii_lowercase())
            .unwrap_or_default();
        pool_type = if scheme == "socks5" || scheme == "socks5h" {
            "socks5"
        } else {
            "http"
        }
        .into();
    }
    let name = name.trim();
    Ok(ProxyPoolData {
        name: if name.is_empty() {
            "Proxy Pool".into()
        } else {
            name.to_owned()
        },
        proxy_url: resolved_url,
        no_proxy: no_proxy.trim().to_owned(),
        r#type: pool_type,
        strict_proxy: strict.unwrap_or(false),
        last_tested_at: None,
        last_error: None,
        is_active: active,
    })
}

/// Builds the field patch for PUT; `existing` supplies the type a URL is judged against.
pub(super) fn validate_update(body: &[u8], existing: &ProxyPool) -> Result<Obj, FieldError> {
    let object = parse_object(body)?;
    let name = typed_string(&object, "name")?;
    let proxy_url = typed_string(&object, "proxyUrl")?;
    let urls = typed_strings(&object, "urls")?;
    let raw_type = typed_string(&object, "type")?;
    let no_proxy = typed_string(&object, "noProxy")?;
    let strict = typed_bool(&object, "strictProxy")?;
    let active = typed_bool(&object, "isActive")?;

    let mut updates = Obj::new();
    if let Some(name) = name {
        let name = name.trim();
        if name.is_empty() {
            return fail("name", "must not be empty");
        }
        updates.insert("name".into(), Value::String(name.to_owned()));
    }
    let mut effective = parse_type(&existing.r#type).unwrap_or_default();
    if let Some(raw) = &raw_type {
        effective = parse_type(raw).ok_or_else(|| FieldError {
            field: "type".into(),
            reason: format!("must be one of: {VALID_TYPES}"),
        })?;
        updates.insert("type".into(), Value::String(effective.clone()));
    }
    if proxy_url.is_some() || urls.is_some() {
        let mut single = String::new();
        if let Some(url) = &proxy_url {
            single = url.trim().to_owned();
            if single.is_empty() {
                return fail("proxyUrl", "must not be empty");
            }
        }
        let list = match &urls {
            Some(list) if list.is_empty() => return fail("urls", "must contain a proxy URL"),
            Some(list) => list.clone(),
            None => Vec::new(),
        };
        let resolved = resolve_single_url(&single, &list)?;
        let field = if proxy_url.is_some() {
            "proxyUrl"
        } else {
            "urls[0]"
        };
        validate_url(&resolved, &effective, field)?;
        updates.insert("proxyUrl".into(), Value::String(resolved));
    } else if raw_type.is_some()
        && let Some(current) = existing.urls.first().filter(|u| !u.is_empty())
    {
        validate_url(current, &effective, "type")?;
    }
    if let Some(no_proxy) = no_proxy {
        updates.insert("noProxy".into(), Value::String(no_proxy.trim().to_owned()));
    }
    if let Some(active) = active {
        updates.insert("isActive".into(), Value::Bool(active));
    }
    if let Some(strict) = strict {
        updates.insert("strictProxy".into(), Value::Bool(strict));
    }
    Ok(updates)
}

/// Go's validation envelope: the OpenAI error shape plus `reason` and `field`.
pub(super) fn error_response(error: &FieldError) -> axum::response::Response {
    use axum::{Json, http::StatusCode, response::IntoResponse};
    let message = if error.field.is_empty() {
        error.reason.clone()
    } else {
        format!("{}: {}", error.field, error.reason)
    };
    let mut body = serde_json::json!({
        "message": message,
        "type": "invalid_request_error",
        "code": "bad_request",
        "reason": error.reason,
    });
    if !error.field.is_empty() {
        body["field"] = Value::String(error.field.clone());
    }
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({"error": body})),
    )
        .into_response()
}
