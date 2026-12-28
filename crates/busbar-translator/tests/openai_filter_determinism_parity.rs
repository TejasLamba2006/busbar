use busbar_translator::{
    claude::translate_claude_to_openai_request,
    gemini::{GeminiContext, ModelCaps, stores::NoStores, translate_openai_to_gemini},
    responses::responses_to_chat_request,
    shared::{
        openai_filter::{FilterError, FilterOptions, filter_openai_format},
        schema::sanitize_openai_tools,
    },
};
use serde_json::{Value, json};

struct DeterministicCaps;
impl ModelCaps for DeterministicCaps {
    fn supports_thinking(&self, _: &str, _: &str) -> bool {
        false
    }
    fn thinking_format(&self, _: &str, _: &str) -> Option<&str> {
        None
    }
    fn max_output_tokens(&self, _: &str, _: &str) -> Option<u64> {
        None
    }
    fn supported_thinking_levels(&self, _: &str, _: &str) -> &[String] {
        &[]
    }
}

struct DeterministicNoPlan;
impl busbar_translator::gemini::ThinkingPlanner for DeterministicNoPlan {
    fn plan(
        &self,
        _: &str,
        _: &Value,
        _: &dyn ModelCaps,
    ) -> Option<busbar_translator::gemini::ThinkingPlan> {
        None
    }
}

// go: internal/translator/openai_filter_determinism_test.go::TestFilterToOpenAIFormatJSONDeterministic
#[test]
fn test_filter_to_openai_format_json_deterministic() {
    let body = json!({"model":"m","max_tokens":128,"temperature":0.5,"stream":true,"messages":[{"role":"developer","content":"sys"},{"role":"user","content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"hi"}]}],"tool_choice":{"type":"any"}});
    let mut expected = body.clone();
    filter_openai_format(&mut expected, FilterOptions::default()).unwrap();
    let first = expected.to_string();
    assert_eq!(serde_json::from_str::<Value>(&first).unwrap(), expected);
    for _ in 0..100 {
        let mut current = body.clone();
        filter_openai_format(&mut current, FilterOptions::default()).unwrap();
        assert_eq!(current.to_string(), first);
    }
}

// go: internal/translator/openai_filter_determinism_test.go::TestTranslateClaudeToOpenAIToolChoiceIsDeterministic
#[test]
fn test_translate_claude_to_openai_tool_choice_is_deterministic() {
    let body = json!({"model":"claude-x","max_tokens":100,"tool_choice":{"type":"tool","name":"f"},"messages":[{"role":"user","content":"hi"}]});
    let first = translate_claude_to_openai_request(&body).to_string();
    for _ in 0..200 {
        assert_eq!(translate_claude_to_openai_request(&body).to_string(), first);
    }
}

// go: internal/translator/openai_filter_determinism_test.go::TestFilterToOpenAIFormatJSONNormalizesToolsWithoutMessages
#[test]
fn test_filter_to_openai_format_json_normalizes_tools_without_messages() {
    let mut tools = json!({"tools":[]});
    filter_openai_format(&mut tools, FilterOptions::default()).unwrap();
    assert!(tools.get("tools").is_none());
    let mut choice = json!({"tool_choice":{"type":"any"}});
    filter_openai_format(&mut choice, FilterOptions::default()).unwrap();
    assert_eq!(choice["tool_choice"], "required");
}

// go: internal/translator/openai_filter_determinism_test.go::TestFilterToOpenAIFormatJSONReportsAnEmptyMessageList
#[test]
fn test_filter_to_openai_format_json_reports_an_empty_message_list() {
    let mut body = json!({"messages":[{"role":"user","content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":""}]}]});
    assert_eq!(
        filter_openai_format(&mut body, FilterOptions::default()),
        Err(FilterError::NoMessages)
    );
    let mut no_messages = json!({"model":"m"});
    assert!(filter_openai_format(&mut no_messages, FilterOptions::default()).is_ok());
}

// go: internal/translator/openai_filter_determinism_test.go::TestTranslateOpenAIToGeminiDeterministic
#[test]
fn test_translate_openai_to_gemini_deterministic() {
    let body = json!({"model":"gemini-2.5-flash","reasoning_effort":"high","max_tokens":1024,"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"yo"}]});
    let stores = NoStores;
    let caps = DeterministicCaps;
    let thinking = DeterministicNoPlan;
    let context = GeminiContext {
        stores: &stores,
        caps: &caps,
        thinking: &thinking,
        session_id: "",
        api_key_id: "",
    };
    let first = translate_openai_to_gemini(&body, &context)
        .unwrap()
        .to_string();
    for _ in 0..100 {
        assert_eq!(
            translate_openai_to_gemini(&body, &context)
                .unwrap()
                .to_string(),
            first
        );
    }
}

// go: internal/translator/openai_filter_determinism_test.go::TestFilterToOpenAIFormatJSONLeavesAnUnchangedBodyByteIdentical
#[test]
fn test_filter_to_openai_format_json_leaves_an_unchanged_body_byte_identical() {
    let raw = br#"{"model":"gpt-5","messages":[{"role":"user","content":"hello"}],"stream":true}"#;
    let mut parsed: Value = serde_json::from_slice(raw).unwrap();
    assert!(!filter_openai_format(&mut parsed, FilterOptions::default()).unwrap());
    assert_eq!(parsed, serde_json::from_slice::<Value>(raw).unwrap());
}

// go: internal/translator/openai_filter_determinism_test.go::TestFilterToOpenAIFormatJSONFastPathMatchesTheFilter
#[test]
fn test_filter_to_openai_format_json_fast_path_matches_the_filter() {
    let corpus = [
        json!({"model":"gpt-5","messages":[{"role":"user","content":"hello"}]}),
        json!({"model":"gpt-5","messages":[{"role":"user","content":""}]}),
        json!({"model":"gpt-5","messages":[{"role":"user","content":"   "}]}),
        json!({"model":"gpt-5","messages":[{"role":"developer","content":"x"}]}),
        json!({"model":"gpt-5","messages":[{"role":"user","content":[{"type":"text","text":"a"}]}]}),
        json!({"model":"gpt-5","messages":[{"role":"user","content":[]}]}),
        json!({"model":"gpt-5","messages":[{"role":"user","content":"hi"}],"tools":[]}),
        json!({"model":"gpt-5","messages":[{"role":"user","content":"hi"}],"tool_choice":{"type":"any"}}),
        json!({"model":"gpt-5","messages":[{"role":"user","content":[{"type":"thinking","thinking":"x"},{"type":"text","text":"a"}]}]}),
        json!({"model":"gpt-5","messages":[{"role":"user","content":[{"type":"text","text":"a","signature":"s"}]}]}),
    ];
    for source in corpus {
        let mut expected = source.clone();
        let filter_result = filter_openai_format(&mut expected, FilterOptions::default());
        let mut actual = source;
        let actual_result = filter_openai_format(&mut actual, FilterOptions::default());
        assert_eq!(actual, expected);
        assert_eq!(actual_result.is_err(), filter_result.is_err());
    }
}

// go: internal/translator/openai_filter_determinism_test.go::TestFilterToOpenAIFormatJSONKeepsCacheControlForTheQuirkProvider
#[test]
fn test_filter_to_openai_format_json_keeps_cache_control_for_the_quirk_provider() {
    let mut body = json!({"messages":[{"role":"user","content":[{"type":"text","text":"a","cache_control":{"type":"ephemeral"}}]}]});
    filter_openai_format(
        &mut body,
        FilterOptions {
            preserve_cache_control: true,
            ..FilterOptions::default()
        },
    )
    .unwrap();
    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
}

#[test]
fn test_responses_to_chat_request_is_deterministic() {
    let body = json!({"model":"gpt-4o","input":[{"type":"message","role":"user","content":"hello"}],"tools":[{"type":"function","name":"read","description":"read a file","parameters":{"type":"object"}}],"temperature":0.5});
    let body_bytes = body.to_string();
    let first = responses_to_chat_request(body_bytes.as_bytes())
        .unwrap()
        .body;
    for _ in 0..50 {
        assert_eq!(
            responses_to_chat_request(body_bytes.as_bytes())
                .unwrap()
                .body,
            first
        );
    }
}

// go: internal/translator/openai_filter_determinism_test.go::TestSanitizeOpenAIToolsIsDeterministic
#[test]
fn test_sanitize_openai_tools_is_deterministic() {
    let body = json!({"model":"gemini-2.5-flash","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"edit","parameters":{"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"additionalProperties":false}}}]});
    let first = sanitize_openai_tools(body.to_string().as_bytes()).unwrap();
    for _ in 0..50 {
        assert_eq!(
            sanitize_openai_tools(body.to_string().as_bytes()).unwrap(),
            first
        );
    }
}
