use busbar_translator::gemini::antigravity::image::wrap_antigravity_image_request;
use busbar_translator::gemini::antigravity::{
    antigravity_effort_tier, antigravity_tiered_model, prompts::strip_competitive_prompts,
    wrap_for_antigravity,
};
use busbar_translator::gemini::{Content, GeminiRequest, Part};
use serde_json::{Value, json};

fn trajectory(wrapped: &Value) -> String {
    wrapped["requestId"]
        .as_str()
        .unwrap()
        .split('/')
        .nth(3)
        .unwrap()
        .to_owned()
}

// go: internal/translator/antigravity_identity_test.go::TestWrapForAntigravity_NativeIdentityLabels
#[test]
fn native_identity_labels_ride_the_request() {
    let wrapped = wrap_for_antigravity(
        &json!({"contents": [{"role": "user", "parts": [{"text": "hi"}]}, {"role": "model", "parts": [{"text": "yo"}]}]}),
        "proj-1",
        "gemini-3-flash",
        "sess-identity",
    );
    let labels = &wrapped["request"]["labels"];
    assert_eq!(wrapped["requestId"].as_str().unwrap().split('/').count(), 5);
    assert_eq!(labels["trajectory_id"], trajectory(&wrapped));
    // Two contents: step = 2*2-1 = 3, so the zero-based last_step_index is 2.
    assert_eq!(labels["last_step_index"], "2");
    assert_eq!(labels["used_claude"], "false");
    assert_eq!(labels["used_claude_conservative"], "false");
    assert!(wrapped.get("labels").is_none());
}

// go: internal/translator/antigravity_identity_test.go::TestWrapForAntigravity_IdentityLabelsMarkClaudeTurns
#[test]
fn identity_labels_mark_claude_turns() {
    let wrapped = wrap_for_antigravity(
        &json!({"contents": [{"role": "user", "parts": [{"text": "hi"}]}]}),
        "proj-1",
        "claude-sonnet-5-5",
        "sess-claude",
    );
    let labels = &wrapped["request"]["labels"];
    assert_eq!(labels["last_step_index"], "0");
    assert_eq!(labels["trajectory_id"], trajectory(&wrapped));
    assert_eq!(labels["used_claude"], "true");
    assert_eq!(labels["used_claude_conservative"], "true");
    assert!(wrapped.get("labels").is_none());
}

// go: internal/translator/antigravity_identity_test.go::TestWrapForAntigravity_CallerLabelsMergeUnderIdentity
#[test]
fn identity_labels_win_over_caller_labels() {
    let wrapped = wrap_for_antigravity(
        &json!({"labels": {"client_tag": "keep", "trajectory_id": "caller-owned"},
                "contents": [{"role": "user", "parts": [{"text": "hi"}]}]}),
        "proj-1",
        "gemini-3-flash",
        "sess-merge",
    );
    assert_eq!(wrapped["request"]["labels"]["trajectory_id"], trajectory(&wrapped));
    assert!(wrapped.get("labels").is_none());
}

// go: internal/translator/antigravity_identity_test.go::TestWrapAntigravityImageRequest_NativeIdentityLabels
#[test]
fn image_request_carries_identity_labels_inside() {
    let wrapped = wrap_antigravity_image_request(
        "a cat",
        "",
        "proj-1",
        "gemini-3-flash-image",
        "1:1",
        "sess-image",
    );
    let labels = &wrapped["request"]["labels"];
    assert_eq!(labels["trajectory_id"], trajectory(&wrapped));
    assert_eq!(labels["last_step_index"], "0");
}

// go: internal/translator/antigravity_identity_test.go::TestWrapForAntigravity_HydrogenStripsSamplingParams
#[test]
fn hydrogen_strips_sampling_params() {
    let wrapped = wrap_for_antigravity(
        &json!({"contents": [{"role": "user", "parts": [{"text": "hi"}]}],
                "generationConfig": {"temperature": 0.7, "topP": 0.9, "topK": 30, "maxOutputTokens": 200000}}),
        "proj-1",
        "gemini-4-hydrogen",
        "sess-hydrogen",
    );
    let config = &wrapped["request"]["generationConfig"];
    for key in ["temperature", "topP", "topK"] {
        assert!(config.get(key).is_none(), "{key} survived");
    }
    assert_eq!(config["maxOutputTokens"].as_f64(), Some(200000.0));
}

// go: internal/translator/antigravity_identity_test.go::TestWrapAntigravityImageRequest_HydrogenStripsSamplingParams
#[test]
fn hydrogen_image_request_strips_sampling_params() {
    let wrapped = wrap_antigravity_image_request(
        "a cat",
        "",
        "proj-1",
        "gemini-4-hydrogen-image",
        "1:1",
        "sess-hydrogen-image",
    );
    let config = &wrapped["request"]["generationConfig"];
    for key in ["temperature", "topP", "topK"] {
        assert!(config.get(key).is_none(), "{key} survived");
    }
    assert!(config.get("imageConfig").is_some());
}

// go: internal/translator/antigravity_identity_labels_test.go::TestAntigravityWrapperLabels
#[test]
fn wrapper_labels_describe_the_ids_own_trajectory() {
    for (model, used) in [("claude-sonnet-4-5", "true"), ("gemini-3-pro", "false")] {
        let wrapped = wrap_for_antigravity(
            &json!({"contents": [{"role": "user", "parts": [{"text": "hi"}]}, {"role": "model", "parts": [{"text": "yo"}]}]}),
            "proj-1",
            model,
            "111111111",
        );
        let labels = &wrapped["request"]["labels"];
        assert_eq!(labels["used_claude"], used, "{model}");
        assert_eq!(labels["used_claude_conservative"], used, "{model}");
        assert_eq!(labels["trajectory_id"], trajectory(&wrapped));
        assert_eq!(labels["last_step_index"], "2", "step is contents*2-1");
    }
}

// go: internal/translator/antigravity_identity_labels_test.go::TestStripCompetitivePrompts_DropsEmptySystem
#[test]
fn zcode_only_system_is_dropped() {
    let req = GeminiRequest {
        system_instruction: Some(Content {
            role: "user".into(),
            parts: vec![Part::text("You are ZCode")],
        }),
        contents: vec![Content {
            role: "user".into(),
            parts: vec![Part::text("hi")],
        }],
        ..Default::default()
    };
    assert!(strip_competitive_prompts(&req).system_instruction.is_none());
}

// go: internal/translator/antigravity_tier_test.go::TestAntigravityEffortTier
#[test]
fn effort_tier_reads_suffix_then_body() {
    let cases: [(&str, &str, &str); 13] = [
        (
            "gemini-3.8-flash(low)",
            r#"{"reasoning_effort":"high"}"#,
            "low",
        ),
        ("gemini-3.8-flash", r#"{"reasoning_effort":"high"}"#, "high"),
        (
            "gemini-3.8-flash",
            r#"{"output_config":{"effort":"low"}}"#,
            "low",
        ),
        (
            "gemini-3.8-flash",
            r#"{"reasoning":{"effort":"medium"}}"#,
            "medium",
        ),
        (
            "gemini-3.8-flash",
            r#"{"reasoning_effort":"xhigh"}"#,
            "high",
        ),
        (
            "gemini-3.8-flash",
            r#"{"reasoning_effort":"minimal"}"#,
            "low",
        ),
        (
            "gemini-3.8-flash",
            r#"{"thinking":{"budget_tokens":24576}}"#,
            "high",
        ),
        (
            "gemini-3.8-flash",
            r#"{"thinking":{"budget_tokens":2048}}"#,
            "low",
        ),
        (
            "gemini-3.8-flash",
            r#"{"thinking":{"budget_tokens":8192}}"#,
            "medium",
        ),
        (
            "gemini-3.8-flash",
            r#"{"reasoning_effort":"low","thinking":{"budget_tokens":24576}}"#,
            "low",
        ),
        ("gemini-3.8-flash", "{}", ""),
        ("gemini-3.8-flash", "", ""),
        ("gemini-3.8-flash", r#"{"reasoning_effort":3}"#, ""),
    ];
    for (model, body, want) in cases {
        let body: Value = serde_json::from_str(body).unwrap_or(Value::Null);
        assert_eq!(
            antigravity_effort_tier(model, &body),
            want,
            "{model} {body}"
        );
    }
}

// go: internal/translator/antigravity_tier_test.go::TestAntigravityTieredModel
#[test]
fn tiered_model_follows_effort() {
    let cases: [(&str, &str, &str); 17] = [
        (
            "gemini-3.8-flash",
            r#"{"reasoning_effort":"high"}"#,
            "gemini-3.8-flash-high",
        ),
        (
            "gemini-3.8-flash",
            r#"{"reasoning_effort":"low"}"#,
            "gemini-3.8-flash-low",
        ),
        (
            "gemini-3.8-flash",
            r#"{"reasoning_effort":"medium"}"#,
            "gemini-3.8-flash-medium",
        ),
        ("gemini-3.8-flash", "{}", "gemini-3.8-flash-medium"),
        (
            "gemini-3.8-flash",
            r#"{"thinking":{"budget_tokens":24576}}"#,
            "gemini-3.8-flash-high",
        ),
        (
            "gemini-3.8-flash",
            r#"{"thinking":{"budget_tokens":2048}}"#,
            "gemini-3.8-flash-low",
        ),
        (
            "gemini-3.8-flash",
            r#"{"output_config":{"effort":"high"}}"#,
            "gemini-3.8-flash-high",
        ),
        (
            "gemini-3.8-flash(low)",
            r#"{"reasoning_effort":"high"}"#,
            "gemini-3.8-flash-low",
        ),
        ("gemini-3.8-flash-high", "{}", "gemini-3.8-flash-high"),
        (
            "gemini-4-argon",
            r#"{"reasoning_effort":"low"}"#,
            "gemini-4-argon-low",
        ),
        (
            "gemini-4-carbon",
            r#"{"reasoning_effort":"high"}"#,
            "gemini-4-carbon-high",
        ),
        (
            "gemini-4-carbon",
            r#"{"reasoning_effort":"low"}"#,
            "gemini-4-carbon-low",
        ),
        ("gemini-4-carbon", "{}", "gemini-4-carbon-high"),
        (
            "claude-sonnet-5-5",
            r#"{"reasoning_effort":"low"}"#,
            "claude-sonnet-5-5-low",
        ),
        (
            "gemini-3.8-flash",
            r#"{"reasoning_effort":"turbo"}"#,
            "gemini-3.8-flash-medium",
        ),
        (
            "gemini-3.1-pro",
            r#"{"reasoning_effort":"high"}"#,
            "gemini-pro-agent",
        ),
        (
            "gemini-3.1-pro",
            r#"{"reasoning_effort":"medium"}"#,
            "gemini-pro-agent",
        ),
    ];
    for (model, body, want) in cases {
        let body: Value = serde_json::from_str(body).unwrap();
        assert_eq!(
            antigravity_tiered_model(model, &body),
            want,
            "{model} {body}"
        );
    }
}
