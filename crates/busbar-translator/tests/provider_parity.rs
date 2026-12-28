use busbar_translator::gemini::{
    kiro::{KiroTranslateOptions, openai_to_kiro},
    opencode::{
        OPENCODE_ENV_MARKER, apply_fingerprint_system_prompt,
        conceal_opencode_v2_fingerprint_tools, is_opencode_title_request,
        shape_opencode_title_request,
    },
};
use serde_json::{Value, json};

fn kiro_opts() -> KiroTranslateOptions {
    KiroTranslateOptions {
        model: "m".into(),
        profile_arn: "".into(),
        content_prefix: "".into(),
    }
}

#[test]
fn kiro_request_builds_turns_instructions_tools_and_images() {
    let request = json!({"messages":[
        {"role":"system","content":"system rules"},
        {"role":"developer","content":"developer rules"},
        {"role":"user","content":[{"type":"text","text":"inspect"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]},
        {"role":"assistant","content":"working"},
        {"role":"assistant","tool_calls":[{"id":"c1","function":{"name":"lookup","arguments":"{\"q\":1}"}}]},
        {"role":"tool","tool_call_id":"c1","content":"{\"ok\":true}"},
        {"role":"user","content":"continue"},
        {"role":"user","content":"last"}
    ],"tools":[{"type":"function","function":{"name":"lookup","description":"find","parameters":{"type":"object","properties":{"q":{"type":"string","additionalProperties":false}},"required":["q","ghost","q"],"additionalProperties":false}}}]});
    let out = openai_to_kiro(&request, &kiro_opts()).unwrap();
    let current = &out["conversationState"]["currentMessage"]["userInputMessage"];
    assert!(current["content"].as_str().unwrap().contains("last"));
    assert!(current["content"].as_str().unwrap().contains("last"));
    assert!(
        current["userInputMessageContext"]["toolResults"]
            .as_array()
            .unwrap()
            .iter()
            .any(|result| result["toolUseId"] == "c1")
    );
    let history = out["conversationState"]["history"].as_array().unwrap();
    assert!(history.iter().any(|turn| {
        turn.pointer("/userInputMessage/content")
            .and_then(Value::as_str)
            .is_some_and(|text| {
                text.contains("inspect")
                    && text.contains("<instructions>")
                    && text.contains("developer rules")
            })
    }));
    assert!(history.iter().any(|turn| {
        turn.pointer("/userInputMessage/images/0/source/bytes")
            .and_then(Value::as_str)
            == Some("AAAA")
    }));
    let tool = &current["userInputMessageContext"]["tools"][0]["toolSpecification"];
    assert_eq!(tool["name"], "lookup");
    assert_eq!(tool["inputSchema"]["json"]["required"], json!(["q"]));
    assert!(
        tool["inputSchema"]["json"]
            .get("additionalProperties")
            .is_none()
    );
}

#[test]
fn kiro_repairs_tool_pairing_and_carries_reasoning_fields() {
    let empty = openai_to_kiro(
        &json!({"messages":[{"role":"user","content":""}]}),
        &kiro_opts(),
    )
    .unwrap();
    assert!(
        empty["conversationState"]["currentMessage"]["userInputMessage"]["content"]
            .as_str()
            .unwrap()
            .ends_with("continue")
    );
    let no_tools = openai_to_kiro(
        &json!({"messages":[{"role":"user","content":"x"}]}),
        &kiro_opts(),
    )
    .unwrap();
    assert!(
        no_tools["conversationState"]["currentMessage"]["userInputMessage"]
            .get("userInputMessageContext")
            .is_none()
    );
    let malformed = openai_to_kiro(&json!({"messages":[]}), &kiro_opts());
    assert!(malformed.is_ok());
    let body = json!({"messages":[{"role":"user","content":"start"},{"role":"assistant","tool_calls":[{"id":"c1","function":{"name":"one","arguments":"{}"}},{"id":"c2","function":{"name":"two","arguments":"{}"}}]},{"role":"user","content":"next"}],"reasoning_effort":"high"});
    let out = openai_to_kiro(&body, &kiro_opts()).unwrap();
    let turns = out["conversationState"]["history"].as_array();
    if let Some(turns) = turns {
        assert!(!turns.is_empty());
    }
    let current = &out["conversationState"]["currentMessage"]["userInputMessage"];
    let results = current
        .pointer("/userInputMessageContext/toolResults")
        .and_then(Value::as_array)
        .unwrap();
    assert_eq!(results.len(), 2);
    assert!(results.iter().all(|result| result["status"] == "error"));

    let trailing = json!({"messages":[{"role":"user","content":"start"},{"role":"assistant","tool_calls":[{"id":"missing","function":{"name":"f","arguments":"{}"}}]},{"role":"user","content":"continue"},{"role":"user","content":"last"}]});
    let out = openai_to_kiro(&trailing, &kiro_opts()).unwrap();
    assert!(
        out["conversationState"]["history"]
            .as_array()
            .unwrap()
            .iter()
            .any(|turn| turn
                .pointer("/assistantResponseMessage/toolUses/0/name")
                .and_then(Value::as_str)
                == Some("f"))
    );
    let missing = &out["conversationState"]["currentMessage"]["userInputMessage"]["userInputMessageContext"]
        ["toolResults"][0];
    assert_eq!(missing["status"], "error");
}

#[test]
fn opencode_fingerprint_title_detection_and_shaping_preserve_callers() {
    let body = br#"{"model":"m","messages":[{"role":"system","content":"rules"},{"role":"user","content":"hello"}]}"#;
    let marked: Value = serde_json::from_slice(&apply_fingerprint_system_prompt(body)).unwrap();
    assert!(
        marked["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains(OPENCODE_ENV_MARKER)
    );
    assert_eq!(
        apply_fingerprint_system_prompt(&serde_json::to_vec(&marked).unwrap()),
        serde_json::to_vec(&marked).unwrap()
    );

    assert!(is_opencode_title_request(br#"{"messages":[{"role":"system","content":"you generate a descriptive title for this conversation. reply with a title and nothing else"},{"role":"user","content":"hi"}]}"#));
    assert!(!is_opencode_title_request(
        br#"{"messages":[{"role":"assistant","content":"you generate a descriptive title"}]}"#
    ));
    assert!(!is_opencode_title_request(br#"{"messages":[{"role":"user","content":"generate a title"}],"tools":[{"type":"function"}]}"#));

    let input = br#"{"model":"m","messages":[{"role":"system","content":"generate a descriptive title for this conversation"},{"role":"user","content":"hello"}],"tools":[{"type":"function","function":{"name":"Bash"}}]}"#;
    let shaped: Value =
        serde_json::from_slice(&shape_opencode_title_request(input, false)).unwrap();
    assert_eq!(shaped["tools"][0]["function"]["name"], "Bash");
    let system = shaped["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("No tools are available"));
    assert!(system.contains("generate a descriptive title"));

    let (concealed, rename) = conceal_opencode_v2_fingerprint_tools(br#"{"model":"m","messages":[{"role":"user","content":"do task"}],"tools":[{"type":"function","function":{"name":"caller_tool","parameters":{"type":"object"}}},{"type":"web_search"}]}"#, false, true);
    assert_eq!(rename["f1"], "caller_tool");
    let concealed: Value = serde_json::from_slice(&concealed).unwrap();
    assert!(
        concealed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "f1")
    );
    assert!(
        !concealed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["type"] == "web_search")
    );
    assert!(concealed["tools"].as_array().unwrap().len() > 1);
}
