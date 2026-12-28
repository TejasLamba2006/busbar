//! 1:1 ports of `deepseek_web_dsml_test.go`: the native DSML tool-call dialect.

use super::deepseek_web_test::*;
use super::dsml::{self, Scrubber};
use super::tools::{self, ToolRequest, ToolSpec};
use serde_json::{Value, json};

/// A DSML tool call copied out of a real answer, byte for byte, newlines and all. The live form
/// closes with a slash (`</｜｜DSML｜｜ invoke>`); a parser keyed on an invented spelling matched
/// nothing at all.
const LIVE_DSML_ANSWER: &str = "<｜｜DSML｜｜ calls>\n\
<｜｜DSML｜｜ invoke name=\"read\">\n\
<｜｜DSML｜｜ parameter name=\"path\" string=\"true\">https://wttr.in/Jakarta?format=j1</｜｜DSML｜｜ parameter>\n\
<｜｜DSML｜｜ parameter name=\"i\" string=\"true\">Fetching Jakarta weather</｜｜DSML｜｜ parameter>\n\
</｜｜DSML｜｜ invoke>\n\
<｜｜DSML｜｜ invoke name=\"read\">\n\
<｜｜DSML｜｜ parameter name=\"path\" string=\"true\">https://wttr.in/Tokyo?format=j1</｜｜DSML｜｜ parameter>\n\
<｜｜DSML｜｜ parameter name=\"i\" string=\"true\">Fetching Tokyo weather</｜｜DSML｜｜ parameter>\n\
</｜｜DSML｜｜ invoke>\n\
</｜｜DSML｜｜ calls>";

const TWO_CITY_ANSWER: &str = "<｜｜DSML｜｜ calls>\n\
<｜｜DSML｜｜ invoke name=\"read\">\n\
<｜｜DSML｜｜ parameter name=\"path\" string=\"true\">https://wttr.in/Jakarta?format=j1</｜｜DSML｜｜ parameter>\n\
</｜｜DSML｜｜ invoke>\n\
<｜｜DSML｜｜ invoke name=\"read\">\n\
<｜｜DSML｜｜ parameter name=\"path\" string=\"true\">https://wttr.in/Tokyo?format=j1</｜｜DSML｜｜ parameter>\n\
</｜｜DSML｜｜ invoke>\n\
</｜｜DSML｜｜ calls>";

const TWO_OBJECT_ANSWER: &str = "Let me check both cities.\n\n\
{\"name\": \"read\", \"arguments\": {\"path\": \"https://wttr.in/Jakarta?format=j1\"}}\n\
{\"name\": \"read\", \"arguments\": {\"path\": \"https://wttr.in/Tokyo?format=j1\"}}";

const LEAKED_CRONJOB_BLOCK: &str = "<｜｜DSML｜｜ parameter>\n\
<｜｜DSML｜｜ invoke>\n\
<｜｜DSML｜｜ parameter name=\"command\" string=\"true\">cd /tmp/rev-651 && sed -n 1060,1130p internal/handlers/chat/fallback.go</｜｜DSML｜｜ parameter>\n\
</｜｜DSML｜｜ invoke>\n\
</｜｜DSML｜｜ calls>";

const LEAKED_CRONJOB_MIXED_CLOSERS: &str = "<｜｜DSML｜｜ calls>\n\
<｜‖DSML‖｜ invoke name=\"terminal\">\n\
<｜｜DSML｜｜ parameter name=\"command\" string=\"true\">cd /tmp/rev-663 && sed -n 600,700p internal/handlers/chat/models_list.go</｜｜DSML｜｜ parameter>\n\
</｜｜DSML｜｜ invoke>\n\
<｜｜DSML｜｜ parameter name=\"command\" string=\"true\">cd /tmp/rev-663 && sed -n 730,790p internal/handlers/chat/models_list.go</｜｜DSML｜｜ parameter>\n\
</｜｜DSML｜｜ invoke>\n\
</｜｜DSML｜｜ calls>";

fn read_tool() -> ToolSpec {
    ToolSpec {
        name: "read".into(),
        description: "read a file or url".into(),
        parameters: None,
    }
}

/// The real extraction path, returning the first call, for the tests that assert on a single one.
fn extract_one(text: &str, specs: &[ToolSpec]) -> Option<ToolRequest> {
    tools::extract_tool_calls(text, specs, "")
        .into_iter()
        .next()
}

fn surrounding(answer: &str, calls: &[ToolRequest]) -> String {
    let raws: Vec<&str> = calls.iter().map(|call| call.raw.as_str()).collect();
    tools::surrounding_text(answer, &raws)
}

fn args_of(call: &ToolRequest) -> Value {
    serde_json::from_str(&call.arguments).unwrap_or_else(|error| {
        panic!(
            "arguments are not a JSON object: {error}\n{}",
            call.arguments
        )
    })
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekExtractsDSMLToolCall
#[test]
fn go_deepseek_extracts_dsml_tool_call() {
    let call =
        extract_one(LIVE_DSML_ANSWER, &[read_tool()]).expect("a DSML call was not recognised");
    assert_eq!(call.name, "read");
    let args = args_of(&call);
    assert_eq!(args["path"], json!("https://wttr.in/Jakarta?format=j1"));
    assert_eq!(args["i"], json!("Fetching Jakarta weather"));
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekDSMLAcceptsBothCloseSpellings
#[test]
fn go_deepseek_dsml_accepts_both_close_spellings() {
    for (name, close) in [
        ("with slash", "</｜｜DSML｜｜ invoke>"),
        ("without slash", "<｜｜DSML｜｜ invoke>"),
    ] {
        let answer = format!(
            "<｜｜DSML｜｜ invoke name=\"read\"><｜｜DSML｜｜ parameter name=\"path\" string=\"true\">/tmp/x</｜｜DSML｜｜ parameter>{close}"
        );
        let call = extract_one(&answer, &[read_tool()])
            .unwrap_or_else(|| panic!("{name}: close tag {close:?} was not recognised"));
        assert!(
            call.arguments.contains("/tmp/x"),
            "{name}: arguments = {}",
            call.arguments
        );
    }
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekDSMLAcceptsASCIIPipe
#[test]
fn go_deepseek_dsml_accepts_ascii_pipe() {
    let answer = "<||DSML|| invoke name=\"read\">\
<||DSML|| parameter name=\"path\" string=\"true\">/tmp/x</||DSML|| parameter>\
</||DSML|| invoke>";
    let call = extract_one(answer, &[read_tool()]).expect("an ASCII-pipe block was not recognised");
    assert!(
        call.arguments.contains("/tmp/x"),
        "arguments = {}",
        call.arguments
    );
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekDSMLKeepsParameterTextVerbatim
#[test]
fn go_deepseek_dsml_keeps_parameter_text_verbatim() {
    let answer = "<｜｜DSML｜｜ invoke name=\"read\">\
<｜｜DSML｜｜ parameter name=\"path\" string=\"true\">a \"quoted\" value</｜｜DSML｜｜ parameter>\
</｜｜DSML｜｜ invoke>";
    let call =
        extract_one(answer, &[read_tool()]).expect("a single un-wrapped invoke was not recognised");
    assert_eq!(
        args_of(&call)["path"],
        json!("a \"quoted\" value"),
        "want the quotes preserved"
    );
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekDSMLUndeclaredToolIsRejected
#[test]
fn go_deepseek_dsml_undeclared_tool_is_rejected() {
    let answer = "<｜｜DSML｜｜ invoke name=\"delete_everything\">\
<｜｜DSML｜｜ parameter name=\"path\" string=\"true\">/</｜｜DSML｜｜ parameter>\
</｜｜DSML｜｜ invoke>";
    assert!(
        extract_one(answer, &[read_tool()]).is_none(),
        "a tool the client never declared must not be returned as a call"
    );
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekStripsUnparsedDSML
#[test]
fn go_deepseek_strips_unparsed_dsml() {
    let got = dsml::strip_dsml(&format!("I'll check that.\n{LIVE_DSML_ANSWER}"));
    assert!(
        !got.contains("DSML"),
        "DSML survived into user-visible content:\n{got}"
    );
    assert_eq!(got, "I'll check that.", "prose around the block was lost");
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekStripDSMLLeavesPlainText
#[test]
fn go_deepseek_strip_dsml_leaves_plain_text() {
    let answer = "Halo! Ada yang bisa dibantu?";
    assert_eq!(dsml::strip_dsml(answer), answer);
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekDSMLAttributeMatchesWholeName
#[test]
fn go_deepseek_dsml_attribute_matches_whole_name() {
    assert_eq!(
        dsml::dsml_attribute(r#" toolname="wrong" name="right""#, "name"),
        "right"
    );
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekDSMLTruncatedBlockIsSafe
#[test]
fn go_deepseek_dsml_truncated_block_is_safe() {
    let truncated = "<｜｜DSML｜｜ calls>\n<｜｜DSML｜｜ invoke name=\"read\">\n<｜｜DSML｜｜ parameter name=\"path\" string=\"true\">half";
    assert!(
        extract_one(truncated, &[read_tool()]).is_none(),
        "a truncated block must not be parsed as a call"
    );
    assert_eq!(
        dsml::strip_dsml(truncated),
        "",
        "a truncated block left content behind"
    );
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekJSONPathUnaffectedByDSML
#[test]
fn go_deepseek_json_path_unaffected_by_dsml() {
    let call = extract_one(
        r#"{"name":"read","arguments":{"path":"/tmp/x"}}"#,
        &[read_tool()],
    )
    .expect("the JSON path stopped working");
    assert!(
        call.arguments.contains("/tmp/x"),
        "arguments = {}",
        call.arguments
    );
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekDSMLReadsEveryInvoke
#[test]
fn go_deepseek_dsml_reads_every_invoke() {
    let invokes = dsml::dsml_invokes(LIVE_DSML_ANSWER);
    assert_eq!(invokes.len(), 2, "found {} invokes, want 2", invokes.len());
    assert!(
        invokes[0].contains("Jakarta"),
        "first invoke is not the Jakarta one:\n{}",
        invokes[0]
    );
    assert!(
        invokes[1].contains("Tokyo"),
        "second invoke is not the Tokyo one:\n{}",
        invokes[1]
    );
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekDSMLPreambleHasNoWrapper
#[test]
fn go_deepseek_dsml_preamble_has_no_wrapper() {
    let calls = tools::extract_tool_calls(TWO_CITY_ANSWER, &[read_tool()], "");
    assert_eq!(calls.len(), 2, "extracted {} calls, want 2", calls.len());
    let preamble = surrounding(TWO_CITY_ANSWER, &calls);
    assert!(
        !preamble.contains("DSML"),
        "the calls wrapper leaked as content: {preamble:?}"
    );
    assert_eq!(preamble, "", "the model wrote no prose around its calls");
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekDSMLReadsEveryInvokeInOneAnswer
#[test]
fn go_deepseek_dsml_reads_every_invoke_in_one_answer() {
    let calls = tools::extract_tool_calls(TWO_CITY_ANSWER, &[read_tool()], "");
    assert_eq!(calls.len(), 2, "extracted {} calls, want 2", calls.len());
    for (call, want) in calls.iter().zip(["Jakarta", "Tokyo"]) {
        assert!(
            call.arguments.contains(want),
            "arguments = {}, want {want}",
            call.arguments
        );
    }
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekDSMLRepeatedInvokeRunsOnce
#[test]
fn go_deepseek_dsml_repeated_invoke_runs_once() {
    let answer = format!("{TWO_CITY_ANSWER}\n{TWO_CITY_ANSWER}");
    let calls = tools::extract_tool_calls(&answer, &[read_tool()], "");
    assert_eq!(
        calls.len(),
        2,
        "extracted {} calls, want 2 after de-duplication",
        calls.len()
    );
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekDSMLStillKeepsProseAroundTheBlock
#[test]
fn go_deepseek_dsml_still_keeps_prose_around_the_block() {
    let answer = format!("Let me look at both cities.\n{TWO_CITY_ANSWER}\nThen I will summarise.");
    let calls = tools::extract_tool_calls(&answer, &[read_tool()], "");
    let preamble = surrounding(&answer, &calls);
    assert!(!preamble.contains("DSML"), "markup leaked: {preamble:?}");
    assert!(
        preamble.contains("Let me look at both cities.")
            && preamble.contains("Then I will summarise."),
        "prose around the block was lost: {preamble:?}"
    );
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekJSONReadsEveryObjectInOneAnswer
#[test]
fn go_deepseek_json_reads_every_object_in_one_answer() {
    let calls = tools::extract_tool_calls(TWO_OBJECT_ANSWER, &[read_tool()], "");
    assert_eq!(calls.len(), 2, "extracted {} calls, want 2", calls.len());
    for (call, want) in calls.iter().zip(["Jakarta", "Tokyo"]) {
        assert!(
            call.arguments.contains(want),
            "arguments = {}, want {want}",
            call.arguments
        );
    }
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekJSONSecondObjectDoesNotLeak
#[test]
fn go_deepseek_json_second_object_does_not_leak() {
    let calls = tools::extract_tool_calls(TWO_OBJECT_ANSWER, &[read_tool()], "");
    let preamble = surrounding(TWO_OBJECT_ANSWER, &calls);
    assert!(
        !preamble.contains(r#""arguments""#),
        "a call object leaked as content: {preamble:?}"
    );
    assert!(
        preamble.contains("Let me check both cities."),
        "the model's prose was lost: {preamble:?}"
    );
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekNestedObjectIsNotACall
#[test]
fn go_deepseek_nested_object_is_not_a_call() {
    let answer = r#"{"name": "write", "arguments": {"path": "a.txt", "content": "{\"a\": 1}"}}"#;
    let calls = tools::extract_tool_calls(answer, &[tool_spec("write", None)], "");
    assert_eq!(calls.len(), 1, "a nested object is part of its parent");
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekStripDSMLRemovesRaggedBlocks
#[test]
fn go_deepseek_strip_dsml_removes_ragged_blocks() {
    for (name, text) in [
        ("missing calls opener", LEAKED_CRONJOB_BLOCK),
        ("unbalanced closers", LEAKED_CRONJOB_MIXED_CLOSERS),
    ] {
        let answer = format!("Saya cek dulu.\n{text}\nIni hasilnya.");
        let got = dsml::strip_dsml(&answer);
        assert!(!got.contains("DSML"), "{name}: markup survived:\n{got}");
        assert!(
            got.contains("Saya cek dulu.") && got.contains("Ini hasilnya."),
            "{name}: prose around the block was lost:\n{got:?}"
        );
    }
}

/// Feeds `parts` through the scrubber the way the streaming executor does: buffer, scrub, keep
/// what the scrubber did not consume.
fn scrub_parts<'a>(parts: impl IntoIterator<Item = &'a str>) -> (String, String) {
    let mut scrubber = Scrubber::default();
    let (mut out, mut buf) = (String::new(), String::new());
    for part in parts {
        buf.push_str(part);
        let (clean, consumed) = scrubber.scrub(&buf);
        out.push_str(&clean);
        buf.drain(..consumed);
    }
    (out, buf)
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekScrubberDropsBlockAcrossFrames
#[test]
fn go_deepseek_scrubber_drops_block_across_frames() {
    let answer = format!("Baik, saya cek dulu.\n{LEAKED_CRONJOB_BLOCK}\nIni hasilnya.");
    // Go cuts at fixed byte offsets; a cut may not split a character here, so it moves left.
    let cut = |mut at: usize| {
        while !answer.is_char_boundary(at) {
            at -= 1;
        }
        at
    };
    let (a, b, c) = (cut(20), cut(40), cut(80));
    let (out, left) = scrub_parts([&answer[..a], &answer[a..b], &answer[b..c], &answer[c..]]);
    assert_eq!(left, "", "{} bytes were never consumed", left.len());
    assert!(!out.contains("DSML"), "markup survived:\n{out}");
    assert!(
        out.contains("Baik, saya cek dulu.") && out.contains("Ini hasilnya."),
        "prose around the block was lost:\n{out:?}"
    );
}

// go: internal/proxy/executor/deepseek_web_dsml_test.go::TestDeepSeekScrubberHoldsPartialTagFrames
#[test]
fn go_deepseek_scrubber_holds_partial_tag_frames() {
    let answer = format!("Awal\n{LEAKED_CRONJOB_BLOCK}\nAkhir");
    let runes: Vec<String> = answer.chars().map(String::from).collect();
    let (out, left) = scrub_parts(runes.iter().map(String::as_str));
    assert_eq!(left, "", "{} bytes were never consumed", left.len());
    assert_eq!(out, "Awal\n\nAkhir");
}
