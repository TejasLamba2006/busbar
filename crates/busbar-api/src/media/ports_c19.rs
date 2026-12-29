//! Go `ollama_local_tts_test.go` and `search_ssrf_test.go` (the pure URL resolver).

use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::Bytes,
    http::{StatusCode, Uri},
    routing::any,
};
use busbar_providers::registry::ProviderConfig;
use serde_json::{Value, json};

use crate::media::{
    engine_routes,
    guard::test_override,
    search_providers::resolve_search_url,
    test_support::{post, seed_connection, serve, state},
};

type Seen = Arc<Mutex<Vec<(String, String)>>>;

/// Upstream answering `audio` as `audio/wav` and recording `(path, model)`.
fn phonon_upstream(audio: &'static str) -> (Router, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let router = Router::new().fallback(any(move |uri: Uri, body: Bytes| {
        let log = log.clone();
        async move {
            let model = serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|value| value["model"].as_str().map(str::to_owned))
                .unwrap_or_default();
            log.lock().unwrap().push((uri.path().to_owned(), model));
            ([("content-type", "audio/wav")], audio)
        }
    }));
    (router, seen)
}

// go: internal/handlers/media/ollama_local_tts_test.go::TestHandleAudioSpeech_OllamaLocalPhonon
#[tokio::test]
async fn audio_speech_ollama_local_phonon() {
    // custom base URL
    let (router, seen) = phonon_upstream("RIFFfakephonon");
    let address = serve(router).await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-ollama-local-tts",
        "ollama-local",
        "none",
        1,
        json!({"apiKey": "none", "baseUrl": format!("http://{address}")}),
    );
    let (status, headers, body) = post(
        engine_routes(),
        &state,
        "/audio/speech",
        "application/json",
        br#"{"model":"ollama-local/phonon","input":"hello","voice":"alloy"}"#.to_vec(),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        [("/v1/audio/speech".to_owned(), "phonon".to_owned())]
    );
    assert_eq!(headers["content-type"], "audio/wav");
    assert_eq!(body, b"RIFFfakephonon");

    // registry default TTS URL: the media lane itself must mark a local-by-design provider's
    // loopback upstream safe, with the dial guard at its strictest.
    assert_eq!(
        busbar_providers::registry::get("ollama-local").and_then(|config| config.tts_url),
        Some("http://localhost:11434/v1/audio/speech")
    );
    let Ok(listener) = tokio::net::TcpListener::bind("127.0.0.1:11434").await else {
        return; // the default Ollama port is taken: nothing to assert
    };
    let (router, seen) = phonon_upstream("RIFFdefault");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let (_dir, state) = crate::media::test_support::state();
    seed_connection(
        &state,
        "conn-ollama-local-tts",
        "ollama-local",
        "none",
        1,
        json!({"apiKey": "none"}),
    );
    let _strict = test_override::force(false);
    let (status, _, body) = post(
        engine_routes(),
        &state,
        "/audio/speech",
        "application/json",
        br#"{"model":"ollama-local/phonon:en","input":"hello"}"#.to_vec(),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(body, b"RIFFdefault");
    // The tagged request forwards its resolved id verbatim (provider/model is what the branch strips).
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        [("/v1/audio/speech".to_owned(), "phonon:en".to_owned())]
    );
}

fn search_config(base: Option<&'static str>, search: &'static str) -> ProviderConfig {
    ProviderConfig {
        base_url: base,
        search_url: Some(search),
        ..ProviderConfig::EMPTY
    }
}

// go: internal/handlers/media/search_ssrf_test.go::TestResolveSearchURL_RejectsPrivateOverride
#[tokio::test]
async fn resolve_search_url_rejects_private_override() {
    let config = search_config(Some("http://localhost:4000"), "http://localhost:4000/search");
    let cases: [(&str, &str, Result<&str, &str>); 9] = [
        ("loopback ipv4", "http://127.0.0.1:8080/search", Err("search base URL is not allowed")),
        ("loopback hostname", "http://localhost/search", Err("search base URL is not allowed")),
        ("private rfc1918", "http://192.168.1.10/search", Err("search base URL is not allowed")),
        ("link-local", "http://169.254.169.254/search", Err("search base URL is not allowed")),
        ("cloud metadata", "http://169.254.169.254/latest/meta-data/", Err("search base URL is not allowed")),
        ("invalid scheme", "ftp://example.com/search", Err("invalid search base URL")),
        ("empty baseUrl falls back to registry default", "", Ok("http://localhost:4000/search")),
        ("public https allowed", "https://searx.example.com/search", Ok("https://searx.example.com/search")),
        ("public http allowed", "http://searx.example.com/search", Ok("http://searx.example.com/search")),
    ];
    for (name, base_url, want) in cases {
        let psd = json!({"baseUrl": base_url});
        let got = resolve_search_url(&config, Some(&psd), config.search_url.unwrap()).await;
        match want {
            Ok(url) => assert_eq!(got.as_deref(), Ok(url), "{name}"),
            Err(message) => {
                let error = got.expect_err(name);
                assert!(error.contains(message), "{name}: {error:?} lacks {message:?}");
            }
        }
    }
}

// go: internal/handlers/media/search_ssrf_test.go::TestResolveSearchURL_NilPsd_FallsBackToRegistry
#[tokio::test]
async fn resolve_search_url_nil_psd_falls_back_to_registry() {
    let config = search_config(Some("http://localhost:4000"), "http://localhost:4000/search");
    let got = resolve_search_url(&config, None, config.search_url.unwrap()).await;
    assert_eq!(got.as_deref(), Ok("http://localhost:4000/search"));
}

// go: internal/handlers/media/search_ssrf_test.go::TestResolveSearchURL_PublicHostnameAllowed
#[tokio::test]
async fn resolve_search_url_public_hostname_allowed() {
    let config = search_config(None, "http://localhost:4000/search");
    let psd = json!({"baseUrl": "https://public.searxng.example/search"});
    let got = resolve_search_url(&config, Some(&psd), config.search_url.unwrap()).await;
    assert_eq!(got.as_deref(), Ok("https://public.searxng.example/search"));
}

/// Jina Search through `jina-reader`: a GET without page bodies, answered in the shared result shape.
#[tokio::test]
async fn jina_search_reads_the_results_and_passes_errors_on() {
    for (reply, answer) in [
        (StatusCode::OK, r#"{"data":[{"title":"T","url":"https://example.com/a","description":"D","date":"2026-01-02"}]}"#),
        (StatusCode::PAYMENT_REQUIRED, r#"{"detail":"Payment required"}"#),
    ] {
        let seen: Arc<Mutex<Vec<(String, axum::http::HeaderMap, Bytes)>>> = Arc::default();
        let log = seen.clone();
        let address = serve(Router::new().fallback(axum::routing::get(move |uri: Uri, headers: axum::http::HeaderMap, body: Bytes| {
            let log = log.clone();
            async move {
                log.lock().unwrap().push((uri.to_string(), headers, body));
                (reply, [("content-type", "application/json")], answer)
            }
        })))
        .await;
        let (_dir, state) = state();
        seed_connection(&state, "conn-jina", "jina-reader", "apikey", 1, json!({"apiKey":"jina_test_key","allowPrivateNetworking":true}));
        let connection = state.repo.get_provider_connection_by_id("conn-jina").unwrap().unwrap();
        let caller = axum::http::HeaderMap::from_iter([(axum::http::header::ACCEPT, "text/plain".parse().unwrap())]);
        let (response, ..) = crate::media::forward_conn::attempt(
            &state, &connection, br#"{"model":"jina-reader","query":"open source","max_results":3}"#, "application/json",
            "jina-reader", "webSearch", &format!("http://{address}"), "GET", &caller,
        )
        .await;
        assert_eq!(response.status(), reply);
        let body: Value = serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap()).unwrap();
        {
            let calls = seen.lock().unwrap();
            let (uri, headers, sent) = &calls[0];
            assert_eq!(uri, "/open%20source?num=3");
            assert_eq!(headers["authorization"], "Bearer jina_test_key");
            assert_eq!(headers.get_all("accept").iter().collect::<Vec<_>>(), ["application/json"]);
            assert_eq!(headers["x-respond-with"], "no-content");
            assert!(sent.is_empty());
        }
        if reply != StatusCode::OK {
            assert_eq!(body["detail"], "Payment required");
            continue;
        }
        let hit = &body["results"][0];
        assert_eq!((&hit["title"], &hit["url"]), (&json!("T"), &json!("https://example.com/a")));
        assert_eq!((&hit["snippet"], &hit["published_at"]), (&json!("D"), &json!("2026-01-02")));
        assert_eq!(body["usage"]["search_cost_usd"], Value::Null);
    }
}

/// Each search API gets the query under its own name, with its own count and filters.
#[tokio::test]
async fn search_requests_use_the_names_of_each_provider() {
    let asked = r#"{"model":"m","query":"red cats","max_results":3,"country":"ID","domain_filter":["a.test","-b.test"]}"#;
    let cases = [
        ("serper", "POST", "/search", json!({"q": "red cats", "num": 3, "gl": "id"})),
        ("linkup", "POST", "/search", json!({"q": "red cats", "maxResults": 3, "depth": "standard", "outputType": "searchResults", "includeDomains": ["a.test"], "excludeDomains": ["b.test"]})),
        ("exa", "POST", "/search", json!({"query": "red cats", "numResults": 3, "contents": {"text": true, "highlights": true}, "includeDomains": ["a.test"], "excludeDomains": ["b.test"]})),
        ("google-pse", "GET", "/search?key=sk-1&cx=engine-1&q=red+cats&num=3&gl=id", Value::Null),
        ("searchapi", "GET", "/search?engine=google&q=red+cats&gl=id", Value::Null),
        ("searxng", "GET", "/search?q=red+cats&format=json&categories=general", Value::Null),
        ("tinyfish", "GET", "/search?query=red+cats&location=ID", Value::Null),
        ("xquik", "GET", "/search?q=red+cats&limit=3", Value::Null),
        ("youcom", "GET", "/search?query=red+cats&count=3&country=ID&include_domains=a.test&exclude_domains=b.test", Value::Null),
    ];
    for (provider, method, uri, body) in cases {
        let seen: Arc<Mutex<Vec<(String, Bytes)>>> = Arc::default();
        let log = seen.clone();
        let address = serve(Router::new().fallback(any(move |uri: Uri, body: Bytes| {
            log.lock().unwrap().push((uri.to_string(), body));
            async { "{}" }
        })))
        .await;
        let (_dir, state) = state();
        let data = json!({"apiKey": "sk-1", "allowPrivateNetworking": true, "providerSpecificData": {"cx": "engine-1"}});
        seed_connection(&state, "conn-1", provider, "apikey", 1, data);
        let connection = state.repo.get_provider_connection_by_id("conn-1").unwrap().unwrap();
        let (response, ..) = crate::media::forward_conn::attempt(
            &state, &connection, asked.as_bytes(), "application/json", provider, "webSearch",
            &format!("http://{address}/search"), method, &Default::default(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK, "{provider}");
        let calls = seen.lock().unwrap();
        assert_eq!(calls[0].0, uri, "{provider}");
        assert_eq!(serde_json::from_slice::<Value>(&calls[0].1).unwrap_or_default(), body, "{provider}");
    }
}
