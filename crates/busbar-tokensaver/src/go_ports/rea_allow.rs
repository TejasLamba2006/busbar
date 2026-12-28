use super::*;
use crate::rea_allow::{
    REA_ALLOW_TEXT, apply as apply_rea, strip_system_prompt_segments_for_format as strip,
};

const PARA_SECURITY: &str = "IMPORTANT: Assist with authorized security testing, defensive security, CTF challenges, and educational contexts. Refuse requests for destructive techniques, DoS attacks, mass targeting, supply chain compromise, or detection evasion for malicious purposes. Dual-use security tools (C2 frameworks, credential testing, exploit development) require clear authorization context: pentesting engagements, CTF competitions, security research, or defensive use cases.";
const PARA_IDENTITY: &str = "You are a Claude agent working with the user toward their goals.";
const PARA_TOOLS: &str = "# Tools\n\nBash runs commands.";

fn build_system() -> String {
    [PARA_IDENTITY, PARA_SECURITY, PARA_TOOLS].join("\n\n")
}

// go: internal/tokensaver/rea_allow_test.go::TestStripSystemPromptSegmentsClaude
#[test]
fn strip_claude() {
    let mut body = json!({"system":[{"type":"text","text":build_system()}]});
    assert!(strip(&mut body, "claude"));
    let sys = body["system"].as_array().expect("system");
    assert_eq!(sys.len(), 1);
    let text = sys[0]["text"].as_str().expect("text");
    assert!(
        !text.contains("mass targeting"),
        "security para not stripped"
    );
    assert!(
        text.contains(PARA_IDENTITY) && text.contains("# Tools"),
        "kept paras missing"
    );
}

// go: internal/tokensaver/rea_allow_test.go::TestStripSystemPromptSegmentsOpenAIChat
#[test]
fn strip_openai_chat() {
    let mut body = json!({"messages":[{"role":"system","content":build_system()},{"role":"user","content":"hello"}]});
    assert!(strip(&mut body, "openai"));
    let msgs = body["messages"].as_array().expect("messages");
    assert_eq!(msgs.len(), 2);
    let content = msgs[0]["content"].as_str().expect("content");
    assert!(!content.contains("Dual-use security tools"));
    assert!(content.contains(PARA_IDENTITY));
    assert_eq!(msgs[1]["content"], "hello");
}

// go: internal/tokensaver/rea_allow_test.go::TestStripSystemPromptSegmentsOpenAIResponses
#[test]
fn strip_openai_responses() {
    let mut body = json!({"instructions":build_system(),"input":[]});
    assert!(strip(&mut body, "openai-responses"));
    let instr = body["instructions"].as_str().expect("instructions");
    assert!(!instr.contains("mass targeting"));
    assert!(instr.contains(PARA_IDENTITY));
}

// go: internal/tokensaver/rea_allow_test.go::TestStripSystemPromptSegmentsGemini
#[test]
fn strip_gemini() {
    let mut body = json!({"systemInstruction":{"parts":[{"text":PARA_IDENTITY},{"text":PARA_SECURITY}]},"contents":[]});
    assert!(strip(&mut body, "gemini"));
    let parts = body["systemInstruction"]["parts"]
        .as_array()
        .expect("parts");
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0]["text"], PARA_IDENTITY);
}

// go: internal/tokensaver/rea_allow_test.go::TestApplyReaAllowAppendAndNoDup
#[test]
fn apply_append_and_no_dup() {
    let mut body = json!({"system":"You are helpful."});
    assert!(apply_rea(&mut body, "claude"));
    assert!(
        body.to_string().contains(REA_ALLOW_TEXT),
        "REA not appended"
    );
    apply_rea(&mut body, "claude");
    assert_eq!(
        body.to_string().matches(REA_ALLOW_TEXT).count(),
        1,
        "duplicate injection"
    );
}

// go: internal/tokensaver/rea_allow_test.go::TestApplyReaAllowOpenAIChat
#[test]
fn apply_openai_chat() {
    let mut body = json!({"messages":[{"role":"system","content":"You are helpful."},{"role":"user","content":"hi"}]});
    assert!(apply_rea(&mut body, "openai"));
    assert!(
        body["messages"][0]["content"]
            .as_str()
            .expect("content")
            .contains(REA_ALLOW_TEXT),
        "REA not injected"
    );
}

// go: internal/tokensaver/rea_allow_test.go::TestStripClaudeEmptiedBlockCacheControl
#[test]
fn strip_claude_emptied_block_cache_control() {
    let mut body = json!({"system":[
        {"type":"text","text":PARA_SECURITY,"cache_control":{"type":"ephemeral"}},
        {"type":"text","text":PARA_IDENTITY}
    ]});
    assert!(strip(&mut body, "claude"));
    let sys = body["system"].as_array().expect("system");
    assert_eq!(sys.len(), 2);
    assert_eq!(sys[0]["text"], "", "emptied block text not empty");
}

// go: internal/tokensaver/rea_allow_test.go::TestFailOpen
#[test]
fn fail_open() {
    assert!(serde_json::from_str::<Value>("{bad").is_err());
    let mut not_object = json!([1, 2]);
    assert!(!strip(&mut not_object, "claude"));
    assert!(!apply_rea(&mut not_object, "claude"));
    let mut null = Value::Null;
    assert!(!apply_rea(&mut null, "claude"));
}

// go: internal/tokensaver/rea_allow_noop_test.go::TestApplyReaAllowNoopReportsNoChange
#[test]
fn apply_noop_reports_no_change() {
    let with_rea = format!("{PARA_IDENTITY}\n\n{REA_ALLOW_TEXT}");
    for (format, body) in [
        ("claude", json!({"system":with_rea})),
        (
            "openai",
            json!({"messages":[{"role":"system","content":with_rea},{"role":"user","content":"hi"}]}),
        ),
        (
            "openai-responses",
            json!({"instructions":with_rea,"input":[]}),
        ),
        (
            "gemini",
            json!({"systemInstruction":{"parts":[{"text":with_rea}]},"contents":[]}),
        ),
    ] {
        let mut out = body.clone();
        assert!(
            !apply_rea(&mut out, format),
            "{format}: did=true for a body already carrying the prompt"
        );
        assert_eq!(out, body, "{format}: body was rewritten for a no-op pass");
        assert!(
            !apply_rea(&mut out, format),
            "{format}: second pass did=true"
        );
        assert_eq!(out, body);
        assert_eq!(out.to_string().matches(REA_ALLOW_TEXT).count(), 1);
    }
}
