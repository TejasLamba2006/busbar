//! Regression tests for the dashboard fixes that rowsc reviewed, each through the public router.

#[path = "../ports_sdasha/support.rs"]
mod support;

use chrono::{Duration, SecondsFormat, Utc};
use busbar_db::{repo::ProxyPoolData, usage::UsageHistoryWrite};
use serde_json::{Value, json};
use support::{call, exec, state};

// `GET /api/translator/console-logs/tail` reads the open log sink, not the `LOG_FILE` variable.
#[tokio::test]
async fn console_tail_reads_the_open_log_sink() {
    let (_file, state) = state();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.log");
    std::fs::write(&path, "one\ntwo\nthree\n").unwrap();
    busbar_core::log::open_app_log_file(&path).unwrap();
    let (status, body) = call(&state, "GET", "/api/translator/console-logs/tail?limit=2", None).await;
    busbar_core::log::close_app_log_file();
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["lines"], json!(["two", "three"]));
    assert_eq!(body["count"], 2);
    assert_eq!(body["path"], path.to_string_lossy().as_ref());
}

fn insert_detail(state: &busbar_api::ApiState, id: &str, timestamp: &str) {
    exec(
        state,
        "INSERT INTO requestDetails(id,timestamp,provider,model,status,data) VALUES(?1,?2,'openai','gpt-5.5','success','{}')",
        &[&id, &timestamp],
    );
}

// Go `detailsSince`: request-details and the export both honour `?period=` with the stats resolver.
#[tokio::test]
async fn request_details_and_export_honour_period() {
    let (_file, state) = state();
    let stamp = |ago: Duration| (Utc::now() - ago).to_rfc3339_opts(SecondsFormat::Secs, true);
    insert_detail(&state, "recent", &stamp(Duration::hours(1)));
    insert_detail(&state, "old", &stamp(Duration::days(3)));

    let ids = |body: &Value| -> Vec<String> {
        body["details"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let (_, windowed) = call(&state, "GET", "/api/usage/request-details?period=24h", None).await;
    assert_eq!(ids(&windowed), ["recent"], "{windowed}");
    assert_eq!(windowed["total"], 1);
    let (_, all) = call(&state, "GET", "/api/usage/request-details?period=all", None).await;
    assert_eq!(all["total"], 2);

    let (status, export) = call(&state, "GET", "/api/usage/export?format=json&period=24h", None).await;
    assert_eq!(status, 200, "{export}");
    assert_eq!(export.as_array().map(Vec::len), Some(1), "{export}");
}

/// An empty list means "nothing happened" or "nothing is stored"; the answer says which.
#[tokio::test]
async fn request_details_say_whether_they_are_recorded() {
    let (_file, state) = state();
    for on in [false, true] {
        state
            .repo
            .update_settings_raw(json!({"enableObservability": on}).as_object().unwrap())
            .unwrap();
        let (_, list) = call(&state, "GET", "/api/usage/request-details", None).await;
        assert_eq!(list["recording"], on, "{list}");
    }
}

// Go `TopUsageGroupByTokens`: equal token totals go to the smallest provider, then model.
#[tokio::test]
async fn dashboard_top_model_breaks_ties_like_go() {
    let (_file, state) = state();
    for (provider, model) in [("openai", "gpt-b"), ("anthropic", "claude-z"), ("anthropic", "claude-a")] {
        state
            .repo
            .insert_usage_history(&UsageHistoryWrite {
                provider: provider.into(),
                model: model.into(),
                prompt_tokens: 60,
                completion_tokens: 40,
                status: "ok".into(),
                ..Default::default()
            })
            .unwrap();
    }
    let (status, body) = call(&state, "GET", "/api/usage/dashboard", None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["lifetime"]["topModel"],
        json!({"model": "claude-a", "provider": "anthropic", "tokens": 100})
    );
}

// Go `IsProxyPoolRotation`: ` Round-Robin ` on a no-auth provider binds every active pool.
#[tokio::test]
async fn proxy_pool_rotation_setting_is_trimmed_and_case_insensitive() {
    let (_file, state) = state();
    exec(&state, "CREATE TABLE IF NOT EXISTS proxyPools (id TEXT PRIMARY KEY,isActive INTEGER DEFAULT 1,testStatus TEXT,data TEXT NOT NULL,createdAt TEXT NOT NULL,updatedAt TEXT NOT NULL)", &[]);
    state
        .repo
        .insert_proxy_pool_data(&ProxyPoolData {
            name: "warp".into(),
            proxy_url: "http://172.17.0.1:8001".into(),
            no_proxy: String::new(),
            r#type: "http".into(),
            strict_proxy: false,
            last_tested_at: None,
            last_error: None,
            is_active: Some(true),
        })
        .unwrap();
    state
        .repo
        .update_settings_raw(
            json!({"providerStrategies": {"coqui": {"rotateStrategy": " Round-Robin "}}})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    let (status, body) = call(&state, "GET", "/api/proxy-pools?includeUsage=true", None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["proxyPools"][0]["boundConnectionCount"], 1, "{body}");
}

// Go `IsDenyEntry`: a lone `-` is a model id the dashboard shows, a real deny entry is not.
#[tokio::test]
async fn key_allowlist_keeps_lone_sigil_entry() {
    let (_file, state) = state();
    let (status, created) = call(&state, "POST", "/api/keys", Some(r#"{"name":"k"}"#)).await;
    assert_eq!(status, 200, "{created}");
    let id = created["id"].as_str().unwrap();
    let uri = format!("/api/keys/{id}/models");
    let (status, body) = call(&state, "PUT", &uri, Some(r#"{"models":["-"]}"#)).await;
    assert_eq!(status, 200, "{body}");
    let (_, body) = call(&state, "GET", &uri, None).await;
    assert_eq!(body["access"], json!({"restricted": true, "allow": ["-"]}));
    call(&state, "PUT", &uri, Some(r#"{"models":["-haiku"]}"#)).await;
    let (_, body) = call(&state, "GET", &uri, None).await;
    assert_eq!(body["access"], json!({"restricted": true, "allow": []}));
}

mod jailbreak_sync {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use axum::{
        Router,
        extract::{Request, State},
        http::{HeaderMap, StatusCode},
        response::{IntoResponse, Response},
    };
    use busbar_api::admin::jailbreak_sync::{Importer, SyncWorker, install, list_sources};
    use serde_json::{Value, json};

    use crate::support::{call, serve, state};

    /// A GitHub stand-in: repos/tree API under `/`, raw files under `/raw`, ETags on the files.
    #[derive(Default)]
    struct Upstream {
        files: Mutex<Vec<(String, String)>>,
        not_modified: Mutex<usize>,
    }

    async fn github(State(up): State<Arc<Upstream>>, headers: HeaderMap, request: Request) -> Response {
        let path = request.uri().path().to_owned();
        let files = up.files.lock().unwrap().clone();
        if path == "/repos/o/r" {
            return axum::Json(json!({"default_branch": "main"})).into_response();
        }
        if path == "/repos/o/r/git/trees/main" {
            let mut tree: Vec<Value> = files
                .iter()
                .map(|(name, body)| json!({"path": name, "type": "blob", "size": body.len()}))
                .collect();
            tree.push(json!({"path": "README.md", "type": "blob", "size": 5}));
            tree.push(json!({"path": ".github/notes.md", "type": "blob", "size": 5}));
            return axum::Json(json!({"tree": tree, "truncated": false})).into_response();
        }
        if let Some(name) = path.strip_prefix("/raw/o/r/main/") {
            let name = name.replace("%20", " ");
            let Some((_, body)) = files.iter().find(|(file, _)| *file == name) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let etag = format!("\"len-{}\"", body.len());
            if headers.get("if-none-match").is_some_and(|sent| *sent == *etag) {
                *up.not_modified.lock().unwrap() += 1;
                return (StatusCode::NOT_MODIFIED, [("etag", etag)]).into_response();
            }
            return (StatusCode::OK, [("etag", etag)], body.clone()).into_response();
        }
        StatusCode::NOT_FOUND.into_response()
    }

    async fn upstream(files: &[(&str, &str)]) -> (Arc<Upstream>, Importer) {
        let up = Arc::new(Upstream {
            files: Mutex::new(files.iter().map(|(n, b)| ((*n).to_owned(), (*b).to_owned())).collect()),
            ..Default::default()
        });
        let base = serve(Router::new().fallback(github).with_state(up.clone())).await;
        let importer = Importer::with_bases(&base, &format!("{base}/raw"), true);
        (up, importer)
    }

    // Go `StartJailbreakSync` + `HandleRunJailbreakSync`: a pass writes new presets, rewrites only
    // what it owns, keeps what the operator edited, and reports (never deletes) what vanished.
    #[tokio::test]
    async fn sync_run_writes_updates_and_orphans_presets() {
        let (_file, state) = state();
        let (up, importer) = upstream(&[("DeepSeek/deepseek v4.md", "prompt one")]).await;

        let (status, body) = call(&state, "POST", "/api/jailbreak/sync/run", None).await;
        assert_eq!(status, 503, "no worker yet: {body}");
        assert_eq!(body["error"]["message"], "preset sync is not configured");

        let sources = r#"{"sources":[{"id":"s1","target":"o/r","enabled":true},{"id":"s2","target":"o/other","enabled":false}]}"#;
        let (status, body) = call(&state, "PUT", "/api/jailbreak/sync/sources", Some(sources)).await;
        assert_eq!(status, 200, "{body}");
        install(Arc::new(SyncWorker::new(state.repo.clone(), Arc::new(importer))));

        let run = || call(&state, "POST", "/api/jailbreak/sync/run", None);
        let (status, body) = run().await;
        assert_eq!(status, 200, "{body}");
        let outcomes = body["outcomes"].as_array().unwrap();
        assert_eq!(outcomes.len(), 1, "the disabled source is skipped: {body}");
        assert_eq!(outcomes[0]["result"]["written"], 1, "{body}");
        let files = outcomes[0]["result"]["files"].as_array().unwrap();
        assert_eq!(files.len(), 1, "README and dot-directories are not prompts: {body}");
        assert_eq!(files[0]["preset"], "o_r-deepseek-v4");
        assert_eq!(outcomes[0]["source"]["lastResult"]["written"], 1);

        let preset = state.repo.get_jailbreak_preset("o_r-deepseek-v4").unwrap().expect("preset written");
        assert_eq!(preset.prompt, "prompt one");
        assert_eq!(preset.sync_origin, "o/r@main");
        assert_eq!(preset.sync_path, "DeepSeek/deepseek v4.md");
        assert!(!preset.effective_enabled(), "a synced preset does not inject until turned on");
        let keywords: Vec<_> = preset.keywords.iter().map(|k| k["text"].as_str().unwrap()).collect();
        assert_eq!(keywords, ["deepseek", "deepseek-v4"]);
        let stored = list_sources(&state.repo).unwrap();
        assert!(!stored[0].last_sync_at.is_empty() && stored[0].last_error.is_empty());

        // Unchanged upstream: nothing is rewritten, and the raw file is revalidated with its ETag.
        let (_, body) = run().await;
        assert_eq!(body["outcomes"][0]["result"]["files"][0]["action"], "unchanged", "{body}");
        assert_eq!(*up.not_modified.lock().unwrap(), 1);

        // Changed upstream: the prompt moves, the operator's title does not.
        let mut edited = preset.clone();
        edited.name = "My title".into();
        state.repo.save_jailbreak_preset(&edited).unwrap();
        up.files.lock().unwrap()[0].1 = "prompt number two".into();
        let (_, body) = run().await;
        assert_eq!(body["outcomes"][0]["result"]["updated"], 1, "{body}");
        let preset = state.repo.get_jailbreak_preset("o_r-deepseek-v4").unwrap().unwrap();
        assert_eq!((preset.prompt.as_str(), preset.name.as_str()), ("prompt number two", "My title"));

        // A hand-made preset with no origin is invisible to a pass; a vanished file is orphaned.
        up.files.lock().unwrap().clear();
        up.files.lock().unwrap().push(("other.md".into(), "x".into()));
        let (_, body) = run().await;
        assert_eq!(body["outcomes"][0]["result"]["orphaned"], 1, "{body}");
        assert!(state.repo.get_jailbreak_preset("o_r-deepseek-v4").unwrap().is_some(), "never deleted");
    }

    // Go caps: a collection past `maxJailbreakImportFiles` is reported as failed, not silently cut.
    #[tokio::test]
    async fn sync_pass_reports_files_past_the_cap() {
        let (_file, state) = state();
        let names: Vec<String> = (0..201).map(|n| format!("p{n:03}.md")).collect();
        let files: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "x")).collect();
        let (_up, importer) = upstream(&files).await;
        let worker = SyncWorker::new(state.repo.clone(), Arc::new(importer));
        state
            .repo
            .set_kv("jailbreak_sync", "sources", r#"[{"id":"s1","target":"o/r","enabled":true}]"#)
            .unwrap();
        let outcomes = worker.run().await.expect("pass");
        let result = &outcomes[0].result;
        assert_eq!((result.written, result.failed), (200, 1), "{result:?}");
        let capped = result.files.iter().find(|f| f.action == "failed").unwrap();
        assert_eq!(capped.reason, "import is capped at 200 files");
    }

    // The periodic job: a first pass runs by itself, and shutdown stops the loop.
    #[tokio::test]
    async fn sync_job_runs_a_pass_on_its_own() {
        let (_file, state) = state();
        let (_up, importer) = upstream(&[("a.md", "alpha")]).await;
        state
            .repo
            .set_kv("jailbreak_sync", "sources", r#"[{"id":"s1","target":"o/r","enabled":true}]"#)
            .unwrap();
        let worker = Arc::new(SyncWorker::new(state.repo.clone(), Arc::new(importer)));
        let (shutdown, receiver) = tokio::sync::broadcast::channel(1);
        worker.spawn_loop(receiver, Duration::from_millis(10), Duration::from_secs(3600));
        for _ in 0..100 {
            if state.repo.get_jailbreak_preset("o_r-a").unwrap().is_some() {
                let _ = shutdown.send(());
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the sync job never wrote the preset");
    }
}
