//! Go `provider_prefs_test.go`, `provider_prefs_resolution_test.go`,
//! `provider_prefs_handler_test.go`.

use std::collections::{BTreeMap, HashMap};

use busbar_chat::provider_prefs::{
    PriceCeiling, ProviderPreferences, Requirements, resolve_model_with_prefs, split_provider_model,
};
use busbar_chat::provider_sort::SortMetrics;
use busbar_providers::caps::set_model_caps_overrides;
use busbar_providers::r#override::{ModelCapsOverride, decode_caps_override};
use serde_json::{Value, json};

use crate::common::{Reply, call, fixture, spawn_mock};

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn parse(body: &str) -> ProviderPreferences {
    ProviderPreferences::parse_bytes(body.as_bytes())
}

fn requirements(keys: &[&str]) -> Requirements {
    keys.iter().map(|key| ((*key).to_owned(), true)).collect()
}

fn nodes(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(prefix, node)| ((*prefix).to_owned(), (*node).to_owned()))
        .collect()
}

fn ceiling(prompt: Option<f64>, completion: Option<f64>) -> Option<PriceCeiling> {
    Some(PriceCeiling { prompt, completion })
}

/// The capability overrides are process-wide: tests that install one hold this lock and the guard
/// clears them again.
static OVERRIDE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct ToolsOff {
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl ToolsOff {
    /// An operator override that pins `tools` false for `groq/big-pickle`.
    fn install() -> Self {
        let lock = OVERRIDE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let off: ModelCapsOverride = decode_caps_override(br#"{"tools":false}"#).expect("override");
        set_model_caps_overrides(BTreeMap::from([(("groq".into(), "big-pickle".into()), off)]));
        Self { _lock: lock }
    }
}

impl Drop for ToolsOff {
    fn drop(&mut self) {
        set_model_caps_overrides(BTreeMap::new());
    }
}

#[derive(Default)]
struct Parsed {
    name: &'static str,
    body: &'static str,
    active: bool,
    order: &'static [&'static str],
    only: &'static [&'static str],
    ignore: &'static [&'static str],
    no_falls: bool,
    prompt_cap: Option<f64>,
    completion_cap: Option<f64>,
    require_parameters: bool,
    want_requirements: &'static [&'static str],
    sort: &'static str,
}

// go: internal/handlers/chat/provider_prefs_test.go::TestParseProviderPreferences
#[test]
fn parse_provider_preferences_table() {
    let cases = [
        Parsed { name: "absent object is inert", body: r#"{"model":"x","messages":[]}"#, ..Default::default() },
        Parsed { name: "malformed object is inert", body: r#"{"provider":{"only":123}}"#, ..Default::default() },
        Parsed { name: "only restricts", body: r#"{"provider":{"only":["openai"]}}"#, active: true, only: &["openai"], ..Default::default() },
        Parsed { name: "ignore excludes", body: r#"{"provider":{"ignore":["deepseek","groq"]}}"#, active: true, ignore: &["deepseek", "groq"], ..Default::default() },
        Parsed { name: "order lists", body: r#"{"provider":{"order":["groq","openai"]}}"#, active: true, order: &["groq", "openai"], ..Default::default() },
        Parsed { name: "sort price activates and parses", body: r#"{"provider":{"sort":"price"}}"#, active: true, sort: "price", ..Default::default() },
        Parsed { name: "sort latency normalizes", body: r#"{"provider":{"sort":" LATENCY "}}"#, active: true, sort: "latency", ..Default::default() },
        Parsed { name: "a misspelled sort value arms nothing", body: r#"{"provider":{"sort":"throughpu"}}"#, ..Default::default() },
        Parsed { name: "a sort value outside the metric set is inert", body: r#"{"provider":{"sort":"none"}}"#, ..Default::default() },
        Parsed { name: "allow_fallbacks false activates", body: r#"{"provider":{"allow_fallbacks":false}}"#, active: true, no_falls: true, ..Default::default() },
        Parsed { name: "nested provider field is not the object", body: r#"{"messages":[{"role":"user","content":"tell me about the provider"}]}"#, ..Default::default() },
        Parsed { name: "max_price caps both axes", body: r#"{"provider":{"max_price":{"prompt":1,"completion":2}}}"#, active: true, prompt_cap: Some(1.0), completion_cap: Some(2.0), ..Default::default() },
        Parsed { name: "max_price caps only the axis sent", body: r#"{"provider":{"max_price":{"prompt":1}}}"#, active: true, prompt_cap: Some(1.0), ..Default::default() },
        Parsed { name: "an empty max_price object arms nothing", body: r#"{"provider":{"max_price":{}}}"#, ..Default::default() },
        Parsed { name: "a malformed max_price value leaves the steer inert", body: r#"{"provider":{"max_price":5}}"#, ..Default::default() },
        Parsed { name: "a string max_price axis arms nothing", body: r#"{"provider":{"max_price":{"prompt":"x"}}}"#, ..Default::default() },
        Parsed { name: "an overflowing max_price axis arms nothing", body: r#"{"provider":{"max_price":{"prompt":1e400}}}"#, ..Default::default() },
        Parsed { name: "a malformed max_price axis keeps the members after it", body: r#"{"provider":{"max_price":{"prompt":"x"},"only":["openai"]}}"#, active: true, only: &["openai"], ..Default::default() },
        Parsed { name: "require_parameters arms on its own", body: r#"{"provider":{"require_parameters":true},"messages":[{"role":"user","content":"hi"}]}"#, active: true, require_parameters: true, ..Default::default() },
        Parsed { name: "require_parameters carries the detected capabilities", body: r#"{"provider":{"require_parameters":true},"messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"f"}}]}"#, active: true, require_parameters: true, want_requirements: &["tools"], ..Default::default() },
        Parsed { name: "require_parameters defaults off and reads no capabilities", body: r#"{"messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"f"}}]}"#, ..Default::default() },
    ];
    for case in cases {
        let got = parse(case.body);
        let name = case.name;
        assert_eq!(got.is_active(), case.active, "{name}: active");
        assert_eq!(got.only, strings(case.only), "{name}: only");
        assert_eq!(got.ignore, strings(case.ignore), "{name}: ignore");
        assert_eq!(got.order, strings(case.order), "{name}: order");
        if let Some(allow) = got.allow_fallbacks {
            assert_eq!(allow, !case.no_falls, "{name}: allow_fallbacks");
        }
        let (prompt, completion) = got
            .max_price
            .as_ref()
            .map_or((None, None), |cap| (cap.prompt, cap.completion));
        assert_eq!(prompt, case.prompt_cap, "{name}: prompt cap");
        assert_eq!(completion, case.completion_cap, "{name}: completion cap");
        assert_eq!(got.require_parameters, case.require_parameters, "{name}: require_parameters");
        assert_eq!(got.requirements, requirements(case.want_requirements), "{name}: requirements");
        assert_eq!(got.sort, case.sort, "{name}: sort");
    }
}

fn key(preferences: &ProviderPreferences) -> String {
    String::from_utf8(preferences.canonical()).expect("canonical key is utf-8")
}

// go: internal/handlers/chat/provider_prefs_test.go::TestProviderPreferencesMaxPriceReachesTheCacheKey
#[test]
fn an_armed_max_price_reaches_the_cache_key() {
    let armed = key(&parse(r#"{"provider":{"max_price":{"prompt":1}}}"#));
    assert!(!armed.is_empty(), "an armed max_price rendered no canonical key bytes");
    assert!(armed.contains("max_price"), "canonical key {armed} does not name the ceiling");
    assert!(key(&parse(r#"{"provider":{"max_price":{}}}"#)).is_empty(), "an unarmed max_price changed the key");
    assert!(key(&parse(r#"{"model":"m"}"#)).is_empty(), "a request without a steer changed the key");
}

// go: internal/handlers/chat/provider_prefs_test.go::TestProviderPreferencesSortReachesTheCacheKey
#[test]
fn the_sort_metric_reaches_the_cache_key() {
    let price = key(&parse(r#"{"provider":{"sort":"price"}}"#));
    assert!(!price.is_empty(), "an armed sort rendered no canonical key bytes");
    assert!(price.contains(r#""sort":"price""#), "canonical key {price} does not name the metric");
    let latency = key(&parse(r#"{"provider":{"sort":"latency"}}"#));
    assert_ne!(latency, price, "a price-sorted and a latency-sorted request shared one cache key");
    let off = key(&parse(r#"{"provider":{"order":["groq"]}}"#));
    assert!(!off.contains("sort"), "a steer without sort changed its cache key bytes");
    assert!(key(&parse(r#"{"provider":{"sort":"typo"}}"#)).is_empty(), "a misspelled sort value armed the steer");
}

// go: internal/handlers/chat/provider_prefs_test.go::TestProviderPreferencesRequireParametersReachesTheCacheKey
#[test]
fn require_parameters_reaches_the_cache_key_with_its_capabilities() {
    let with_tools = key(&parse(
        r#"{"provider":{"require_parameters":true},"messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"f"}}]}"#,
    ));
    assert!(!with_tools.is_empty(), "an armed require_parameters rendered no canonical key bytes");
    for needle in ["require_parameters", "requirements", "tools"] {
        assert!(with_tools.contains(needle), "canonical key {with_tools} lacks {needle}");
    }
    let without_tools = key(&parse(
        r#"{"provider":{"require_parameters":true},"messages":[{"role":"user","content":"hi"}]}"#,
    ));
    assert_ne!(without_tools, with_tools, "a request that sent tools and one that did not shared one key");
    let off = key(&parse(
        r#"{"messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"f"}}]}"#,
    ));
    assert!(off.is_empty(), "a steer-less request carrying tools changed the key: {off}");
    let not_armed = key(&parse(r#"{"provider":{"only":["groq"]}}"#));
    assert!(!not_armed.contains("requirements"), "a steer without the requirement carried it: {not_armed}");
}

// go: internal/handlers/chat/provider_prefs_test.go::TestProviderPreferencesCanonicalKeyIsDeterministic
#[test]
fn the_canonical_key_is_deterministic() {
    let body = concat!(
        r#"{"provider":{"require_parameters":true},"#,
        r#""messages":[{"role":"user","content":["#,
        r#"{"type":"text","text":"Summarize the Go memory model."},"#,
        r#"{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]}],"#,
        r#""tools":[{"type":"function","function":{"name":"lookup"}}]}"#
    );
    let prefs = parse(body);
    assert!(prefs.requirements.len() >= 2, "probe body detected {:?}", prefs.requirements);
    let first = key(&prefs);
    assert!(!first.is_empty());
    for round in 0..40 {
        assert_eq!(key(&parse(body)), first, "parse {round} rendered a different key");
    }
}

// go: internal/handlers/chat/provider_prefs_test.go::TestStripProviderPreferencesField
#[test]
fn stripping_the_provider_field() {
    let take = |text: &str| {
        let mut body: Value = serde_json::from_str(text).expect("body json");
        let prefs = ProviderPreferences::take(&mut body);
        (prefs, body)
    };

    let (_, stripped) = take(
        r#"{"model":"deepseek/deepseek-chat","messages":[{"role":"user","content":"hi"}],"provider":{"only":["deepseek"]}}"#,
    );
    let text = stripped.to_string();
    assert!(!text.contains(r#""provider""#), "stripped body still carries the provider field: {text}");
    assert!(text.contains("deepseek/deepseek-chat") && text.contains(r#""hi""#), "lost request fields: {text}");

    // An escaped key spelling is the same member once JSON escapes are decoded.
    let (prefs, stripped) =
        take(r#"{"model":"m","messages":[],"prov\u0069der":{"only":["deepseek"]}}"#);
    assert!(prefs.is_active(), "escaped key spelling did not parse the preferences");
    let text = stripped.to_string();
    assert!(!text.to_lowercase().contains("provider") && !text.contains("only"), "{text}");
    assert!(text.contains(r#""model""#), "stripped body lost the model member: {text}");

    let untouched = r#"{"model":"deepseek/deepseek-chat"}"#;
    let (prefs, stripped) = take(untouched);
    assert!(!prefs.is_active());
    assert_eq!(stripped, serde_json::from_str::<Value>(untouched).unwrap());

    // Integers past 2^53 must survive the strip, and the output must be byte-stable.
    let big = concat!(
        r#"{"model":"m","max_tokens":9007199254740993,"seed":18446744073709551615,"#,
        r#""messages":[{"role":"user","content":"hi"}],"provider":{"only":["deepseek"]}}"#
    );
    let (_, stripped) = take(big);
    let text = stripped.to_string();
    assert!(text.contains("9007199254740993"), "max_tokens was mutated: {text}");
    assert!(text.contains("18446744073709551615"), "seed was mutated: {text}");
    let distinct: std::collections::HashSet<String> =
        (0..20).map(|_| take(big).1.to_string()).collect();
    assert_eq!(distinct.len(), 1, "stripped output is not byte-stable");

    let nested = r#"{"messages":[{"role":"user","content":"tell me about the provider"}]}"#;
    let (_, stripped) = take(nested);
    assert_eq!(stripped, serde_json::from_str::<Value>(nested).unwrap());
}

struct FilterCase {
    name: &'static str,
    prefs: ProviderPreferences,
    candidates: &'static [&'static str],
    /// `None` is the expected error.
    want: Option<&'static [&'static str]>,
}

fn case(
    name: &'static str,
    prefs: ProviderPreferences,
    candidates: &'static [&'static str],
    want: Option<&'static [&'static str]>,
) -> FilterCase {
    FilterCase { name, prefs, candidates, want }
}

// go: internal/handlers/chat/provider_prefs_test.go::TestProviderPreferencesFilterCandidates
#[test]
fn filter_candidates_table() {
    let _tools_off = ToolsOff::install();
    let nodes = nodes(&[("myprefix", "my-custom-node"), ("oa", "oa-node")]);
    const DEEP: &str = "deepseek/deepseek-chat";
    const GROQ: &str = "groq/llama-3.3-70b-versatile";
    let p = |f: &dyn Fn(&mut ProviderPreferences)| {
        let mut prefs = ProviderPreferences::default();
        f(&mut prefs);
        prefs
    };
    let cases = vec![
        case("inert prefs pass the list through", ProviderPreferences::default(), &[DEEP, GROQ], Some(&[DEEP, GROQ])),
        case("ignore drops the provider", p(&|x| x.ignore = strings(&["deepseek"])), &[DEEP, GROQ], Some(&[GROQ])),
        case("only keeps the allowlist", p(&|x| x.only = strings(&["groq"])), &[DEEP, GROQ, "openai/gpt-5"], Some(&[GROQ])),
        case("order is a stable preference, not an allowlist", p(&|x| x.order = strings(&["groq", "deepseek"])), &[DEEP, "openai/gpt-5", GROQ], Some(&[GROQ, DEEP, "openai/gpt-5"])),
        case("allow_fallbacks false turns order into a hard allowlist", p(&|x| { x.order = strings(&["groq"]); x.allow_fallbacks = Some(false); }), &[DEEP, GROQ], Some(&[GROQ])),
        case("a hard order nothing survives is an error", p(&|x| { x.order = strings(&["anthropic"]); x.allow_fallbacks = Some(false); }), &[DEEP, GROQ], None),
        case("only that matches nothing is an error", p(&|x| x.only = strings(&["anthropic"])), &[DEEP], None),
        case("aliases resolve to the canonical id", p(&|x| x.ignore = strings(&["oa"])), &["openai/gpt-5", GROQ], Some(&[GROQ])),
        case("a node prefix entry matches its node id", p(&|x| x.ignore = strings(&["my-custom-node"])), &["myprefix/some-model", DEEP], Some(&[DEEP])),
        case("a node prefix entry matches the client-facing prefix", p(&|x| x.ignore = strings(&["myprefix"])), &["myprefix/some-model", DEEP], Some(&[DEEP])),
        case("an empty candidate list is passed through", p(&|x| x.only = strings(&["anthropic"])), &[], Some(&[])),
        case("an alias-named node prefix is not matched by the registry id", p(&|x| x.ignore = strings(&["openai"])), &["oa/some-model", DEEP], Some(&["oa/some-model", DEEP])),
        case("the literal prefix spelling still excludes the node", p(&|x| x.ignore = strings(&["oa"])), &["oa/some-model", DEEP], Some(&[DEEP])),
        case("max_price drops the entry over the input cap", p(&|x| x.max_price = ceiling(Some(0.15), None)), &[DEEP, "openai/gpt-5"], Some(&[DEEP])),
        case("max_price drops the entry over the output cap", p(&|x| x.max_price = ceiling(None, Some(0.30))), &[DEEP, "openai/gpt-5"], Some(&[DEEP])),
        case("max_price drops the entry it cannot price", p(&|x| x.max_price = ceiling(Some(10.0), None)), &[GROQ, DEEP], Some(&[DEEP])),
        case("max_price keeps an entry priced exactly at the cap", p(&|x| x.max_price = ceiling(Some(0.14), None)), &[DEEP], Some(&[DEEP])),
        case("a cap every candidate exceeds is an error", p(&|x| x.max_price = ceiling(Some(0.001), None)), &[DEEP, "openai/gpt-5"], None),
        case("max_price composes with only", p(&|x| { x.only = strings(&["deepseek", "openai"]); x.max_price = ceiling(Some(0.15), None); }), &[DEEP, "openai/gpt-5", "anthropic/claude-sonnet-4.5"], Some(&[DEEP])),
        case("max_price keeps a free model", p(&|x| x.max_price = ceiling(Some(0.0), None)), &["groq/big-pickle"], Some(&["groq/big-pickle"])),
        case("require_parameters drops the member without tools", p(&|x| { x.require_parameters = true; x.requirements = requirements(&["tools"]); }), &[DEEP, "groq/big-pickle"], Some(&[DEEP])),
        case("require_parameters keeps only the member that can serve the modality", p(&|x| { x.require_parameters = true; x.requirements = requirements(&["vision"]); }), &[DEEP, "openai/gpt-5"], Some(&["openai/gpt-5"])),
        case("an armed requirement with nothing detected passes every member", p(&|x| x.require_parameters = true), &[DEEP, "openai/gpt-5"], Some(&[DEEP, "openai/gpt-5"])),
        case("require_parameters composes with max_price", p(&|x| { x.max_price = ceiling(Some(0.2), None); x.require_parameters = true; x.requirements = requirements(&["tools"]); }), &[DEEP, "openai/gpt-5", "groq/big-pickle"], Some(&[DEEP])),
        case("a requirement no member satisfies is an error", p(&|x| { x.require_parameters = true; x.requirements = requirements(&["videoInput"]); }), &[DEEP], None),
    ];
    for case in cases {
        let candidates = strings(case.candidates);
        let got = case.prefs.filter_candidates(&candidates, &nodes);
        match case.want {
            None => assert!(got.is_err(), "{}: expected an error, got {got:?}", case.name),
            Some(want) => assert_eq!(got.as_deref(), Ok(strings(want).as_slice()), "{}", case.name),
        }
    }
}

// go: internal/handlers/chat/provider_prefs_test.go::TestProviderPreferencesAllowsSingle
#[test]
fn allows_single_table() {
    let nodes = nodes(&[("bn", "openai-compatible-chat-bn")]);
    let p = |f: &dyn Fn(&mut ProviderPreferences)| {
        let mut prefs = ProviderPreferences::default();
        f(&mut prefs);
        prefs
    };
    // (name, prefs, provider, model, want error)
    let cases = vec![
        ("no prefs permits anything", ProviderPreferences::default(), "deepseek", "deepseek-chat", false),
        ("matching only permits", p(&|x| x.only = strings(&["deepseek"])), "deepseek", "deepseek-chat", false),
        ("outside only is rejected", p(&|x| x.only = strings(&["openai"])), "deepseek", "deepseek-chat", true),
        ("ignored provider is rejected", p(&|x| x.ignore = strings(&["groq"])), "groq", "llama-3.3-70b-versatile", true),
        ("order alone never rejects a single provider", p(&|x| x.order = strings(&["groq"])), "deepseek", "deepseek-chat", false),
        ("alias spellings match the canonical id", p(&|x| x.only = strings(&["oa"])), "openai", "gpt-5", false),
        ("a node request is excluded by its node id", p(&|x| x.ignore = strings(&["openai-compatible-chat-bn"])), "openai-compatible-chat-bn", "some-model", true),
        ("a node request is excluded by the client-facing prefix", p(&|x| x.ignore = strings(&["bn"])), "openai-compatible-chat-bn", "some-model", true),
        ("an unrelated prefix does not exclude the node", p(&|x| x.ignore = strings(&["other"])), "openai-compatible-chat-bn", "some-model", false),
        ("a single model over the input cap is rejected", p(&|x| x.max_price = ceiling(Some(1.0), None)), "openai", "gpt-5", true),
        ("a single model under the cap is permitted", p(&|x| x.max_price = ceiling(Some(1.25), None)), "openai", "gpt-5", false),
        ("a single model over the output cap is rejected", p(&|x| x.max_price = ceiling(Some(1.0), Some(0.20))), "deepseek", "deepseek-chat", true),
        ("a single model missing the required parameter is rejected", p(&|x| { x.require_parameters = true; x.requirements = requirements(&["vision"]); }), "groq", "big-pickle", true),
        ("a single model carrying the required parameter is permitted", p(&|x| { x.require_parameters = true; x.requirements = requirements(&["tools"]); }), "deepseek", "deepseek-chat", false),
        ("an armed requirement with nothing detected permits", p(&|x| x.require_parameters = true), "groq", "big-pickle", false),
        ("a requirement outside the detected set is never checked", p(&|x| { x.require_parameters = true; x.requirements = requirements(&["vision"]); }), "groq", "big-pickle", true),
    ];
    for (name, prefs, provider, model, want_err) in cases {
        let got = prefs.allows_single(provider, model, &nodes);
        assert_eq!(got.is_err(), want_err, "{name}: {got:?}");
    }
}

// go: internal/handlers/chat/provider_prefs_test.go::TestProviderPreferencesToolsRequirementRejectsOperatorDisabledTools
#[test]
fn an_operator_disabled_tools_flag_is_rejected_for_a_tools_requirement() {
    let _tools_off = ToolsOff::install();
    let prefs = ProviderPreferences {
        require_parameters: true,
        requirements: requirements(&["tools"]),
        ..Default::default()
    };
    assert!(
        prefs.allows_single("groq", "big-pickle", &HashMap::new()).is_err(),
        "allows_single accepted a model whose operator override disabled tools"
    );
}

// go: internal/handlers/chat/provider_prefs_test.go::TestSplitProviderModel
#[test]
fn split_provider_model_cases() {
    for (entry, provider, model) in [
        ("deepseek/deepseek-chat", "deepseek", "deepseek-chat"),
        ("myprefix/some/model", "myprefix", "some/model"),
        ("bare", "bare", ""),
    ] {
        assert_eq!(split_provider_model(entry), (provider, model), "{entry}");
    }
}

// go: internal/handlers/chat/provider_prefs_test.go::TestProviderPreferencesReorder
#[test]
fn reorder_cases() {
    let metrics = SortMetrics::default();
    let nodes_map = nodes(&[("myprefix", "my-custom-node")]);
    let candidates = strings(&["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"]);
    let order = |items: &[&str]| ProviderPreferences { order: strings(items), ..Default::default() };

    let got = order(&["groq"]).reorder(&candidates, &nodes_map, &metrics);
    assert_eq!(got, strings(&["groq/llama-3.3-70b-versatile", "deepseek/deepseek-chat"]));

    let ignoring = ProviderPreferences { ignore: strings(&["x"]), ..Default::default() };
    assert_eq!(ignoring.reorder(&candidates, &nodes_map, &metrics), candidates);

    assert_eq!(order(&["groq"]).reorder(&candidates[..1], &nodes_map, &metrics), candidates[..1]);

    let alias_nodes = nodes(&[("oa", "oa-node")]);
    let got = order(&["openai", "deepseek"]).reorder(
        &strings(&["oa/some-model", "deepseek/deepseek-chat"]),
        &alias_nodes,
        &metrics,
    );
    assert_eq!(got, strings(&["deepseek/deepseek-chat", "oa/some-model"]));
    let got = order(&["oa", "deepseek"]).reorder(
        &strings(&["deepseek/deepseek-chat", "oa/some-model"]),
        &alias_nodes,
        &metrics,
    );
    assert_eq!(got, strings(&["oa/some-model", "deepseek/deepseek-chat"]));
}

// go: internal/handlers/chat/provider_prefs_resolution_test.go::TestResolveModelWithPrefs_ComboFilterAndOrder
#[test]
fn resolving_a_combo_filters_and_orders_by_the_steer() {
    let f = fixture();
    f.combo("duo", &["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"], "fallback");

    let info = resolve_model_with_prefs(&f.state, "duo", &ProviderPreferences::default()).expect("no prefs");
    assert_eq!(info.combo_models.len(), 2, "no prefs leaves the combo untouched");

    let ignoring = ProviderPreferences { ignore: strings(&["deepseek"]), ..Default::default() };
    let info = resolve_model_with_prefs(&f.state, "duo", &ignoring).expect("ignore");
    assert_eq!(info.combo_models, strings(&["groq/llama-3.3-70b-versatile"]));
    assert_eq!((info.provider.as_str(), info.model.as_str()), ("groq", "llama-3.3-70b-versatile"));
    assert_eq!(info.connection_id, "", "the member picks its own connection");

    let ordering = ProviderPreferences { order: strings(&["groq"]), ..Default::default() };
    let info = resolve_model_with_prefs(&f.state, "duo", &ordering).expect("order");
    assert_eq!(
        info.combo_models,
        strings(&["groq/llama-3.3-70b-versatile", "deepseek/deepseek-chat"])
    );

    let only = ProviderPreferences { only: strings(&["anthropic"]), ..Default::default() };
    let error = resolve_model_with_prefs(&f.state, "duo", &only).expect_err("every member excluded");
    assert!(error.to_string().contains("provider"), "{error}");
}

// go: internal/handlers/chat/provider_prefs_resolution_test.go::TestResolveModelWithPrefs_SingleModel
#[test]
fn resolving_a_single_model_honours_the_steer() {
    let f = fixture();
    let info = resolve_model_with_prefs(&f.state, "deepseek/deepseek-chat", &ProviderPreferences::default())
        .expect("no prefs");
    assert_eq!(info.provider, "deepseek");

    let ignoring = ProviderPreferences { ignore: strings(&["deepseek"]), ..Default::default() };
    assert!(resolve_model_with_prefs(&f.state, "deepseek/deepseek-chat", &ignoring).is_err());

    let only = ProviderPreferences { only: strings(&["deepseek"]), ..Default::default() };
    let info = resolve_model_with_prefs(&f.state, "deepseek/deepseek-chat", &only).expect("allowed");
    assert_eq!(info.model, "deepseek-chat");
}

// go: internal/handlers/chat/provider_prefs_handler_test.go::TestHandleChatCompletions_ProviderPreferences
#[tokio::test]
async fn the_provider_object_steers_resolution_and_never_reaches_the_upstream() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-mock", 0, &upstream.url);
    let request = |only: &str| {
        json!({
            "model": "deepseek/deepseek-chat",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": false,
            "provider": {"only": [only]},
        })
    };

    let (status, _, body) = call(&f.app(), "/chat/completions", &request("deepseek")).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let sent = upstream.bodies.lock()[0].clone();
    assert!(sent.get("provider").is_none(), "upstream received the client-only provider field: {sent}");
    assert!(sent.to_string().contains("deepseek-chat"), "upstream body lost the model: {sent}");

    let (status, _, body) = call(&f.app(), "/chat/completions", &request("openai")).await;
    assert_eq!(status.as_u16(), 400, "{body}");
    assert!(body.contains("provider preferences"), "{body}");
}
