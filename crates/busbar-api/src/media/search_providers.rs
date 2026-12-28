use std::fmt;

use serde::Deserialize;
use url::Url;

use super::search_shared::{SearchInput, sanitize_query};

#[derive(Debug)]
pub(crate) struct SearchBuildError(&'static str);

impl fmt::Display for SearchBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

#[derive(Deserialize)]
struct DesearchInput {
    query: Option<String>,
    prompt: Option<String>,
    offset: Option<i64>,
}

pub(crate) fn get_search_url(
    provider: &str,
    target: &str,
    body: &[u8],
) -> Result<String, SearchBuildError> {
    match provider {
        "brave-search" => brave_url(target, body),
        "desearch" => desearch_url(target, body),
        "jina-reader" => jina_url(target, body),
        "specstream" => specstream_url(target, body),
        _ => Ok(target.to_owned()),
    }
}

/// Search lane URL for a connection (Go `resolveSearchURL`): a per-connection `baseUrl` override
/// must be a public http(s) URL, otherwise the registry's search URL, then the derived target.
pub(crate) async fn resolve_search_url(
    config: &busbar_providers::registry::ProviderConfig,
    psd: Option<&serde_json::Value>,
    target_url: &str,
) -> Result<String, String> {
    let override_url = psd
        .and_then(|psd| psd.get("baseUrl"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if !override_url.is_empty() {
        let parsed = Url::parse(override_url)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .ok_or_else(|| format!("invalid search base URL: {override_url:?}"))?;
        if parsed.host_str().is_none_or(str::is_empty) {
            return Err("invalid search base URL: empty host".into());
        }
        if super::guard::assert_public_url(override_url).await.is_err() {
            return Err(format!("search base URL is not allowed: {override_url:?}"));
        }
        return Ok(override_url.trim_end_matches('/').to_owned());
    }
    Ok(config.search_url.unwrap_or(target_url).to_owned())
}

fn parse<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, SearchBuildError> {
    serde_json::from_slice(body).map_err(|_| SearchBuildError("invalid search request"))
}

fn query(input: &SearchInput) -> Result<String, SearchBuildError> {
    input
        .query()
        .ok_or(SearchBuildError("missing query in search request"))
}

fn brave_url(target: &str, body: &[u8]) -> Result<String, SearchBuildError> {
    let input: SearchInput = parse(body)?;
    let query = query(&input)?;
    let mut url = Url::parse(target).map_err(|_| SearchBuildError("invalid search URL"))?;
    if input.search_type.as_deref() == Some("news") && url.path().ends_with("/web/search") {
        let path = url.path().trim_end_matches("/web/search").to_owned() + "/news/search";
        url.set_path(&path);
    }
    {
        // Go `url.Values.Set` + `Encode`: the owned keys replace existing values, and the query comes out sorted by key.
        let mut pairs = url
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect::<Vec<_>>();
        let mut set = |key: &str, value: String| {
            pairs.retain(|(existing, _)| existing != key);
            pairs.push((key.to_owned(), value));
        };
        set("q", query);
        set("count", input.max_results(20).to_string());
        if let Some(country) = input.country.as_deref().filter(|value| !value.is_empty()) {
            set("country", country.to_owned());
        }
        if let Some(language) = input.language.as_deref().filter(|value| !value.is_empty()) {
            set("search_lang", language.to_owned());
        }
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        url.query_pairs_mut().clear().extend_pairs(&pairs);
    }
    Ok(url.to_string())
}

fn desearch_url(target: &str, body: &[u8]) -> Result<String, SearchBuildError> {
    let input: DesearchInput = parse(body)?;
    let query: String = input
        .query
        .as_deref()
        .and_then(sanitize_query)
        .or_else(|| input.prompt.as_deref().and_then(sanitize_query))
        .ok_or(SearchBuildError("missing query in search request"))?;
    if input
        .offset
        .is_some_and(|offset| !(0..=100).contains(&offset))
    {
        return Err(SearchBuildError(
            "desearch search offset must be an integer between 0 and 100",
        ));
    }
    let mut url = Url::parse(target).map_err(|_| SearchBuildError("invalid search URL"))?;
    {
        let mut params = url.query_pairs_mut();
        params.clear();
        params.append_pair("query", &query);
        if let Some(offset) = input.offset {
            params.append_pair("start", &offset.to_string());
        }
    }
    Ok(url.to_string())
}

/// Jina takes the query in the path and one `site` per included domain.
fn jina_url(target: &str, body: &[u8]) -> Result<String, SearchBuildError> {
    let input: SearchInput = parse(body)?;
    let query = query(&input)?;
    let mut url = Url::parse(target).map_err(|_| SearchBuildError("invalid search URL"))?;
    url.path_segments_mut()
        .map_err(|()| SearchBuildError("invalid search URL"))?
        .pop_if_empty()
        .push(&query);
    let given = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
    let mut params = url.query_pairs_mut();
    params.append_pair("num", &input.max_results(20).to_string());
    for domain in input.domain_filter.iter().flatten().filter(|domain| !domain.starts_with('-')) {
        params.append_pair("site", domain);
    }
    if input.search_type.as_deref() == Some("news") {
        params.append_pair("type", "news");
    }
    if let Some(country) = given(&input.country) {
        params.append_pair("gl", &country.to_lowercase());
    }
    if let Some(language) = given(&input.language) {
        params.append_pair("hl", &language);
    }
    drop(params);
    Ok(url.into())
}

fn specstream_url(target: &str, body: &[u8]) -> Result<String, SearchBuildError> {
    let input: SearchInput = parse(body)?;
    let query = query(&input)?;
    let mut url = Url::parse(target).map_err(|_| SearchBuildError("invalid search URL"))?;
    {
        let existing = url
            .query_pairs()
            .filter(|(key, _)| !matches!(key.as_ref(), "q" | "num" | "speed"))
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect::<Vec<_>>();
        let mut params = url.query_pairs_mut();
        params.clear();
        for (key, value) in existing {
            params.append_pair(&key, &value);
        }
        params.append_pair("q", &query);
        params.append_pair("num", &input.max_results(20).to_string());
        if let Some(speed) = input.speed.as_deref().and_then(sanitize_query) {
            params.append_pair("speed", &speed);
        }
    }
    Ok(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::get_search_url;
    use url::Url;

    fn brave_url(target: &str, body: &str) -> Result<String, String> {
        get_search_url("brave-search", target, body.as_bytes()).map_err(|error| error.to_string())
    }

    #[test]
    fn jina_puts_the_query_in_the_path_and_repeats_site() {
        let build = |body: &str| get_search_url("jina-reader", "https://s.jina.ai", body.as_bytes()).map_err(|error| error.to_string());
        assert_eq!(
            build(r#"{"query":"open source/licensing?","max_results":50,"country":"ID","language":"id","domain_filter":["example.com","example.org","-spam.example"]}"#).unwrap(),
            "https://s.jina.ai/open%20source%2Flicensing%3F?num=20&site=example.com&site=example.org&gl=id&hl=id"
        );
        assert_eq!(build(r#"{"query":"x","search_type":"news"}"#).unwrap(), "https://s.jina.ai/x?num=5&type=news");
        assert!(build("{}").is_err());
    }

    // go: internal/handlers/media/brave_search_test.go::TestBraveSearchParams_MapsQueryParams
    #[test]
    fn maps_brave_query_parameters() {
        let cases = [
            (r#"{"model":"brave/search","query":"golang proxy","max_results":5}"#, "/web/search?count=5&q=golang+proxy"),
            (r#"{"query":"","prompt":"golang proxy"}"#, "/web/search?count=5&q=golang+proxy"),
            (r#"{"query":"x"}"#, "/web/search?count=5&q=x"),
            (r#"{"query":"x","max_results":100}"#, "/web/search?count=20&q=x"),
            (r#"{"query":"x","country":"US","language":"en"}"#, "/web/search?count=5&country=US&q=x&search_lang=en"),
            (r#"{"query":"x","search_type":"news"}"#, "/news/search?count=5&q=x"),
            (r#"{"query":"  a\tb\n "}"#, "/web/search?count=5&q=a+b"),
        ];
        for (body, suffix) in cases {
            let url = brave_url("https://api.search.brave.com/res/v1/web/search", body).unwrap();
            assert!(url.ends_with(suffix), "{url} should end with {suffix}");
        }
    }

    // go: internal/handlers/media/brave_search_test.go::TestBraveSearchParams_RejectsUnusableQuery
    #[test]
    fn rejects_unusable_brave_queries() {
        for body in [
            r#"{"model":"brave/search"}"#,
            r#"{"query":"   "}"#,
            r#"{"query":"\u0001\u0002"}"#,
        ] {
            assert!(brave_url("https://api.search.brave.com/res/v1/web/search", body).is_err());
        }
    }

    #[test]
    fn brave_url_preserves_existing_unowned_query_values() {
        let url = Url::parse(&brave_url("https://api.example/search?tenant=t1&q=old&count=44", r#"{"query":"new"}"#).unwrap()).unwrap();
        assert_eq!(url.query_pairs().find(|(k, _)| k == "tenant").unwrap().1.as_ref(), "t1");
    }

    #[test]
    fn brave_search_maps_provider_parameters() {
        let url = Url::parse(&get_search_url("brave-search", "https://api.example/res/v1/web/search?source=x", br#"{"query":" rust  lang ","max_results":99,"country":"US","language":"en","search_type":"news"}"#).unwrap()).unwrap();
        assert_eq!(url.path(), "/res/v1/news/search");
        assert_eq!(
            url.query_pairs().find(|(key, _)| key == "count").unwrap().1,
            "20"
        );
        assert_eq!(
            url.query_pairs().find(|(key, _)| key == "q").unwrap().1,
            "rust lang"
        );
        assert_eq!(
            url.query_pairs()
                .find(|(key, _)| key == "source")
                .unwrap()
                .1,
            "x"
        );
    }

    // go: internal/handlers/media/desearch_search_test.go::TestDesearchSearchParams
    #[test]
    fn desearch_maps_offset_and_refuses_out_of_range() {
        // (body, want query + start, or the error text the refusal must contain)
        let cases = [
            (r#"{"query":"golang generics"}"#, Ok(("golang generics", None))),
            (r#"{"query":"q","offset":10}"#, Ok(("q", Some("10")))),
            (r#"{"prompt":"fallback q"}"#, Ok(("fallback q", None))),
            (r#"{"query":"q","offset":-1}"#, Err("between 0 and 100")),
            (r#"{"query":"q","offset":101}"#, Err("between 0 and 100")),
            (r#"{"offset":0}"#, Err("missing query")),
        ];
        for (body, want) in cases {
            let result = get_search_url("desearch", "https://api.desearch.ai/web", body.as_bytes());
            match want {
                Ok((want_query, want_start)) => {
                    let url = Url::parse(&result.unwrap()).unwrap();
                    let params = url.query_pairs().collect::<std::collections::HashMap<_, _>>();
                    assert_eq!(params.get("query").map(|value| value.as_ref()), Some(want_query), "{body}");
                    assert_eq!(params.get("start").map(|value| value.as_ref()), want_start, "{body}");
                    assert_eq!(params.len(), 1 + usize::from(want_start.is_some()), "{body}");
                }
                Err(expected) => {
                    let error = result.unwrap_err().to_string();
                    assert!(error.contains(expected), "{body}: {error}");
                }
            }
        }
    }

    #[test]
    fn specstream_caps_results_and_forwards_speed() {
        let url = Url::parse(
            &get_search_url(
                "specstream",
                "https://api.example/search",
                br#"{"query":"lookup","max_results":40,"speed":"fast"}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            url.query_pairs().find(|(key, _)| key == "num").unwrap().1,
            "20"
        );
        assert_eq!(
            url.query_pairs().find(|(key, _)| key == "speed").unwrap().1,
            "fast"
        );
    }

    // go: internal/handlers/media/specstream_search_test.go::TestSpecStreamSearchParamsIsTheQueryStringSpecStreamReads
    #[test]
    fn specstream_maps_query_and_omits_gateway_fields() {
        let url = Url::parse(
            &get_search_url(
                "specstream",
                "https://api.specstream.ai/v1/web-search",
                br#"{"query":"golang generics","max_results":7}"#,
            )
            .unwrap(),
        )
        .unwrap();
        let params = url.query_pairs().collect::<std::collections::HashMap<_, _>>();
        assert_eq!(params.get("q").map(|value| value.as_ref()), Some("golang generics"));
        assert_eq!(params.get("num").map(|value| value.as_ref()), Some("7"));
        for key in ["max_results", "query", "prompt", "country", "language"] {
            assert!(!params.contains_key(key), "leaked {key}");
        }
    }

    // go: internal/handlers/media/specstream_search_test.go::TestSpecStreamSearchParamsDefaults
    #[test]
    fn specstream_defaults_count_and_omits_speed() {
        let url = Url::parse(
            &get_search_url("specstream", "https://api.specstream.ai/v1/web-search", br#"{"query":"x"}"#)
                .unwrap(),
        )
        .unwrap();
        let params = url.query_pairs().collect::<std::collections::HashMap<_, _>>();
        assert_eq!(params.get("num").map(|value| value.as_ref()), Some("5"));
        assert_eq!(params.get("q").map(|value| value.as_ref()), Some("x"));
        assert!(!params.contains_key("speed"));
    }

    // go: internal/handlers/media/specstream_search_test.go::TestSpecStreamSearchParamsCapsNum
    #[test]
    fn specstream_caps_requested_count() {
        let url = Url::parse(
            &get_search_url(
                "specstream",
                "https://api.specstream.ai/v1/web-search",
                br#"{"query":"x","max_results":500}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            url.query_pairs().find(|(key, _)| key == "num").unwrap().1,
            "20"
        );
    }

    // go: internal/handlers/media/specstream_search_test.go::TestSpecStreamSearchParamsForwardsSpeed
    #[test]
    fn specstream_forwards_speed() {
        let url = Url::parse(
            &get_search_url(
                "specstream",
                "https://api.specstream.ai/v1/web-search",
                br#"{"query":"x","speed":"fast"}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            url.query_pairs().find(|(key, _)| key == "speed").unwrap().1,
            "fast"
        );
    }

    // go: internal/handlers/media/specstream_search_test.go::TestSpecStreamSearchParamsFallsBackToPrompt
    #[test]
    fn specstream_falls_back_to_prompt() {
        let url = Url::parse(
            &get_search_url(
                "specstream",
                "https://api.specstream.ai/v1/web-search",
                br#"{"prompt":"hello there"}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            url.query_pairs().find(|(key, _)| key == "q").unwrap().1,
            "hello there"
        );
    }

    // go: internal/handlers/media/specstream_search_test.go::TestSpecStreamSearchParamsRefusesAnUnusableQuery
    #[test]
    fn specstream_refuses_unusable_query() {
        assert!(get_search_url(
            "specstream",
            "https://api.specstream.ai/v1/web-search",
            br#"{"query":"\u0001"}"#
        )
        .is_err());
        assert!(get_search_url("specstream", "https://api.specstream.ai/v1/web-search", b"{}")
            .is_err());
    }

    // go: internal/handlers/media/specstream_search_test.go::TestSpecStreamSearchParamsKeepsTheExistingQuery
    #[test]
    fn specstream_keeps_unowned_query_parameters() {
        let url = Url::parse(
            &get_search_url(
                "specstream",
                "https://api.specstream.ai/v1/web-search?tenant=t1&q=old&num=8",
                br#"{"query":"x"}"#,
            )
            .unwrap(),
        )
        .unwrap();
        let params = url.query_pairs().collect::<std::collections::HashMap<_, _>>();
        assert_eq!(params.get("tenant").map(|value| value.as_ref()), Some("t1"));
        assert_eq!(params.get("q").map(|value| value.as_ref()), Some("x"));
        assert_eq!(params.get("num").map(|value| value.as_ref()), Some("5"));
    }

    #[test]
    fn brave_replaces_owned_parameters_and_preserves_other_query_parameters() {
        let brave = Url::parse(
            &get_search_url(
                "brave-search",
                "https://api.example/search?stale=1&q=old&count=44",
                br#"{"query":"fresh"}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(brave.query_pairs().count(), 3);
        assert_eq!(
            brave
                .query_pairs()
                .find(|(key, _)| key == "stale")
                .unwrap()
                .1,
            "1"
        );
        assert_eq!(
            brave.query_pairs().find(|(key, _)| key == "q").unwrap().1,
            "fresh"
        );
        assert_eq!(
            brave
                .query_pairs()
                .find(|(key, _)| key == "count")
                .unwrap()
                .1,
            "5"
        );
        let desearch = Url::parse(
            &get_search_url(
                "desearch",
                "https://api.example/search?stale=1",
                br#"{"query":"fresh","offset":0}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(desearch.query_pairs().count(), 2);
        assert_eq!(
            desearch
                .query_pairs()
                .find(|(key, _)| key == "start")
                .unwrap()
                .1,
            "0"
        );
    }

    #[test]
    fn brave_query_refuses_controls_and_preserves_search_defaults() {
        assert!(
            get_search_url(
                "brave-search",
                "https://api.example/search",
                br#"{"query":"bad\u001bquery"}"#
            )
            .is_err()
        );
        let url = Url::parse(
            &get_search_url(
                "brave-search",
                "https://api.example/search",
                br#"{"query":"lookup","max_results":0}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            url.query_pairs().find(|(key, _)| key == "count").unwrap().1,
            "5"
        );
    }
}
