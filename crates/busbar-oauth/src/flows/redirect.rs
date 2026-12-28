//! Callback URL resolution shared by the authorize/exchange handlers (Go `redirect.go`).

use axum::http::HeaderMap;

/// Last-resort host when a request carries none.
const DEFAULT_CALLBACK_HOST: &str = "localhost:8080";

pub(crate) const CODEX_REDIRECT_URI: &str = "http://localhost:1455/auth/callback";
pub(crate) const CHATGPT_REDIRECT_URI: &str = "http://127.0.0.1:1456/auth/callback";

/// Only absolute http(s) URLs with a host may override the callback, so a crafted value can never
/// inject `javascript:` / `data:` URLs into provider authorize links.
pub(crate) fn valid_redirect_uri(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|url| {
        url.host_str().is_some_and(|host| !host.is_empty())
            && matches!(url.scheme(), "http" | "https")
    })
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}

/// Host the dashboard was opened on, honouring reverse-proxy `X-Forwarded-Host`.
pub(crate) fn request_host(headers: &HeaderMap) -> String {
    if let Some(host) = header(headers, "x-forwarded-host")
        .split(',')
        .next()
        .map(str::trim)
        .filter(|host| !host.is_empty())
    {
        return host.to_owned();
    }
    match header(headers, "host") {
        "" => DEFAULT_CALLBACK_HOST.to_owned(),
        host => host.to_owned(),
    }
}

/// `https` only when a proxy says so (this process never terminates TLS for the dashboard).
pub(crate) fn request_scheme(headers: &HeaderMap) -> &'static str {
    let forwarded = header(headers, "x-forwarded-proto")
        .split(',')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if forwarded == "https" {
        "https"
    } else {
        "http"
    }
}

/// Authorize-step callback: an explicit valid `redirect_uri` wins, else derived from the request host.
pub(crate) fn callback_redirect_uri(redirect_uri: Option<&str>, headers: &HeaderMap) -> String {
    if let Some(value) = redirect_uri.map(str::trim)
        && valid_redirect_uri(value)
    {
        return value.to_owned();
    }
    format!(
        "{}://{}/callback",
        request_scheme(headers),
        request_host(headers)
    )
}

/// Exchange-step redirect: the value the frontend echoed back wins, else the request host.
pub(crate) fn exchange_redirect_uri(headers: &HeaderMap, camel: &str, snake: &str) -> String {
    for value in [camel, snake] {
        if !value.trim().is_empty() {
            return value.trim().to_owned();
        }
    }
    format!(
        "{}://{}/callback",
        request_scheme(headers),
        request_host(headers)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(host: &str) -> HeaderMap {
        let mut map = HeaderMap::new();
        map.insert("host", host.parse().unwrap());
        map
    }

    #[test]
    fn explicit_valid_override_wins_and_invalid_ones_are_ignored() {
        let map = headers("localhost:20130");
        assert_eq!(
            callback_redirect_uri(Some("http://localhost:9/callback"), &map),
            "http://localhost:9/callback"
        );
        for bad in ["javascript:alert(1)", "data:text/html,x", "/relative", ""] {
            assert_eq!(
                callback_redirect_uri(Some(bad), &map),
                "http://localhost:20130/callback",
                "{bad}"
            );
        }
    }

    #[test]
    fn forwarded_headers_shape_the_derived_callback() {
        let mut map = headers("internal:1");
        map.insert(
            "x-forwarded-host",
            "dash.example.com, other".parse().unwrap(),
        );
        map.insert("x-forwarded-proto", "HTTPS, http".parse().unwrap());
        assert_eq!(
            callback_redirect_uri(None, &map),
            "https://dash.example.com/callback"
        );
        assert_eq!(
            callback_redirect_uri(None, &HeaderMap::new()),
            "http://localhost:8080/callback"
        );
    }
}
