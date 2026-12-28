use busbar_translator::thinking::{
    Intent, ProviderFamily, apply, apply_contents, apply_json_fence, apply_request,
    budget_to_effort, budget_to_level, effort_to_budget, effort_to_gemini_level,
    ensure_output_floor, extract, gemini_budget_output_floor, gemini_config, level_for,
    normalize_display, normalize_openai_level, normalize_provider_mode, openai_level_for,
    resolve_family, set_gemini_thinking, strip, strip_json_fence, to_budget,
    to_kimi_reasoning_effort, to_level, wants_json,
};
use serde_json::{Value, json};

#[test]
fn thinking_level_maps_and_unknown_levels_match_go_tables() {
    for (name, budget) in [
        ("none", 0),
        ("minimal", 512),
        ("low", 1024),
        ("medium", 8192),
        ("high", 24576),
        ("xhigh", 32768),
        ("max", 128000),
    ] {
        assert_eq!(effort_to_budget(name), Some(budget));
    }
    assert_eq!(effort_to_budget("HIGH"), Some(24576));
    assert_eq!(effort_to_budget("bogus"), None);
    for (budget, level) in [
        (0, ""),
        (-5, ""),
        (1, "minimal"),
        (768, "minimal"),
        (769, "low"),
        (4096, "low"),
        (4097, "medium"),
        (16384, "medium"),
        (16385, "high"),
        (28672, "high"),
        (28673, "xhigh"),
        (80384, "xhigh"),
        (80385, "max"),
        (128000, "max"),
    ] {
        assert_eq!(budget_to_level(budget), level, "budget {budget}");
    }
    for (budget, level) in [
        (0, ""),
        (2048, "low"),
        (2049, "medium"),
        (16384, "medium"),
        (16385, "high"),
    ] {
        assert_eq!(budget_to_effort(budget), level);
    }
    for (input, expected) in [
        ("none", "minimal"),
        ("off", "minimal"),
        ("xhigh", "high"),
        ("max", "high"),
        ("medium", "medium"),
        ("banana", "high"),
        ("", "high"),
    ] {
        assert_eq!(effort_to_gemini_level(input), expected);
    }
    assert_eq!(normalize_openai_level("banana", &[]), "medium");
    assert_eq!(
        normalize_openai_level(
            "max",
            &["none", "low", "medium", "high", "xhigh"].map(str::to_owned)
        ),
        "xhigh"
    );
    assert_eq!(normalize_openai_level("ultra", &["max".into()]), "max");
    assert_eq!(normalize_openai_level("ultra", &["ultra".into()]), "ultra");
    assert_eq!(to_level(Some(&Intent::Level("low".into()))), "low");
    assert_eq!(to_level(Some(&Intent::Budget(24576))), "high");
    assert_eq!(to_level(Some(&Intent::Budget(-3))), "medium");
    assert_eq!(to_level(Some(&Intent::Auto)), "auto");
    assert_eq!(to_level(Some(&Intent::None)), "");
    assert_eq!(
        to_budget(Some(&Intent::Budget(100)), Some((1000, 5000))),
        Some(1000)
    );
    assert_eq!(
        to_budget(Some(&Intent::Budget(99999)), Some((1000, 5000))),
        Some(5000)
    );
    assert_eq!(
        to_budget(Some(&Intent::Level("high".into())), None),
        Some(24576)
    );
    assert_eq!(to_budget(Some(&Intent::Auto), None), Some(-1));
    assert_eq!(to_budget(Some(&Intent::Level("bogus".into())), None), None);
    assert_eq!(to_budget(Some(&Intent::None), None), None);
    for (intent, expected) in [
        (Intent::Auto, "high"),
        (Intent::Level("minimal".into()), "low"),
        (Intent::Level("xhigh".into()), "max"),
        (Intent::Level("low".into()), "low"),
        (Intent::Level("medium".into()), "medium"),
        (Intent::Level("high".into()), "high"),
        (Intent::Level("max".into()), "max"),
        (Intent::None, ""),
    ] {
        assert_eq!(to_kimi_reasoning_effort(Some(&intent)), expected);
    }
    assert_eq!(to_kimi_reasoning_effort(None), "");
}

#[test]
fn thinking_intent_extraction_precedence_and_boundary_shapes_match_go() {
    let cases = [
        (json!({}), None),
        (
            json!({"output_config":{"effort":"high"},"reasoning_effort":"low"}),
            Some(Intent::Level("high".into())),
        ),
        (json!({"reasoning_effort":"none"}), Some(Intent::None)),
        (json!({"reasoning_effort":"auto"}), Some(Intent::Auto)),
        (
            json!({"reasoning_effort":" high "}),
            Some(Intent::Level("high".into())),
        ),
        (
            json!({"reasoning":{"effort":"xhigh"}}),
            Some(Intent::Level("xhigh".into())),
        ),
        (json!({"reasoning":{"enabled":false}}), Some(Intent::None)),
        (json!({"reasoning":{"enabled":true}}), Some(Intent::Auto)),
        (
            json!({"reasoning":{"effort":"high","enabled":false}}),
            Some(Intent::Level("high".into())),
        ),
        (
            json!({"reasoning":{"effort":"","enabled":false}}),
            Some(Intent::None),
        ),
        (json!({"thinking":{"type":"disabled"}}), Some(Intent::None)),
        (
            json!({"thinking":{"type":"enabled","budget_tokens":24576}}),
            Some(Intent::Budget(24576)),
        ),
        (json!({"thinking":{"type":"adaptive"}}), Some(Intent::Auto)),
        (
            json!({"thinkingConfig":{"thinkingLevel":"HIGH"}}),
            Some(Intent::Level("high".into())),
        ),
        (
            json!({"generationConfig":{"thinkingConfig":{"thinkingBudget":0}}}),
            Some(Intent::None),
        ),
        (
            json!({"thinkingConfig":{"thinkingBudget":-1}}),
            Some(Intent::Auto),
        ),
        (
            json!({"thinkingConfig":{"thinkingBudget":"8192"}}),
            Some(Intent::Budget(8192)),
        ),
        (
            json!({"request":{"generationConfig":{"thinkingConfig":{"thinkingBudget":4096}}}}),
            Some(Intent::Budget(4096)),
        ),
        (json!({"enable_thinking":false}), Some(Intent::None)),
        (
            json!({"enable_thinking":true,"thinking_budget":"2048"}),
            Some(Intent::Budget(2048)),
        ),
        (json!({"output_config":"high"}), None),
        (json!({"reasoning_effort":5}), None),
        (json!({"reasoning":"high"}), None),
        (
            json!({"thinking":{"type":"budget","budget_tokens":1}}),
            None,
        ),
        (json!({"thinkingConfig":{"includeThoughts":true}}), None),
        (json!({"params":{"reasoning_effort":"high"}}), None),
    ];
    for (body, expected) in cases {
        assert_eq!(extract(&body), expected, "{body}");
    }
    assert_eq!(
        extract(&json!({"output_config":{"effort":"high"},"thinking":{"display":"none"}})),
        Some(Intent::Level("high".into()))
    );
}

#[test]
fn thinking_writer_levels_preserve_auto_and_constrain_unknown_values() {
    for (level, supported, expected) in [
        ("auto", vec![], "auto"),
        (
            "auto",
            vec!["none".into(), "low".into(), "medium".into(), "high".into()],
            "auto",
        ),
        ("low", vec![], "low"),
        ("max", vec![], "xhigh"),
        ("ultra", vec!["max".into()], "max"),
    ] {
        assert_eq!(level_for(level, &supported), expected);
        assert_eq!(
            openai_level_for(level, &supported),
            if level == "auto" { "high" } else { expected }
        );
    }
    assert_eq!(openai_level_for("auto", &[]), "high");
    for asked in ["banana", "ultra"] {
        let mut body = json!({"reasoning_effort":asked});
        apply(
            &mut body,
            ProviderFamily::Step,
            &Intent::Level(asked.into()),
        );
        let emitted = body["reasoning_effort"].as_str().unwrap_or_default();
        assert_ne!(emitted, asked);
        assert!(matches!(
            emitted,
            "none" | "auto" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
        ));
    }
    assert_eq!(normalize_display("off"), "omitted");
}

#[test]
fn thinking_format_resolution_strip_and_suffix_precedence_match_go() {
    assert_eq!(
        resolve_family("openai-responses", "openai"),
        Some(ProviderFamily::OpenAiResponses)
    );
    assert_eq!(
        resolve_family("openai", "claude-budget"),
        Some(ProviderFamily::OpenAi)
    );
    for (model, clean, intent) in [
        ("m", "m", None),
        ("model(high)", "model", Some(Intent::Level("high".into()))),
        ("model(ultra)", "model", Some(Intent::Level("ultra".into()))),
        ("model(8192)", "model", Some(Intent::Budget(8192))),
        ("model(none)", "model", Some(Intent::None)),
        ("model(off)", "model", Some(Intent::None)),
        ("model(auto)", "model", Some(Intent::Auto)),
        ("model(bogus)", "model", None),
        ("model()", "model()", None),
        ("model(a(b))", "model(a(b))", None),
        ("a(b) (high)", "a(b)", Some(Intent::Level("high".into()))),
        (
            "ns/model(low)",
            "ns/model",
            Some(Intent::Level("low".into())),
        ),
        ("model(99999999999999999999)", "model", None),
    ] {
        let mut body = json!({"model":model});
        let changed = apply_request(&mut body, "openai", "openai", None);
        assert_eq!(body["model"], clean);
        assert_eq!(changed, model != clean || intent.is_some());
    }
    let mut suffix = json!({"model":"gpt-5(low)","reasoning_effort":"high"});
    assert!(apply_request(&mut suffix, "openai", "openai", None));
    assert_eq!(suffix["model"], "gpt-5");
    assert_eq!(suffix["reasoning_effort"], "low");
    let mut body = json!({"thinking":{"type":"adaptive"},"reasoning_effort":"high","generationConfig":{"thinkingConfig":{"thinkingLevel":"high"}},"params":{"thinking":{"type":"enabled"}}});
    assert!(strip(&mut body));
    assert!(body.get("thinking").is_none());
    assert!(body.get("reasoning_effort").is_none());
    assert!(body["generationConfig"].get("thinkingConfig").is_none());
    assert!(body["params"].get("thinking").is_none());
}

#[test]
fn gemini_thinking_configuration_clamps_and_floors_outputs() {
    assert_eq!(gemini_budget_output_floor(0), 8192);
    assert!(gemini_budget_output_floor(24576) >= 24576);
    let mut body = json!({"generationConfig":{"maxOutputTokens":100}});
    set_gemini_thinking(&mut body, json!({"thinkingBudget":24576}));
    ensure_output_floor(&mut body, 32768, Some(65536));
    assert_eq!(
        body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
        24576
    );
    assert_eq!(body["generationConfig"]["maxOutputTokens"], 32768);
    let mut capped = json!({"generationConfig":{"maxOutputTokens":1}});
    ensure_output_floor(&mut capped, 65535, Some(4096));
    assert_eq!(capped["generationConfig"]["maxOutputTokens"], 4096);
    assert_eq!(
        gemini_config(
            Some(&Intent::Level("high".into())),
            "gemini-level",
            None,
            &[]
        )
        .0
        .unwrap()["thinkingLevel"],
        "high"
    );
}

#[test]
fn json_fence_wants_and_strip_match_go_corpus() {
    for (request, expected) in [
        (r#"{"response_format":{"type":"json_object"}}"#, true),
        (
            r#"{"response_format":{"type":"json_schema","json_schema":{}}}"#,
            true,
        ),
        (r#"{"response_format":"json_object"}"#, true),
        (r#"{"response_format":"json_schema"}"#, true),
        (r#"{"response_format":"yaml"}"#, false),
        (r#"{"response_format":{"type":"text"}}"#, false),
        (r#"{"messages":[]}"#, false),
        (r#"{"response_format":null}"#, false),
        (r#"{"response_format":{}}"#, false),
        ("not json", false),
    ] {
        assert_eq!(wants_json(request.as_bytes()), expected, "{request}");
    }
    for (input, expected) in [
        (
            "```json\n{\"city\":\"Bandung\"}\n```",
            r#"{"city":"Bandung"}"#,
        ),
        ("```json\n[1,2,3]\n```", "[1,2,3]"),
        ("```\n{\"a\":1}\n```", r#"{"a":1}"#),
        ("```JSON\n{\"a\":1}\n```", r#"{"a":1}"#),
        ("\n\n```json\n{\"a\":1}\n```\n\n", r#"{"a":1}"#),
        (
            "```json\n{\"snippet\":\"```\\ncode\\n```\"}\n```",
            r#"{"snippet":"```\ncode\n```"}"#,
        ),
        (
            "Here is the answer:\n```json\n{\"a\":1}\n```",
            "Here is the answer:\n```json\n{\"a\":1}\n```",
        ),
        ("```json\n{\"a\":1}", "```json\n{\"a\":1}"),
        ("```json\n```", "```json\n```"),
        ("```json\nnot json\n```", "```json\nnot json\n```"),
        (r#"{"a":1}"#, r#"{"a":1}"#),
        (
            "```json\n{\"a\":1}\n```\nHope that helps",
            "```json\n{\"a\":1}\n```\nHope that helps",
        ),
        ("````json\n{\"a\":1}\n````", r#"{"a":1}"#),
        ("`````json\n{\"a\":1}\n`````", r#"{"a":1}"#),
        ("``json\n{\"a\":1}\n``", "``json\n{\"a\":1}\n``"),
    ] {
        assert_eq!(
            strip_json_fence(input.as_bytes()),
            expected.as_bytes(),
            "{input}"
        );
    }
}

#[test]
fn json_fence_gate_updates_contents_without_mutating_unrelated_fields() {
    let request = br#"{"response_format":{"type":"json_object"}}"#;
    let fenced = b"```json\n{\"a\":1}\n```";
    assert_eq!(apply_json_fence(br#"{}"#, fenced), fenced);
    assert_eq!(apply_json_fence(request, fenced), br#"{"a":1}"#);
    let response=br#"{"id":"x","usage":{"total_tokens":12},"choices":[{"message":{"content":"```json\n{\"a\":1}\n```"},"finish_reason":"stop"}]}"#;
    let out: Value = serde_json::from_slice(&apply_contents(request, response)).unwrap();
    assert_eq!(out["id"], "x");
    assert_eq!(out["usage"]["total_tokens"], 12);
    assert_eq!(out["choices"][0]["finish_reason"], "stop");
    assert_eq!(out["choices"][0]["message"]["content"], r#"{"a":1}"#);
    assert_eq!(
        apply_contents(br#"{"response_format":"text"}"#, response),
        response
    );
    let multiple=json!({"choices":[{"message":{"content":"```json\n{\"a\":1}\n```"}},{"message":{"content":"```json\n{\"b\":2}\n```"}}]}).to_string();
    let out: Value = serde_json::from_slice(&apply_contents(request, multiple.as_bytes())).unwrap();
    assert_eq!(out["choices"][0]["message"]["content"], r#"{"a":1}"#);
    assert_eq!(out["choices"][1]["message"]["content"], r#"{"b":2}"#);
}

#[test]
fn provider_mode_aliases_are_normalized_to_supported_vocabulary() {
    for (mode, expected) in [
        ("enabled", None),
        ("disabled", None),
        ("on", Some("on")),
        ("off", Some("off")),
        ("invalid", None),
        (" HIGH ", Some("high")),
    ] {
        assert_eq!(normalize_provider_mode(mode).as_deref(), expected);
    }
}
