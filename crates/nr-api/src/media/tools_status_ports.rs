//! Ports of `clitools_test.go`.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

use futures::FutureExt;

use super::{CliStatus, Detector, claude_has9router, cli_detectors, detect_all, routes};
use crate::{
    media::{
        clientconfig::env,
        test_support::{call, state},
    },
    system::process::{CommandOutput, ProcessRunner},
};

async fn get_json(
    router: axum::Router<crate::ApiState>,
    state: &crate::ApiState,
    path: &str,
) -> (u16, String) {
    let request = axum::http::Request::builder()
        .uri(path)
        .body(axum::body::Body::empty())
        .unwrap();
    let (status, _, bytes) = call(router, state, request).await;
    (
        status.as_u16(),
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

/// Process runner that finds `found` (if any) and runs nothing.
struct Fixed(Option<&'static str>);

#[async_trait::async_trait]
impl ProcessRunner for Fixed {
    fn find(&self, program: &str) -> Option<PathBuf> {
        (self.0 == Some(program)).then(|| PathBuf::from(program))
    }
    async fn run(&self, _: &str, _: &[String], _: Duration) -> Result<CommandOutput, String> {
        Err("no processes in tests".into())
    }
    async fn spawn(&self, _: &str, _: &[String]) -> Result<u32, String> {
        Err("no processes in tests".into())
    }
    async fn stop(&self, _: u32) -> Result<(), String> {
        Ok(())
    }
}

fn runner(found: Option<&'static str>) -> Arc<dyn ProcessRunner> {
    Arc::new(Fixed(found))
}

fn write(path: &std::path::Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

// go: internal/handlers/media/clitools_test.go::TestDetectAll_OneFailingDetectorIsNull
#[tokio::test]
async fn detect_all_one_failing_detector_is_null() {
    let mut detectors: BTreeMap<&'static str, Detector> = BTreeMap::new();
    detectors.insert(
        "ok",
        Box::new(|| {
            async {
                Ok(CliStatus {
                    installed: true,
                    version: Some("1.2.3".into()),
                    has9_router: false,
                })
            }
            .boxed()
        }),
    );
    detectors.insert("bad", Box::new(|| async { Err("boom".to_owned()) }.boxed()));
    detectors.insert(
        "panic-tool",
        Box::new(|| {
            async {
                if true {
                    panic!("probe threw");
                }
                Ok(CliStatus::default())
            }
            .boxed()
        }),
    );
    detectors.insert(
        "none",
        Box::new(|| async { Ok(CliStatus::default()) }.boxed()),
    );

    let res = detect_all(&detectors).await;
    assert_eq!(res["bad"], None, "failing detector should map to null");
    assert_eq!(
        res["panic-tool"], None,
        "panicking detector should map to null"
    );
    let ok = res["ok"].as_ref().expect("ok tool");
    assert!(
        ok.installed && ok.version.as_deref() == Some("1.2.3"),
        "ok tool mangled: {ok:?}"
    );
    let none = res["none"].as_ref().expect("not-installed tool");
    assert!(!none.installed, "not-installed tool mangled: {none:?}");
}

// go: internal/handlers/media/clitools_test.go::TestCLIDetectors_HasAllToolIDs
#[test]
fn detectors_have_all_tool_ids() {
    let want = [
        "raphael",
        "claude",
        "codex",
        "opencode",
        "droid",
        "openclaw",
        "hermes",
        "cowork",
        "copilot",
        "cline",
        "kilo",
        "deepseek-tui",
        "jcode",
        "grok-build",
        "devin",
        "pi",
        "omp",
        "crush",
        "forge",
        "smelt",
        "codewhale",
    ];
    let detectors = cli_detectors(&runner(None));
    for id in want {
        assert!(
            detectors.contains_key(id),
            "missing tool detector for {id:?}"
        );
    }
    assert_eq!(detectors.len(), want.len(), "detector count");
}

// go: internal/handlers/media/clitools_test.go::TestCLIDetectors_RaphaelHas9Router
#[tokio::test]
async fn raphael_has9router() {
    let cases = [
        (
            "default profile uses a local custom endpoint",
            "config.yaml",
            "model:\n  default: combo/coding\n  provider: custom\n  base_url: http://127.0.0.1:20130/v1\n",
            true,
        ),
        (
            "named profile uses a local custom endpoint",
            "profiles/work/config.yaml",
            "model:\n  default: combo/coding\n  provider: custom\n  base_url: http://localhost:20130/v1\n",
            true,
        ),
        (
            "foreign custom endpoint is not 9router",
            "config.yaml",
            "model:\n  default: model\n  provider: custom\n  base_url: https://llm.example.com/v1\n",
            false,
        ),
    ];
    for (name, config_path, config, want) in cases {
        let root = tempfile::tempdir().unwrap();
        let empty_path = tempfile::tempdir().unwrap();
        let _scope = env::scoped(&[
            ("RAPHAEL_HOME", root.path().to_str().unwrap()),
            ("PATH", empty_path.path().to_str().unwrap()),
        ]);
        write(&root.path().join(config_path), config);
        let detectors = cli_detectors(&runner(None));
        let status = detectors["raphael"]().await.expect("raphael detector");
        assert_eq!(status.has9_router, want, "{name}: {status:?}");
    }
}

// go: internal/handlers/media/clitools_test.go::TestCLIDetectors_ClaudeHas9Router
#[test]
fn claude_has9router_sources() {
    {
        let _scope = env::scoped(&[
            ("ANTHROPIC_BASE_URL", "http://127.0.0.1:20130/v1"),
            ("NINEROUTER_URL", ""),
        ]);
        assert!(claude_has9router(), "ANTHROPIC_BASE_URL env");
    }
    {
        let _scope = env::scoped(&[
            ("ANTHROPIC_BASE_URL", ""),
            ("NINEROUTER_URL", "http://127.0.0.1:20130"),
        ]);
        assert!(claude_has9router(), "NINEROUTER_URL env");
    }
    let settings = [
        (
            "settings.json with ANTHROPIC_BASE_URL",
            r#"{"env": {"ANTHROPIC_BASE_URL": "http://127.0.0.1:20130/v1"}}"#,
            true,
        ),
        (
            "settings.json with jsonc comments",
            "{\n\t\t\t// custom endpoint for 9router\n\t\t\t\"env\": {\n\t\t\t\t\"ANTHROPIC_BASE_URL\": \"http://127.0.0.1:20130/v1\",\n\t\t\t}\n\t\t}",
            true,
        ),
        ("unconfigured reports false", r#"{"env": {}}"#, false),
    ];
    for (name, content, want) in settings {
        let home = tempfile::tempdir().unwrap();
        let _scope = env::scoped(&[
            ("ANTHROPIC_BASE_URL", ""),
            ("NINEROUTER_URL", ""),
            ("HOME", home.path().to_str().unwrap()),
            ("USERPROFILE", home.path().to_str().unwrap()),
        ]);
        write(&home.path().join(".claude/settings.json"), content);
        assert_eq!(claude_has9router(), want, "{name}");
    }
}

// go: internal/handlers/media/clitools_test.go::TestCLIToolsHandler_AllStatuses_CarriesHas9Router
#[tokio::test]
async fn all_statuses_carries_has9router() {
    let home = tempfile::tempdir().unwrap();
    let _scope = env::scoped(&[
        ("ANTHROPIC_BASE_URL", "http://127.0.0.1:20130/v1"),
        ("HOME", home.path().to_str().unwrap()),
        ("USERPROFILE", home.path().to_str().unwrap()),
    ]);
    // `claude` is on PATH.
    let (_db, mut state) = state();
    state.process_runner = runner(Some("claude"));
    let (status, body) = get_json(routes(), &state, "/api/cli-tools/all-statuses").await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("\"has9Router\":true"),
        "expected has9Router, got {body}"
    );

    // Binary missing from PATH but configured in env: still installed and has9Router.
    state.process_runner = runner(None);
    let (_, body) = get_json(routes(), &state, "/api/cli-tools/all-statuses").await;
    assert!(
        body.contains("\"has9Router\":true"),
        "expected has9Router true even without binary in PATH, got {body}"
    );
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["claude"]["installed"], true, "{body}");
}
