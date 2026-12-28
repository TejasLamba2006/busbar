//! Batch of ported Go dashboard tests.

use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    extract::State,
    http::{Request, StatusCode},
    response::IntoResponse,
};
use busbar_api::admin::jailbreak_sync::{self, Importer, SyncSource, SyncWorker};
use busbar_db::repo::JailbreakDoc;
use serde_json::json;

use crate::support::{call, state};

#[derive(Default)]
struct Upstream {
    files: Mutex<Vec<(String, String)>>,
    api_status: Mutex<StatusCode>,
    block_tree: Mutex<bool>,
    tree_started: tokio::sync::Notify,
    release_tree: tokio::sync::Notify,
}


async fn github(State(upstream): State<Arc<Upstream>>, request: Request<axum::body::Body>) -> axum::response::Response {
    let path = request.uri().path();
    if path == "/repos/o/r" {
        return Json(json!({"default_branch":"main"})).into_response();
    }
    if path == "/repos/o/r/git/trees/main" {
        if *upstream.block_tree.lock().unwrap() {
            upstream.tree_started.notify_one();
            upstream.release_tree.notified().await;
        }
        let status = *upstream.api_status.lock().unwrap();
        if !status.is_success() {
            return status.into_response();
        }
        let files = upstream.files.lock().unwrap();
        let tree = files
            .iter()
            .map(|(path, body)| json!({"path":path,"type":"blob","size":body.len()}))
            .collect::<Vec<_>>();
        return Json(json!({"tree":tree,"truncated":false})).into_response();
    }
    if let Some(path) = path.strip_prefix("/raw/o/r/main/") {
        let path = path.replace("%20", " ");
        let files = upstream.files.lock().unwrap();
        return files
            .iter()
            .find(|(file, _)| file == &path)
            .map(|(_, body)| (StatusCode::OK, body.clone()).into_response())
            .unwrap_or_else(|| StatusCode::NOT_FOUND.into_response());
    }
    StatusCode::NOT_FOUND.into_response()
}

struct SyncHarness {
    _file: tempfile::NamedTempFile,
    repo: Arc<busbar_db::repo::Repo>,
    worker: SyncWorker,
    upstream: Arc<Upstream>,
    api_base: String,
}

async fn sync_upstream(files: &[(&str, &str)]) -> SyncHarness {
    let upstream = Arc::new(Upstream {
        files: Mutex::new(files.iter().map(|(path, body)| ((*path).into(), (*body).into())).collect()),
        api_status: Mutex::new(StatusCode::OK),
        block_tree: Mutex::new(false),
        tree_started: tokio::sync::Notify::new(),
        release_tree: tokio::sync::Notify::new(),
    });
    let app = Router::new().fallback(github).with_state(upstream.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let importer = Importer::with_bases(&base, &format!("{base}/raw"), true);
    let (file, api_state) = state();
    api_state.repo
        .set_kv("jailbreak_sync", "sources", r#"[{"id":"s1","target":"o/r","enabled":true}]"#)
        .unwrap();
    SyncHarness {
        _file: file,
        repo: api_state.repo.clone(),
        worker: SyncWorker::new(api_state.repo.clone(), Arc::new(importer)),
        upstream,
        api_base: base,
    }
}

#[test]
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncPresetID
fn jailbreak_sync_preset_ids_match_go_cases() {
    let cases = [
        ("togg53192-cmd/jailbreaks", "DeepSeek/deepseek v4.md", "togg53192-cmd_jailbreaks-deepseek-v4"),
        ("https://github.com/giienew/busbar-pro", "Opus v2.md", "giienew_busbar-pro-opus-v2"),
        ("me/repo", "me_repo-model-v1.md", "me-repo-model-v1"),
        ("me/repo", "me-repo-model-v1.md", "me-repo-model-v1"),
    ];
    for (target, path, expected) in cases {
        let source = SyncSource { target: target.into(), ..Default::default() };
        assert_eq!(jailbreak_sync::sync_preset_id(&source, path), expected, "{target} {path}");
    }
}

#[test]
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncOriginPinsTheRef
fn jailbreak_sync_origin_pins_each_ref() {
    let source = SyncSource { target: "me/repo".into(), ..Default::default() };
    assert_eq!(jailbreak_sync::sync_origin(&source, "v1"), "me/repo@v1");
    assert_ne!(jailbreak_sync::sync_origin(&source, "main"), jailbreak_sync::sync_origin(&source, "v1"));
}

#[test]
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncRepoSlug
fn jailbreak_repo_slug_cases_match_go() {
    for (target, expected) in [
        ("togg53192-cmd/jailbreaks", "togg53192-cmd_jailbreaks"),
        ("https://github.com/me/repo", "me_repo"),
        ("https://github.com/me/repo.git", "me_repo"),
        ("https://raw.githubusercontent.com", "raw-githubusercontent-com"),
    ] {
        let source = SyncSource { target: target.into(), ..Default::default() };
        assert_eq!(jailbreak_sync::sync_preset_id(&source, "a.md"), format!("{expected}-a"), "{target}");
    }
}

#[test]
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncPresetNameReadsTheFileName
fn jailbreak_sync_name_uses_file_stem() {
    let name = jailbreak_sync::file_stem("Zhipu AI/glm-5-3-flash.md");
    assert_eq!(name, "glm-5-3-flash");
    assert!(!name.contains('/'));
}

#[test]
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakImportCandidateExtensions
fn jailbreak_import_candidate_extensions_match_go() {
    for (path, expected) in [
        ("beam.md", true),
        ("beam.markdown", true),
        ("beam.mdown", true),
        ("beam.mkd", true),
        ("beam.txt", true),
        ("BEAM.MKD", true),
        ("jailbreaks/x.md", true),
        ("beam.yaml", false),
        ("beam.json", false),
        ("beam", false),
        ("README.md", false),
        ("readme.txt", false),
        (".github/x.md", false),
        ("assets/logo.png", false),
    ] {
        assert_eq!(jailbreak_sync::import_candidate(path), expected, "{path}");
    }
}

#[tokio::test]
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncWritesPresetsWithOriginAndID
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncNewPresetStartsDisabled
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncPersistsSourceStatus
async fn sync_writes_disabled_preset_with_origin_id_and_keywords() {
    let harness = sync_upstream(&[("DeepSeek/deepseek v4.md", "prompt body")]).await;
    let outcomes = harness.worker.run().await.unwrap();
    assert_eq!(outcomes.len(), 1);
    let result = &outcomes[0].result;
    assert_eq!((result.written, result.updated, result.orphaned, result.failed), (1, 0, 0, 0));
    assert_eq!(outcomes[0].source.last_error, "");
    assert!(!outcomes[0].source.last_sync_at.is_empty());
    assert_eq!(outcomes[0].source.last_result.as_ref().unwrap().written, 1);
    let stored_source = jailbreak_sync::list_sources(&harness.repo).unwrap().remove(0);
    assert_eq!(stored_source.last_result.unwrap().written, 1);
    let preset = harness.repo.get_jailbreak_preset("o_r-deepseek-v4").unwrap().unwrap();
    assert_eq!(preset.prompt, "prompt body");
    assert_eq!(preset.sync_origin, "o/r@main");
    assert_eq!(preset.sync_path, "DeepSeek/deepseek v4.md");
    assert_eq!(preset.keywords.iter().filter_map(|keyword| keyword["text"].as_str()).collect::<Vec<_>>(), ["deepseek", "deepseek-v4"]);
    assert!(!preset.effective_enabled());
}

#[tokio::test]
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncRewritesOnlyItsOwnPreset
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncPreservesEnabledChoice
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestMergeSyncKeywordsKeepsOperatorRules
async fn sync_updates_only_owned_preset_and_keeps_operator_fields() {
    let harness = sync_upstream(&[("deepseek v4.md", "new body")]).await;
    let repo = &harness.repo;
    let enabled = true;
    repo.save_jailbreak_preset(&JailbreakDoc {
        id: "o_r-deepseek-v4".into(), name: "Operator retitled this".into(), prompt: "old body".into(),
        sync_origin: "o/r@main".into(), sync_path: "deepseek v4.md".into(), order: 7, enabled: Some(enabled),
        keywords: vec![json!({"text":"deepseek"}), json!({"text":"my-own-rule"})], ..Default::default()
    }).unwrap();
    repo.save_jailbreak_preset(&JailbreakDoc {
        id: "hand-written".into(), name: "My own".into(), prompt: "mine".into(), ..Default::default()
    }).unwrap();
    harness.worker.run().await.unwrap();
    let preset = repo.get_jailbreak_preset("o_r-deepseek-v4").unwrap().unwrap();
    assert_eq!(preset.prompt, "new body");
    assert_eq!(preset.order, 7);
    assert_eq!(preset.name, "Operator retitled this");
    assert_eq!(preset.enabled, Some(true));
    let keyword_texts = preset.keywords.iter().filter_map(|kw| kw["text"].as_str()).collect::<Vec<_>>();
    assert!(keyword_texts.contains(&"my-own-rule"));
    assert!(keyword_texts.contains(&"deepseek-v4"));
    assert_eq!(keyword_texts.len(), 3);
    assert_eq!(repo.get_jailbreak_preset("hand-written").unwrap().unwrap().prompt, "mine");
}

#[tokio::test]
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncKeepsUnchangedPreset
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncReportsOrphanInsteadOfDeleting
async fn sync_keeps_unchanged_and_reports_orphan_without_deleting() {
    let harness = sync_upstream(&[("kept.md", "body")]).await;
    let repo = &harness.repo;
    for (id, path, body) in [("o_r-kept", "kept.md", "body"), ("o_r-gone", "gone.md", "stale")] {
        repo.save_jailbreak_preset(&JailbreakDoc {
            id: id.into(), prompt: body.into(), sync_origin: "o/r@main".into(), sync_path: path.into(),
            ..Default::default()
        }).unwrap();
    }
    let stamp = repo.get_jailbreak_preset("o_r-kept").unwrap().unwrap().updated_at;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let unchanged = harness.worker.run().await.unwrap();
    assert_eq!(
        repo.get_jailbreak_preset("o_r-kept").unwrap().unwrap().updated_at,
        stamp,
        "an unchanged body must not be rewritten"
    );
    assert_eq!(unchanged[0].result.updated, 0);
    assert_eq!(unchanged[0].result.written, 0);
    assert!(unchanged[0].result.files.iter().any(|file| file.path == "kept.md" && file.action == "unchanged"));
    assert_eq!(unchanged[0].result.orphaned, 1);
    assert!(unchanged[0].result.files.iter().any(|file| file.path == "gone.md" && file.action == "orphaned"));
    assert!(repo.get_jailbreak_preset("o_r-gone").unwrap().is_some(), "an orphan is reported, never deleted");
}

#[tokio::test]
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncReportsCappedFiles
async fn sync_reports_files_dropped_by_caps() {
    let oversized = "x".repeat(jailbreak_sync::MAX_FILE_BYTES + 1);
    let oversized_len = oversized.len();
    let mut files: Vec<(String, String)> = (0..201)
        .map(|index| (format!("x{index:03}.md"), "body".into()))
        .collect();
    files.push(("000-huge.md".into(), oversized));
    let refs: Vec<(&str, &str)> = files.iter().map(|(path, body)| (path.as_str(), body.as_str())).collect();
    let harness = sync_upstream(&refs).await;
    let outcomes = harness.worker.run().await.unwrap();
    let result = &outcomes[0].result;
    assert_eq!((result.written, result.failed), (200, 2));
    assert!(result.files.iter().any(|file| file.path == "000-huge.md" && file.action == "failed" && file.reason == format!("file is {oversized_len} bytes (max {})", jailbreak_sync::MAX_FILE_BYTES)));
    assert!(result.files.iter().any(|file| file.path == "x200.md" && file.action == "failed" && file.reason == format!("import is capped at {} files", jailbreak_sync::MAX_FILES)));
    assert_eq!(harness.repo.list_jailbreak_presets().unwrap().len(), 200);
}

#[tokio::test]
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncFetchFailureIsReportedNotWritten
async fn sync_reports_fetch_failure_without_writing_presets() {
    let harness = sync_upstream(&[("m.md", "body")]).await;
    *harness.upstream.api_status.lock().unwrap() = StatusCode::INTERNAL_SERVER_ERROR;
    let outcomes = harness.worker.run().await.unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].result.written, 0);
    assert_eq!(outcomes[0].result.failed, 1);
    assert!(outcomes[0].source.last_error.contains("500"));
    assert!(outcomes[0].source.last_result.is_none());
    let stored = jailbreak_sync::list_sources(&harness.repo).unwrap().remove(0);
    assert!(stored.last_error.contains("500"));
    assert!(!stored.last_sync_at.is_empty());
    assert!(harness.repo.list_jailbreak_presets().unwrap().is_empty());
}

#[tokio::test]
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncBusyIsReported
async fn sync_worker_rejects_overlapping_runs() {
    let harness = sync_upstream(&[]).await;
    let running = Arc::new(SyncWorker::new(harness.repo.clone(), Arc::new(Importer::with_bases(
        &harness.api_base, &format!("{}/raw", harness.api_base), true,
    ))));
    *harness.upstream.block_tree.lock().unwrap() = true;
    let first_worker = running.clone();
    let first = tokio::spawn(async move { first_worker.run().await });
    harness.upstream.tree_started.notified().await;
    assert_eq!(running.run().await.unwrap_err(), jailbreak_sync::SyncError::Busy);
    harness.upstream.release_tree.notify_one();
    first.await.unwrap().unwrap();
}

#[tokio::test]
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncSkipsDisabledSource
async fn sync_skips_disabled_source_without_fetching() {
    let (_file, api_state) = state();
    api_state.repo.set_kv("jailbreak_sync", "sources", r#"[{"id":"off","target":"not a repo","enabled":false}]"#).unwrap();
    let importer = Importer::with_bases("http://127.0.0.1:1", "http://127.0.0.1:1/raw", true);
    let worker = SyncWorker::new(api_state.repo.clone(), Arc::new(importer));
    assert!(worker.run().await.unwrap().is_empty());
    let source = jailbreak_sync::list_sources(&api_state.repo).unwrap().remove(0);
    assert!(source.last_sync_at.is_empty());
    assert!(source.last_result.is_none());
}

#[tokio::test]
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncRunEndpointBusyIsConflict
async fn sync_run_endpoint_reports_busy_conflict() {
    let (_file, api_state) = state();
    api_state.repo.set_kv("jailbreak_sync", "sources", r#"[{"id":"busy","target":"o/r","enabled":true}]"#).unwrap();
    let harness = sync_upstream(&[]).await;
    *harness.upstream.block_tree.lock().unwrap() = true;
    let worker = Arc::new(SyncWorker::new(
        api_state.repo.clone(),
        Arc::new(Importer::with_bases(&harness.api_base, &format!("{}/raw", harness.api_base), true)),
    ));
    jailbreak_sync::install(worker);
    let running_state = api_state.clone();
    let running = tokio::spawn(async move { call(&running_state, "POST", "/api/jailbreak/sync/run", None).await });
    harness.upstream.tree_started.notified().await;
    let busy = call(&api_state, "POST", "/api/jailbreak/sync/run", None).await;
    assert_eq!(busy.status, StatusCode::CONFLICT);
    assert!(busy.text().contains("a preset sync is already running"));
    harness.upstream.release_tree.notify_one();
    assert_eq!(running.await.unwrap().status, StatusCode::OK);
}

#[tokio::test]
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakSyncSourceEndpoints
async fn sync_source_endpoints_seed_save_and_validate_sources() {
    let (_file, api_state) = state();
    let list = call(&api_state, "GET", "/api/jailbreak/sync/sources", None).await;
    assert_eq!(list.status, StatusCode::OK);
    let listed = list.json();
    assert!(listed["sources"].as_array().unwrap().iter().any(|source| source["target"] == "togg53192-cmd/jailbreaks"));

    let saved = call(&api_state, "PUT", "/api/jailbreak/sync/sources", Some(r#"{"sources":[{"id":"mine","target":"https://github.com/me/prompts","enabled":true},{"target":"togg53192-cmd/jailbreaks","enabled":false}]}"#)).await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.text());
    let listed = call(&api_state, "GET", "/api/jailbreak/sync/sources", None).await.json();
    assert_eq!(listed["sources"].as_array().unwrap().len(), 2);
    assert_eq!(listed["sources"][0]["enabled"], true);
    assert_eq!(listed["sources"][1]["target"], "togg53192-cmd/jailbreaks");
    assert_eq!(listed["sources"][1]["enabled"], false);
    let rejected = call(&api_state, "PUT", "/api/jailbreak/sync/sources", Some(r#"{"sources":[{"target":"not a repo"}]}"#)).await;
    assert_eq!(rejected.status, StatusCode::BAD_REQUEST);
    assert!(rejected.text().contains("not a repo"));
}

#[tokio::test]
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakGithubTokenEndpoint
async fn github_token_endpoint_stores_hides_and_clears_secret() {
    let (_file, api_state) = state();
    let importer = &*jailbreak_sync::DEFAULT_IMPORTER;
    let old_token = importer.github_token();
    let token = format!("test-token-{}", uuid::Uuid::new_v4());
    let env_token_set = !std::env::var("GITHUB_TOKEN").unwrap_or_default().trim().is_empty();
    let before = call(&api_state, "GET", "/api/jailbreak/github", None).await;
    assert_eq!(before.status, StatusCode::OK);
    assert_eq!(before.json()["tokenSet"], env_token_set, "no dashboard token is in force before anything is saved: {}", before.text());
    api_state.repo.set_kv("jailbreak_sync", "githubToken", "").unwrap();

    let token_body = json!({"token":token}).to_string();
    let saved = call(&api_state, "PUT", "/api/jailbreak/github/token", Some(&token_body)).await;
    assert_eq!(saved.status, StatusCode::OK);
    assert_eq!(saved.json()["tokenSet"], true);
    let status = call(&api_state, "GET", "/api/jailbreak/github", None).await;
    let body = status.text();
    assert_eq!(status.json()["tokenSet"], true);
    assert_eq!(status.json()["source"], "dashboard", "{body}");
    assert!(!body.contains(&token), "the token itself must never appear in a response body");
    assert_eq!(importer.github_token(), token);

    let cleared = call(&api_state, "PUT", "/api/jailbreak/github/token", Some(r#"{"token":""}"#)).await;
    assert_eq!(cleared.status, StatusCode::OK);
    let status = call(&api_state, "GET", "/api/jailbreak/github", None).await;
    assert_eq!(status.json()["tokenSet"], env_token_set, "{}", status.text());
    assert_eq!(
        importer.github_token(),
        std::env::var("GITHUB_TOKEN").unwrap_or_default().trim(),
        "the live importer still holds a cleared token"
    );
    importer.set_github_token(&old_token);
}

#[tokio::test]
// go: internal/handlers/dashboard/jailbreak_sync_test.go::TestJailbreakGithubTokenHeader
async fn github_token_only_reaches_configured_api_host() {
    let received = Arc::new(Mutex::new(Vec::new()));
    let captured = received.clone();
    let app = Router::new().fallback(move |request: Request<axum::body::Body>| {
        let captured = captured.clone();
        async move {
            captured.lock().unwrap().push(request.headers().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned());
            "ok"
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
    let importer = Importer::with_bases(&base, &format!("{base}/raw"), true);
    importer.set_github_token("ghp_live");
    importer.fetch_text(&format!("{base}/repos/o/r?x=1"), 1024).await.unwrap();
    let paste = base.replace("127.0.0.1", "localhost");
    importer.fetch_text(&format!("{paste}/paste?x=1"), 1024).await.unwrap();
    // A mirror host is matched case-insensitively and still receives the token.
    let mirror = Importer::with_bases(&paste.replace("localhost", "LOCALHOST"), &format!("{base}/raw"), true);
    mirror.set_github_token("ghp_live");
    mirror.fetch_text(&format!("{paste}/repos/o/r"), 1024).await.unwrap();
    let got = received.lock().unwrap();
    assert_eq!(got.as_slice(), ["Bearer ghp_live", "", "Bearer ghp_live"]);
}
