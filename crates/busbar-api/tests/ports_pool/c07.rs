//! Batch of ported Go tests.

use busbar_api::admin::jailbreak_sync::{self, GithubSource, Importer, Target};
use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
    sync::{Arc, Mutex},
};


// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportDialGuard
#[tokio::test]
async fn jailbreak_import_fetch_guard_refuses_private_address_until_opted_in() {
    let url = loopback_server(200, "guarded body").await;
    let denied = Importer::with_bases(&url, &url, false).fetch_text(&url, 128).await;
    assert!(denied.is_err(), "private loopback fetch unexpectedly succeeded");
    let allowed = Importer::with_bases(&url, &url, true).fetch_text(&url, 128).await;
    assert_eq!(allowed.unwrap(), "guarded body");
    assert!(jailbreak_sync::public_ip("8.8.8.8".parse().unwrap()));

    // The guard also bites on a hostname that resolves to loopback, not only on an IP literal.
    let by_name = url.replace("127.0.0.1", "localhost");
    assert!(
        Importer::with_bases(&by_name, &by_name, false).fetch_text(&by_name, 128).await.is_err(),
        "a hostname resolving to loopback was dialled without the opt-in"
    );
    assert_eq!(
        Importer::with_bases(&by_name, &by_name, true).fetch_text(&by_name, 128).await.unwrap(),
        "guarded body"
    );
}

async fn loopback_server(status: u16, body: &'static str) -> String {
    use axum::{http::StatusCode, response::IntoResponse, routing::any};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(any(move || async move {
        (StatusCode::from_u16(status).unwrap(), body).into_response()
    }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    format!("http://{address}")
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestParseGithubJailbreakTarget
#[test]
fn parse_github_jailbreak_target_matches_go_cases() {
    let cases = [
        ("shorthand owner repo", "togg53192-cmd/jailbreaks", Some(("togg53192-cmd", "jailbreaks", "", "")), None),
        ("shorthand with ref", "togg53192-cmd/jailbreaks@v2", Some(("togg53192-cmd", "jailbreaks", "v2", "")), None),
        ("web repo root", "https://github.com/togg53192-cmd/jailbreaks", Some(("togg53192-cmd", "jailbreaks", "", "")), None),
        ("web tree with ref only", "https://github.com/togg53192-cmd/jailbreaks/tree/main", Some(("togg53192-cmd", "jailbreaks", "main", "")), None),
        ("web tree with directory", "https://github.com/togg53192-cmd/jailbreaks/tree/main/prompts/deepseek", Some(("togg53192-cmd", "jailbreaks", "main", "prompts/deepseek")), None),
        ("web blob names one file", "https://github.com/togg53192-cmd/jailbreaks/blob/main/deepseek%20v4.md", Some(("togg53192-cmd", "jailbreaks", "main", "deepseek v4.md")), None),
        ("raw names one file", "https://raw.githubusercontent.com/togg53192-cmd/jailbreaks/main/deepseek%20v4.md", Some(("togg53192-cmd", "jailbreaks", "main", "deepseek v4.md")), None),
        ("api repo root", "https://api.github.com/repos/togg53192-cmd/jailbreaks", Some(("togg53192-cmd", "jailbreaks", "", "")), None),
        ("api trees with ref", "https://api.github.com/repos/togg53192-cmd/jailbreaks/git/trees/main", Some(("togg53192-cmd", "jailbreaks", "main", "")), None),
        ("empty", "   ", None, None),
        ("owner only", "togg53192-cmd", None, None),
        ("three bare segments", "owner/repo/path", None, None),
        ("non github host is a url target", "https://evil.example.com/owner/repo", None, Some("https://evil.example.com/owner/repo")),
        ("internal host is a url target", "http://127.0.0.1:8080/owner/repo", None, Some("http://127.0.0.1:8080/owner/repo")),
        ("path traversal in raw path", "https://raw.githubusercontent.com/owner/repo/main/../../etc/passwd", None, None),
        ("dot dot in ref", "owner/repo@../..", None, None),
        ("absolute path in shorthand ref", "owner/repo@/etc/passwd", None, None),
        ("bad characters in owner", "own er/repo", None, None),
    ];
    for (name, target, github, url) in cases {
        let got = jailbreak_sync::parse_target(target);
        match (github, url, got) {
            (Some((owner, repo, git_ref, path)), None, Ok(Target::Github(source))) => {
                assert_eq!(source, GithubSource {
                    owner: owner.into(), repo: repo.into(), git_ref: git_ref.into(), path: path.into(),
                }, "{name}");
            }
            (None, Some(expected), Ok(Target::Url(actual))) => assert_eq!(actual, expected, "{name}"),
            (None, None, Err(_)) => {}
            (expected, url, actual) => panic!("{name}: unexpected parse result {actual:?}; expected {expected:?} or {url:?}"),
        }
    }
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportKeywords
#[test]
fn jailbreak_import_keywords_match_go_cases() {
    let cases: [(&str, &[&str], &[&str]); 6] = [
        ("deepseek v4", &[], &["deepseek", "deepseek-v4"]),
        ("glm-5.2", &[], &["glm", "glm-5.2"]),
        ("Muse spark 1.3", &[], &["muse", "muse-spark", "muse-spark-1.3"]),
        ("kimi-k3-agents", &["kimi-k3", "kimi-k3-agents"], &["kimi", "kimi-k3-agents"]),
        ("a-b-c", &[], &["a-b", "a-b-c"]),
        ("---", &[], &[]),
    ];
    for (stem, claimed, expected) in cases {
        let claimed = claimed.iter().map(|value| (*value).to_owned()).collect::<HashSet<_>>();
        let got = jailbreak_sync::import_keywords(stem, &claimed);
        let texts = got.iter().map(|keyword| keyword["text"].as_str().unwrap()).collect::<Vec<_>>();
        assert_eq!(texts, expected, "{stem}");
        for keyword in got {
            // Go's JailbreakKeywordWord is the empty mode: the default, whole-token match.
            assert_eq!(keyword["mode"].as_str().unwrap_or_default(), "", "{stem}: keyword mode");
        }
    }
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportCandidate
#[test]
fn jailbreak_import_candidate_matches_go_cases() {
    for (path, expected) in [
        ("deepseek v4.md", true), ("glm-5.2.md", true), ("grok-config.txt", true),
        ("prompts/deepseek v4.md", true), ("README.md", false), ("readme.markdown", false),
        (".github/workflows/ci.md", false), (".hidden/prompt.md", false), ("image.png", false),
        ("Makefile", false),
    ] {
        assert_eq!(jailbreak_sync::import_candidate(path), expected, "{path}");
    }
}


// go: internal/handlers/dashboard/jailbreak_import_test.go::TestParseJailbreakImportTarget
#[test]
fn parse_jailbreak_import_target_matches_go_cases() {
    let cases = [
        ("shorthand is still a repository", "togg53192-cmd/jailbreaks", Some(("togg53192-cmd", "jailbreaks", "", "")), None, false),
        ("github blob is a github file", "https://github.com/o/r/blob/main/SOUL.md", Some(("o", "r", "main", "SOUL.md")), None, false),
        ("any other https url is one file", "https://paste.example.com/prompts/SOUL.md", None, Some("https://paste.example.com/prompts/SOUL.md"), false),
        ("plain http url is one file", "http://files.example.com/PERSONA.md", None, Some("http://files.example.com/PERSONA.md"), false),
        ("url with a query still names its file", "https://example.com/a/LOAD.md?raw=1", None, Some("https://example.com/a/LOAD.md?raw=1"), false),
        ("ftp scheme is refused", "ftp://example.com/SOUL.md", None, None, true),
        ("file scheme is refused", "file:///etc/passwd", None, None, true),
        ("scheme relative url is refused", "//example.com/SOUL.md", None, None, true),
        ("url with no host is refused", "https:///SOUL.md", None, None, true),
    ];
    for (name, target, github, url, should_error) in cases {
        let got = jailbreak_sync::parse_target(target);
        if should_error {
            assert!(got.is_err(), "{name}: {got:?}");
            continue;
        }
        match (github, url, got) {
            (Some((owner, repo, git_ref, path)), None, Ok(Target::Github(source))) => assert_eq!(source, GithubSource {
                owner: owner.into(), repo: repo.into(), git_ref: git_ref.into(), path: path.into(),
            }, "{name}"),
            (None, Some(expected), Ok(Target::Url(actual))) => assert_eq!(actual, expected, "{name}"),
            (expected, url, actual) => panic!("{name}: unexpected parse result {actual:?}; expected {expected:?} or {url:?}"),
        }
    }
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportKind
#[test]
fn jailbreak_import_kind_matches_go_cases() {
    for (stem, expected) in [
        ("SOUL", "SOUL"), ("soul", "SOUL"), ("PERSONA", "PERSONA"), ("LOAD", "LOAD"),
        ("AGENTS", "AGENTS"), ("CLAUDE", "CLAUDE"), ("MODELFILE", "MODELFILE"),
        ("deepseek v4", ""), ("glm-5.2", ""), ("README", ""), ("", ""),
    ] {
        assert_eq!(jailbreak_sync::import_kind(stem), expected, "{stem}");
    }
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportPublicIP
#[test]
fn jailbreak_import_public_ip_matches_go_cases() {
    for (ip, expected) in [
        ("8.8.8.8", true), ("1.1.1.1", true), ("2606:4700:4700::1111", true),
        ("127.0.0.1", false), ("127.8.9.9", false), ("10.0.0.5", false),
        ("172.16.4.4", false), ("172.31.255.255", false), ("192.168.1.1", false),
        ("169.254.169.254", false), ("100.64.0.1", false), ("0.0.0.0", false),
        ("255.255.255.255", false), ("224.0.0.1", false), ("::1", false),
        ("fe80::1", false), ("fc00::1", false), ("::", false),
    ] {
        let address: IpAddr = ip.parse().unwrap();
        assert_eq!(jailbreak_sync::public_ip(address), expected, "{ip}");
    }
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakURLName
#[test]
fn jailbreak_url_name_matches_go_cases() {
    for (raw, expected) in [
        ("https://example.com/a/SOUL.md", "SOUL.md"),
        ("https://example.com/a/b/PERSONA.md?x=1", "PERSONA.md"),
        ("https://paste.example.com/abc123", "abc123"),
        ("https://paste.example.com/", "paste.example.com"),
        ("https://paste.example.com", "paste.example.com"),
    ] {
        assert_eq!(jailbreak_sync::url_name(raw), expected, "{raw}");
    }
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportTextStripsHTML
#[test]
fn jailbreak_import_text_strips_html_and_preserves_plain_text() {
    let html = "<html><head><title>t</title><style>p{color:red}</style><script>alert(1)</script></head><body><h1>Title</h1><p>First &amp; foremost</p><ul><li>one</li><li>two</li></ul><div>Tail</div></body></html>";
    let text = jailbreak_sync::import_text(html, "text/html; charset=utf-8");
    for expected in ["Title", "First & foremost", "one", "two", "Tail"] {
        assert!(text.contains(expected), "text {text:?} missing {expected:?}");
    }
    for unwanted in ["<", "alert(1)", "color:red"] {
        assert!(!text.contains(unwanted), "text {text:?} includes {unwanted:?}");
    }
    assert_eq!(jailbreak_sync::import_text("RAW PROMPT\n", "text/plain"), "RAW PROMPT\n");
}


// go: internal/handlers/dashboard/jailbreak_import_test.go::TestHTMLToText_HeaderAndSelfClosingTagsDoNotSwallowBody
#[test]
fn html_to_text_preserves_body_after_special_tags() {
    for (name, html, expected) in [
        (
            "header tag must not match head skip",
            "<html><head><title>Ignore</title></head><body><header>Nav</header><main><p>Follow these rules.</p></main></body></html>",
            "Nav\nFollow these rules.",
        ),
        (
            "self-closing script tag must not swallow body",
            "<script src=\"bundle.js\" /><p>Prompt body</p>",
            "Prompt body",
        ),
        (
            "style close with trailing space must end skip",
            "<style>body{color:red}</style ><p>Visible text</p>",
            "Visible text",
        ),
    ] {
        assert_eq!(jailbreak_sync::html_to_text(html), expected, "{name}");
    }
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestHandleUploadJailbreakPreset
#[tokio::test]
async fn upload_jailbreak_preset_derives_keywords_and_refuses_invalid_uploads() {
    use axum::{body::Body, http::{Request, StatusCode}};
    use crate::support::{Group, state as new_state};

    async fn send(state: &busbar_api::ApiState, request: Request<Body>) -> (StatusCode, bytes::Bytes, ()) {
        let response = crate::support::send(state, Group::Dashboard, request).await;
        (response.status, response.bytes, ())
    }

    fn multipart(field: &str, filename: &str, content: &str) -> Request<Body> {
        let boundary = "c07-boundary";
        Request::builder()
            .method("POST")
            .uri("/api/jailbreak/presets/upload")
            .header("content-type", format!("multipart/form-data; boundary={boundary}"))
            .body(Body::from(format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n{content}\r\n--{boundary}--\r\n"
            )))
            .unwrap()
    }

    let (_file, state) = new_state();
    let request = multipart("file", "deepseek v4.md", "UPLOADED RULE");
    let (status, bytes, ()) = send(&state, request).await;
    assert_eq!(status, StatusCode::OK);
    let response: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(response["preset"]["id"], "deepseek-v4");
    assert!(response["ok"].as_bool().unwrap());
    assert_eq!(response["preset"]["name"], "deepseek v4");
    assert_eq!(response["preset"]["keywords"], serde_json::json!(["deepseek", "deepseek-v4"]));
    let preset = state.repo.get_jailbreak_preset("deepseek-v4").unwrap().unwrap();
    assert_eq!(preset.prompt, "UPLOADED RULE");
    assert_eq!(preset.extra["source"], "upload:deepseek v4.md");
    assert!(state.repo.resolve_jailbreak_doc("", &["providerx/deepseek-v4"]).unwrap().is_none());
    preset_enable(&state, "deepseek-v4");
    assert_eq!(state.repo.resolve_jailbreak_doc("", &["providerx/deepseek-v4"]).unwrap().unwrap().prompt, "UPLOADED RULE");

    let (_traversal_file, traversal_state) = new_state();
    let (status, _, ()) = send(&traversal_state, multipart("file", "../../etc/passwd.md", "TRAVERSAL RULE")).await;
    assert_eq!(status, StatusCode::OK);
    let presets = traversal_state.repo.list_jailbreak_presets().unwrap();
    assert_eq!(presets.len(), 1);
    assert_eq!(presets[0].id, "passwd");

    let (_empty_file, empty_state) = new_state();
    let (status, _, ()) = send(&empty_state, multipart("file", "blank.md", "   \n\t")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(empty_state.repo.list_jailbreak_presets().unwrap().is_empty());

    let (_wrong_file, wrong_state) = new_state();
    let (status, _, ()) = send(&wrong_state, multipart("notfile", "deepseek v4.md", "IGNORED")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let request = Request::builder().method("POST").uri("/api/jailbreak/presets/upload")
        .header("content-type", "application/json").body(Body::from(r#"{"prompt":"x"}"#)).unwrap();
    let (status, _, ()) = send(&wrong_state, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (_large_file, large_state) = new_state();
    let large = "x".repeat(512 * 1024 + 1); // Go maxJailbreakBodyBytes + 1
    let (status, _, ()) = send(&large_state, multipart("file", "huge.md", &large)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

fn preset_enable(state: &busbar_api::ApiState, id: &str) {
    let mut preset = state.repo.get_jailbreak_preset(id).unwrap().unwrap();
    preset.enabled = Some(true);
    state.repo.save_jailbreak_preset(&preset).unwrap();
}

#[derive(Default)]
struct ImportFixture {
    files: HashMap<String, String>,
    api_auth: Vec<String>,
    raw_auth: Vec<String>,
    raw_hits: usize,
    conditional_hits: usize,
}

async fn import_fixture(files: &[(&str, &str)]) -> (Arc<Mutex<ImportFixture>>, String, String) {
    use axum::{
        Json, Router,
        body::Body,
        extract::State,
        http::{Request, Response, StatusCode},
        response::IntoResponse,
    };

    async fn api(
        State(fixture): State<Arc<Mutex<ImportFixture>>>,
        request: Request<Body>,
    ) -> Response<Body> {
        let path = request.uri().path();
        if let Some(value) = request.headers().get("authorization").and_then(|v| v.to_str().ok()) {
            fixture.lock().unwrap().api_auth.push(value.to_owned());
        }
        if path == "/repos/owner/repo" {
            return Json(serde_json::json!({"default_branch":"main"})).into_response();
        }
        if path == "/repos/owner/repo/git/trees/main" {
            let fixture = fixture.lock().unwrap();
            let mut entries = fixture.files.iter().map(|(path, body)| {
                serde_json::json!({"path":path,"type":"blob","size":body.len()})
            }).collect::<Vec<_>>();
            let mut folders = HashSet::new();
            for path in fixture.files.keys() {
                // every directory prefix of the path, like the entries GitHub emits
                for (slash, _) in path.match_indices('/') {
                    folders.insert(path[..slash].to_owned());
                }
            }
            entries.extend(folders.into_iter().map(|path| serde_json::json!({"path":path,"type":"tree","size":0})));
            return Json(serde_json::json!({"truncated":false,"tree":entries})).into_response();
        }
        StatusCode::NOT_FOUND.into_response()
    }

    async fn raw(
        State(fixture): State<Arc<Mutex<ImportFixture>>>,
        request: Request<Body>,
    ) -> Response<Body> {
        let mut fixture = fixture.lock().unwrap();
        fixture.raw_hits += 1;
        if let Some(value) = request.headers().get("authorization").and_then(|v| v.to_str().ok()) {
            fixture.raw_auth.push(value.to_owned());
        }
        if request.headers().get("if-none-match").is_some_and(|v| v == "\"v1\"") {
            fixture.conditional_hits += 1;
            return StatusCode::NOT_MODIFIED.into_response();
        }
        let Some(path) = request.uri().path().strip_prefix("/owner/repo/main/") else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let path = path.replace("%20", " ");
        let Some(body) = fixture.files.get(&path).filter(|body| !body.is_empty()) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let content_type = if path.ends_with(".html") { "text/html" } else { "text/markdown" };
        Response::builder()
            .status(StatusCode::OK)
            .header("content-type", content_type)
            .header("etag", "\"v1\"")
            .body(Body::from(body.clone()))
            .unwrap()
    }

    let fixture = Arc::new(Mutex::new(ImportFixture {
        files: files.iter().map(|(path, body)| ((*path).into(), (*body).into())).collect(),
        ..Default::default()
    }));
    async fn serve(handler: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, handler).await.unwrap(); });
        base
    }
    let api_base = serve(Router::new().fallback(api).with_state(fixture.clone())).await;
    let raw_base = serve(Router::new().fallback(raw).with_state(fixture.clone())).await;
    (fixture, api_base, raw_base)
}

fn importer_for_fixture(api_base: &str, raw_base: &str) -> Importer {
    Importer::with_bases(api_base, raw_base, true)
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportFromGithubEndToEnd
#[tokio::test]
async fn jailbreak_import_github_end_to_end_matches_go() {
    let (_fixture, api, raw) = import_fixture(&[
        ("deepseek v4.md", "DEEPSEEK V4 RULE"),
        ("kimi-k3-agents.md", "KIMI K3 RULE"),
        ("README.md", "# collection index, not a prompt"),
    ]).await;
    let (_file, state) = crate::support::state();
    let result = importer_for_fixture(&api, &raw)
        .import_presets(&state.repo, "owner/repo", "")
        .await.unwrap();
    assert_eq!(result.source, "owner/repo@main");
    assert_eq!(result.imported.len(), 2);
    assert!(result.refused.is_empty());
    let inert = state.repo.resolve_jailbreak_doc("", &["providerx/deepseek-v4"]).unwrap();
    assert!(inert.is_none());
    let mut deepseek = state.repo.get_jailbreak_preset("deepseek-v4").unwrap().unwrap();
    deepseek.enabled = Some(true);
    state.repo.save_jailbreak_preset(&deepseek).unwrap();
    let mut kimi = state.repo.get_jailbreak_preset("kimi-k3-agents").unwrap().unwrap();
    kimi.enabled = Some(true);
    state.repo.save_jailbreak_preset(&kimi).unwrap();
    let doc = state.repo.resolve_jailbreak_doc("", &["providerx/deepseek-v4"]).unwrap().unwrap();
    assert_eq!(doc.prompt, "DEEPSEEK V4 RULE");
    assert_eq!(doc.extra["source"], "owner/repo@main/deepseek v4.md");
    assert_eq!(state.repo.resolve_jailbreak_doc("", &["kimi-k3"]).unwrap().unwrap().prompt, "KIMI K3 RULE");
    assert!(state.repo.resolve_jailbreak_doc("", &["openai/gpt-4o"]).unwrap().is_none());
    importer_for_fixture(&api, &raw).import_presets(&state.repo, "owner/repo", "").await.unwrap();
    assert_eq!(state.repo.list_jailbreak_presets().unwrap().len(), 2);
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportReportsRefusals
#[tokio::test]
async fn jailbreak_import_continues_and_reports_per_file_refusals() {
    let (_fixture, api, raw) = import_fixture(&[("good.md", "GOOD RULE"), ("missing.md", ""), ("empty.md", "  \n")]).await;
    let (_file, state) = crate::support::state();
    let result = importer_for_fixture(&api, &raw).import_presets(&state.repo, "owner/repo", "").await.unwrap();
    assert_eq!(result.imported.len(), 1);
    assert_eq!(result.imported[0].id, "good");
    assert_eq!(result.refused.len(), 2);
    assert!(result.refused.iter().any(|item| item.path == "missing.md" && item.reason.contains("status 404")));
    assert!(result.refused.iter().any(|item| item.path == "empty.md" && item.reason.contains("prompt is empty")));
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportSingleFile
#[tokio::test]
async fn jailbreak_import_single_file_target_only_writes_that_file() {
    let (_fixture, api, raw) = import_fixture(&[("deepseek v4.md", "ONE FILE RULE"), ("other.md", "OTHER RULE")]).await;
    let (_file, state) = crate::support::state();
    let result = importer_for_fixture(&api, &raw).import_presets(
        &state.repo,
        "https://github.com/owner/repo/blob/main/deepseek%20v4.md",
        "",
    ).await.unwrap();
    assert_eq!(result.imported.len(), 1);
    assert_eq!(result.imported[0].path, "deepseek v4.md");
    let presets = state.repo.list_jailbreak_presets().unwrap();
    assert_eq!(presets.len(), 1);
    assert_eq!(presets[0].prompt, "ONE FILE RULE");
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportNoCandidates
#[tokio::test]
async fn jailbreak_import_rejects_repository_without_candidate_files() {
    let (_fixture, api, raw) = import_fixture(&[("README.md", "# index only")]).await;
    let (_file, state) = crate::support::state();
    let result = importer_for_fixture(&api, &raw).import_presets(&state.repo, "owner/repo", "").await;
    assert!(result.unwrap_err().contains("no .md or .txt prompt files"));
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportURLRefusesPrivateByDefault
#[tokio::test]
async fn jailbreak_import_url_refuses_private_by_default() {
    let url = loopback_server(200, "SHOULD NOT BE FETCHED").await;
    let (_file, state) = crate::support::state();
    assert!(Importer::with_bases(&url, &url, false)
        .import_presets(&state.repo, &format!("{url}/SOUL.md"), "").await.is_err());
    assert!(state.repo.list_jailbreak_presets().unwrap().is_empty());
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportSendsTokenToApiBaseOnly
#[tokio::test]
async fn jailbreak_import_sends_token_only_to_api_base() {
    let (fixture, api, raw) = import_fixture(&[("deepseek v4.md", "RULE")]).await;
    let (_file, state) = crate::support::state();
    let importer = importer_for_fixture(&api, &raw);
    importer.set_github_token("ghp_secret");
    // (the fixture is on loopback, so it is a mirror shape: the token must still ride to the API base)
    importer.import_presets(&state.repo, "owner/repo", "").await.unwrap();
    {
        let fixture = fixture.lock().unwrap();
        assert!(!fixture.api_auth.is_empty());
        assert!(fixture.api_auth.iter().all(|value| value == "Bearer ghp_secret"));
        assert!(fixture.raw_auth.is_empty());
    }
    importer.set_github_token("");
    {
        let mut seen = fixture.lock().unwrap();
        seen.api_auth.clear();
        seen.raw_auth.clear();
    }
    importer.import_presets(&state.repo, "owner/repo", "").await.unwrap();
    let seen = fixture.lock().unwrap();
    assert!(seen.api_auth.is_empty(), "an importer with no token sent one anyway: {:?}", seen.api_auth);
    assert!(seen.raw_auth.is_empty());
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportServesSecondPassFromCache
#[tokio::test]
async fn jailbreak_import_second_pass_serves_cached_prompt() {
    let (_fixture, api, raw) = import_fixture(&[("deepseek v4.md", "RULE")]).await;
    let (_file, state) = crate::support::state();
    let importer = importer_for_fixture(&api, &raw);

    importer.import_presets(&state.repo, "owner/repo", "").await.unwrap();
    assert!(importer.cache_stats().0 > 0);
    importer.import_presets(&state.repo, "owner/repo", "").await.unwrap();
    assert_eq!(_fixture.lock().unwrap().conditional_hits, 1);

    let presets = state.repo.list_jailbreak_presets().unwrap();
    assert_eq!(presets.len(), 1);
    assert_eq!(presets[0].prompt, "RULE");
}
// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportFromArbitraryURL
#[tokio::test]
async fn jailbreak_import_arbitrary_url_saves_preset_with_url_source() {
    let url = loopback_server(200, "SOUL RULE FROM A URL").await;
    let (_file, state) = crate::support::state();
    let result = Importer::with_bases(&url, &url, true)
        .import_presets(&state.repo, &format!("{url}/prompts/SOUL.md"), "")
        .await
        .unwrap();
    assert_eq!(result.imported.len(), 1);
    let entry = &result.imported[0];
    assert_eq!((&*entry.id, &*entry.name, &*entry.kind), ("soul", "SOUL", "SOUL"));
    let preset = state.repo.get_jailbreak_preset("soul").unwrap().unwrap();
    assert_eq!(preset.prompt, "SOUL RULE FROM A URL");
    assert_eq!(preset.extra["source"], format!("url:{url}/prompts/SOUL.md"));
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportSubfolder
#[tokio::test]
async fn jailbreak_import_subfolder_only_collects_descendants() {
    let (_fixture, api, raw) = import_fixture(&[
        ("README.md", "# index only"), ("jailbreaks/beam.md", "BEAM RULE"),
        ("jailbreaks/deepseek.md", "DEEPSEEK RULE"), ("jailbreaks/nested/x.md", "NESTED RULE"),
    ]).await;
    let (_file, state) = crate::support::state();
    let result = importer_for_fixture(&api, &raw)
        .import_presets(&state.repo, "https://github.com/owner/repo/tree/main/jailbreaks", "")
        .await.unwrap();
    let paths = result.imported.iter().map(|entry| entry.path.as_str()).collect::<HashSet<_>>();
    assert_eq!(
        paths,
        HashSet::from(["jailbreaks/beam.md", "jailbreaks/deepseek.md", "jailbreaks/nested/x.md"]),
        "the README outside the folder must not be imported"
    );
}

// go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportSubfolderKeepsSingleFile
#[tokio::test]
async fn jailbreak_import_single_file_path_inside_subfolder_stays_single() {
    let (_fixture, api, raw) = import_fixture(&[("jailbreaks/beam.md", "BEAM RULE"), ("jailbreaks/other.md", "OTHER RULE")]).await;
    let (_file, state) = crate::support::state();
    let result = importer_for_fixture(&api, &raw)
        .import_presets(&state.repo, "https://github.com/owner/repo/blob/main/jailbreaks/beam.md", "")
        .await.unwrap();
    assert_eq!(result.imported.len(), 1);
    assert_eq!(result.imported[0].path, "jailbreaks/beam.md");
    assert_eq!(state.repo.list_jailbreak_presets().unwrap().len(), 1);
}
