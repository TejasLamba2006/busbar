use super::*;
use serde_json::json;

#[test]
fn empty_fusion_is_rejected_and_quorum_defaults_match_go() {
    let tuning = FusionTuning::default();
    assert_eq!(tuning.min_panel, 2);
    assert_eq!(tuning.straggler_grace, Duration::from_millis(8000));
    assert_eq!(tuning.panel_hard_timeout, Duration::from_millis(90000));
    assert!(tuning.min_panel >= 1);
}

// go: internal/handlers/chat/combo_test.go::TestFlattenToolHistory_noTools
#[test]
fn panel_body_keeps_plain_conversation_history() {
    let input = json!({"model":"combo","messages":[{"role":"user","content":"hello"},{"role":"assistant","content":"hi there"}]});
    let got = panel_body(&input, "openai/gpt-4o");
    assert_eq!(got["messages"][0]["role"], "user");
    assert_eq!(got["messages"][0]["content"], "hello");
    assert_eq!(got["messages"][1]["role"], "assistant");
    assert_eq!(got["messages"][1]["content"], "hi there");
}

// go: internal/handlers/chat/combo_test.go::TestFlattenToolHistory_toolResult
// go: internal/handlers/chat/combo_test.go::TestFlattenToolHistory_mixedContent
#[test]
fn panel_body_flattens_tool_results_calls_and_removes_tools() {
    let input = json!({"model":"combo","stream":true,"tools":[{"type":"function"}],"tool_choice":"auto","messages":[{"role":"assistant","content":"thinking","tool_calls":[{"function":{"name":"lookup","arguments":"{\\\"q\\\":1}"}}]},{"role":"tool","content":"found result"}]});
    let got = panel_body(&input, "openai/gpt-4o");
    assert_eq!(got["model"], "openai/gpt-4o");
    assert_eq!(got["stream"], false);
    assert!(got.get("tools").is_none());
    assert!(got.get("tool_choice").is_none());
    assert_eq!(got["messages"][0]["role"], "assistant");
    assert!(
        got["messages"][0]["content"]
            .as_str()
            .unwrap_or_default()
            .contains("[Call tool lookup")
    );
    assert!(got["messages"][0].get("tool_calls").is_none());
    assert_eq!(got["messages"][1]["role"], "user");
    assert!(
        got["messages"][1]["content"]
            .as_str()
            .unwrap_or_default()
            .starts_with("[Tool result]")
    );
    assert_eq!(input["stream"], true);
}

// go: internal/handlers/chat/combo_test.go::TestCollectPanel_oneSlow
// go: internal/handlers/chat/combo_test.go::TestCollectPanel_CancelAbortsStragglers
#[tokio::test]
async fn panel_collection_cancels_stragglers_after_quorum_grace() {
    use futures::FutureExt;
    let calls = vec![
        async { Some("answer") }.boxed(),
        async { std::future::pending::<Option<&'static str>>().await }.boxed(),
    ];
    let tuning = FusionTuning {
        min_panel: 1,
        straggler_grace: Duration::from_millis(1),
        panel_hard_timeout: Duration::from_secs(1),
    };
    assert_eq!(collect_panel(calls, tuning).await, [Some("answer"), None]);
}

// go: internal/handlers/chat/combo_test.go::TestCollectPanel_allFast
#[tokio::test]
async fn panel_collection_keeps_all_fast_results() {
    use futures::FutureExt;
    let calls = vec![
        async { Some("a") }.boxed(),
        async { Some("b") }.boxed(),
        async { Some("c") }.boxed(),
    ];
    let tuning = FusionTuning {
        min_panel: 2,
        straggler_grace: Duration::from_secs(5),
        panel_hard_timeout: Duration::from_secs(30),
    };
    assert_eq!(
        collect_panel(calls, tuning).await,
        [Some("a"), Some("b"), Some("c")]
    );
}

// go: internal/handlers/chat/combo_test.go::TestCollectPanel_empty
#[tokio::test]
async fn empty_panel_collection_returns_empty_results() {
    let calls: Vec<std::future::Ready<Option<()>>> = Vec::new();
    assert!(
        collect_panel(calls, FusionTuning::default())
            .await
            .is_empty()
    );
}

// go: internal/handlers/chat/combo_test.go::TestCollectPanel_allFail
#[tokio::test]
async fn failed_panel_calls_leave_results_empty() {
    let calls = vec![
        std::future::ready(None::<String>),
        std::future::ready(None::<String>),
    ];
    let results = collect_panel(calls, FusionTuning::default()).await;
    assert_eq!(results, [None, None]);
}

// go: internal/handlers/chat/combo_test.go::TestBuildJudgePrompt
#[test]
fn judge_prompt_anonymizes_panel_sources() {
    let answers = [
        (
            "openai/gpt-4".into(),
            br#"{"choices":[{"message":{"content":"Answer one"}}]}"#.to_vec(),
        ),
        (
            "anthropic/claude-3".into(),
            br#"{"choices":[{"message":{"content":"Answer two"}}]}"#.to_vec(),
        ),
    ];
    let prompt = super::judge_prompt(&answers);
    for expected in [
        "[Source 1]",
        "[Source 2]",
        "Answer one",
        "Answer two",
        "2 expert models",
    ] {
        assert!(prompt.contains(expected));
    }
    assert!(!prompt.contains("openai/gpt-4"));
}

// go: internal/handlers/chat/combo_test.go::TestExtractPanelText_empty
// go: internal/handlers/chat/combo_test.go::TestExtractPanelText
#[test]
fn extraction_and_best_effort_panel_fallback_handle_empty_json() {
    assert_eq!(
        extract_text(br#"{"choices":[{"message":{"content":"answer"}}]}"#).as_deref(),
        Some("answer")
    );
    assert_eq!(extract_text(br#"{"choices":[]}"#), None);
    assert_eq!(best_effort_json(&[]), b"{}");
    assert_eq!(
        best_effort_json(&[("one".into(), b"body".to_vec())]),
        b"body"
    );
}

// go: internal/handlers/chat/combo_test.go::TestDetectRequiredCapabilities
#[test]
fn required_capabilities_use_latest_user_turn_and_responses_input() {
    let body = json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"..."}}]},{"role":"assistant","content":"Image description"},{"role":"user","content":[{"type":"text","text":"Now what about this audio?"},{"type":"input_audio","input_audio":{"data":"..."}}]}]});
    let caps = super::super::capability::required_capabilities(&body);
    assert!(!caps.vision);
    assert!(caps.audio_input);
    let responses = json!({"input":[{"role":"user","content":[{"type":"video_url","video_url":{"url":"..."}}]}]});
    assert!(super::super::capability::required_capabilities(&responses).video_input);
}
