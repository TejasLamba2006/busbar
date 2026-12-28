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
