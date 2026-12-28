use busbar_providers::caps::get_capabilities_for_model;
use busbar_providers::models::provider_models_for;
use busbar_providers::nous::{
    apply_nous_attribution, apply_nous_thinking, normalize_nous_free_models,
    normalize_nous_models, normalize_routed_nous_models, should_apply_nous_attribution,
};
use busbar_providers::registry::resolve_alias;
use serde_json::{Value, json};

fn tags(body: &Value) -> Vec<String> {
    body["tags"]
        .as_array()
        .expect("tags array")
        .iter()
        .filter_map(|tag| tag.as_str().map(str::to_owned))
        .collect()
}

// go: internal/providers/nous_test.go::TestNousCatalogNormalization
#[test]
fn nous_catalog_normalization() {
    let raw = json!([
        {
            "id": "vendor/text-model", "name": "Vendor Text Model", "context_length": 262144,
            "top_provider": {"max_completion_tokens": 65536},
            "architecture": {"output_modalities": ["text"]}
        },
        {"id": "vendor/embedding-model", "architecture": {"output_modalities": ["embeddings"]}},
        {"id": "vendor/image-model", "architecture": {"output_modalities": ["image"]}},
        {
            "id": "nousresearch/first-party-model", "name": "Nous First Party",
            "description": "First party reasoning model", "context_length": 262144,
            "architecture": {"output_modalities": ["text"]}
        }
    ]);
    let models = normalize_nous_models(&raw);
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].id, "nousresearch/first-party-model");
    assert_eq!(models[1].id, "vendor/text-model");
    assert_eq!(models[1].context_length, Some(262144));
    assert_eq!(models[1].max_output_tokens, Some(65536));
}

// Go wraps the same normaliser for the dashboard (`nous/` selectors) and for the free filter.
#[test]
fn routed_and_free_views_of_the_live_catalog() {
    let payload = json!({"data": [
        {"id": "a/free", "context_length": 300000, "pricing": {"prompt": "0", "completion": 0}},
        {"id": "b/free-short", "context_length": 100000, "pricing": {"prompt": "0", "completion": "0"}},
        {"id": "c/paid", "context_length": 400000, "pricing": {"prompt": "0.1", "completion": "0"}},
        {"id": "d/free-big", "top_provider": {"context_length": 900000}, "pricing": {"prompt": " 0 ", "completion": "0.0"}}
    ]});
    let routed = normalize_routed_nous_models(&payload);
    assert_eq!(routed[0].id, "nous/a/free");
    assert_eq!(routed[0].upstream_model_id, "a/free");
    let wire = serde_json::to_value(&routed[0]).expect("json");
    assert_eq!(wire["upstreamModelId"], "a/free");
    assert_eq!(wire["contextLength"], 300000);
    assert!(wire.get("description").is_none() && wire.get("maxOutputTokens").is_none());

    let free: Vec<_> = normalize_nous_free_models(&payload)
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(free, ["d/free-big", "a/free"]);
}

// go: internal/providers/nous_test.go::TestNousCapabilities
#[test]
fn nous_capabilities() {
    let models = provider_models_for("nous").expect("nous models");
    // (context window, max output, vision, video)
    let want: [(&str, u32, u32, bool, bool); 8] = [
        ("meituan/longcat-2.0:free", 1048756, 262144, false, false),
        ("meituan/longcat-2.5-preview:free", 1048576, 131072, true, false),
        ("stepfun/step-5-preview:free", 1000000, 64000, true, true),
        ("upstage/solar-mini4:free", 524288, 131072, false, false),
        ("stepfun/step-3.7-flash:free", 262144, 256000, true, true),
        ("poolside/laguna-s-2.1:free", 262144, 131072, false, false),
        ("poolside/laguna-xs-2.1:free", 262144, 32768, false, false),
        ("stealth/missingno", 262144, 131072, false, false),
    ];
    assert_eq!(models.len(), want.len());
    for id in models {
        let (_, window, output, vision, video) = *want
            .iter()
            .find(|row| row.0 == id)
            .unwrap_or_else(|| panic!("{id} is registered but not in the spec table"));
        let caps = get_capabilities_for_model("nous", id);
        assert!(caps.tools, "{id}: tools");
        assert!(caps.reasoning, "{id}: reasoning");
        assert_eq!(caps.thinking_format, "nous", "{id}");
        assert_eq!(caps.context_window, window, "{id}: contextWindow");
        assert_eq!(caps.max_output, output, "{id}: maxOutput");
        assert_eq!(caps.vision, vision, "{id}: vision");
        assert_eq!(caps.video_input, video, "{id}: videoInput");
    }
}

// go: internal/providers/nous_test.go::TestNousAttribution
#[test]
fn nous_attribution() {
    let body = json!({"model": "stepfun/step-5-preview:free", "messages": [{"role": "user", "content": "hi"}]});

    let mut out = body.clone();
    apply_nous_attribution(&mut out);
    for want in ["product=9router", "client=9router", "user=9router"] {
        assert!(tags(&out).contains(&want.to_owned()), "missing {want}");
    }

    let mut out = body.clone();
    out["tags"] = json!(["product=my-app", "user=", "client= ", "custom=value"]);
    apply_nous_attribution(&mut out);
    let got = tags(&out);
    assert!(got.contains(&"product=my-app".into()));
    assert!(!got.contains(&"product=9router".into()));
    assert!(got.contains(&"custom=value".into()));
    assert!(got.contains(&"client=9router".into()));
    assert!(got.contains(&"user=9router".into()));
    assert!(!got.contains(&"user=".into()) && !got.contains(&"client= ".into()));

    for malformed in [json!("user=alice"), json!(42), json!({"user": "alice"})] {
        let mut out = body.clone();
        out["tags"] = malformed;
        let before = out.clone();
        apply_nous_attribution(&mut out);
        assert_eq!(out, before, "malformed tags are preserved for upstream validation");
    }
}

// go: internal/providers/nous_test.go::TestShouldApplyNousAttribution
#[test]
fn should_apply_nous_attribution_table() {
    for (url, want) in [
        ("https://api.example.test/v1", false),
        ("https://inference-api.nousresearch.com.evil.test/v1", false),
        ("https://user@evil.test/v1", false),
        ("http://inference-api.nousresearch.com/v1", false),
        ("not-a-url", false),
        ("https://inference-api.nousresearch.com/v1", true),
        ("https://inference-api.nousresearch.com/v1/chat/completions", true),
    ] {
        assert_eq!(should_apply_nous_attribution(url), want, "{url}");
    }
}

fn thinking(model: &str, provider: &str, extra: Value) -> Value {
    let mut body = json!({"model": model, "messages": [{"role": "user", "content": "hi"}]});
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    apply_nous_thinking(&mut body, provider, model);
    body
}

// go: internal/providers/nous_test.go::TestApplyNousThinking
#[test]
fn apply_nous_thinking_cases() {
    let out = thinking("meituan/longcat-2.0:free", "nous", json!({"reasoning_effort": "high"}));
    assert!(out.get("reasoning_effort").is_none());
    assert_eq!(out["reasoning"], json!({"enabled": true, "effort": "high"}));

    let out = thinking("stepfun/step-5-preview:free", "nous", json!({"reasoning_effort": "auto"}));
    assert!(out.get("reasoning_effort").is_none());
    assert_eq!(out["reasoning"], json!({"enabled": true, "effort": "medium"}));

    let out = thinking("meituan/longcat-2.0:free", "nous", json!({"reasoning_effort": "none"}));
    assert!(out.get("reasoning_effort").is_none() && out.get("reasoning").is_none());

    let extra = json!({"reasoning_effort": "high"});
    let out = thinking("gpt-4o", "nous", extra.clone());
    assert_eq!(out["reasoning_effort"], "high");
    assert!(out.get("reasoning").is_none());

    let out = thinking("meituan/longcat-2.0:free", "nous", json!({}));
    assert_eq!(out, json!({"model": "meituan/longcat-2.0:free", "messages": [{"role": "user", "content": "hi"}]}));

    let out = thinking("meituan/longcat-2.0:free", "openai-compatible-chat-x", extra);
    assert_eq!(out["reasoning_effort"], "high");
    assert!(out.get("reasoning").is_none());
}

// go: internal/providers/nous_test.go::TestNousAlias_Deduplicated
#[test]
fn nous_alias_deduplicated() {
    assert_eq!(resolve_alias("ns"), "nous");
    assert!(!provider_models_for("ns").expect("ns models").is_empty());
    assert_eq!(
        get_capabilities_for_model("nous", "meituan/longcat-2.0:free").thinking_format,
        "nous"
    );
}
