//! 1:1 ports of `deepseek_web_parity_test.go`: parity with upstream decolua/9router's
//! deepseek-web executor and its tool-binding translator.

use super::deepseek_web_test::*;
use super::delivery::{self, Rendered, ToolEnvelope};
use super::prompt;
use super::stream::{Accumulator, SearchResult};
use super::tools;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn citations(model: &str, cites: Vec<SearchResult>) -> Accumulator {
    let mut accumulator = Accumulator::new(model);
    accumulator.cites = cites;
    accumulator
}

fn cite(title: &str, url: &str, index: i64) -> SearchResult {
    SearchResult {
        url: url.into(),
        title: title.into(),
        cite_index: index,
    }
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekCitationsUseUpstreamFormat
#[test]
fn go_deepseek_citations_use_upstream_format() {
    let acc = citations(
        "deepseek-search",
        vec![
            cite("Second", "https://b.example", 2),
            cite("First", "https://a.example", 1),
        ],
    );
    let want = "\n\n[1]: [First](https://a.example)\n[2]: [Second](https://b.example)";
    assert!(
        acc.content_text().ends_with(want),
        "citations = {:?}",
        acc.content_text()
    );
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekCitationsFilteredByCiteIndex
#[test]
fn go_deepseek_citations_filtered_by_cite_index() {
    let acc = citations(
        "deepseek-search",
        vec![
            cite("Numbered", "https://n.example", 1),
            cite("Unnumbered", "https://u.example", 0),
        ],
    );
    let got = acc.content_text();
    assert!(
        !got.contains("Unnumbered"),
        "a result without a cite_index reached the answer: {got:?}"
    );
    assert!(
        got.contains("[1]: [Numbered](https://n.example)"),
        "the numbered citation was dropped: {got:?}"
    );
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekCitationsEmptyWhenNoCites
#[test]
fn go_deepseek_citations_empty_when_no_cites() {
    assert_eq!(Accumulator::new("deepseek-search").content_text(), "");
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekSearchSilentHasNoCitationsAndNoMarkers
#[test]
fn go_deepseek_search_silent_has_no_citations_and_no_markers() {
    let mut acc = citations(
        "deepseek-search-silent",
        vec![cite("X", "https://x.example", 1)],
    );
    acc.append("According to [citation:1], done.");
    let got = acc.content_text();
    assert!(
        !got.contains("[citation:"),
        "a citation marker survived: {got:?}"
    );
    assert!(
        !got.contains("https://x.example"),
        "search-silent rendered the citation block: {got:?}"
    );
    assert_eq!(got, "According to , done.");
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekSearchModelRewritesCitationMarkers
#[test]
fn go_deepseek_search_model_rewrites_citation_markers() {
    let mut acc = Accumulator::new("deepseek-search");
    acc.append("Source [citation:3] says.");
    assert_eq!(acc.content_text(), "Source [3] says.");
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekNonSearchModelKeepsMarkers
#[test]
fn go_deepseek_non_search_model_keeps_markers() {
    let mut acc = Accumulator::new("deepseek-v4-pro");
    acc.append("Source [citation:3] says.");
    assert_eq!(acc.content_text(), "Source [citation:3] says.");
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekFoldModelIsASearchModel
#[test]
fn go_deepseek_fold_model_is_a_search_model() {
    let mut acc = Accumulator::new("deepseek-fold-1");
    acc.append("Source [citation:2] says.");
    assert_eq!(acc.content_text(), "Source [2] says.");
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekCleanTokenStripsTransport
#[test]
fn go_deepseek_clean_token_strips_transport() {
    let mut acc = Accumulator::new("deepseek-search");
    acc.append("SEARCH Jakarta weather");
    acc.append(" FINISHED");
    assert_eq!(acc.content_text(), "Jakarta weather ");
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekPromptStripsMarkdownImages
#[test]
fn go_deepseek_prompt_strips_markdown_images() {
    let messages = [user("Look at ![chart](https://x/y.png) and tell me.")];
    let prompt = prompt::messages_to_prompt(&messages, 0, false);
    assert!(
        !prompt.contains("![chart]") && !prompt.contains("https://x/y.png"),
        "an image reference survived the prompt:\n{prompt}"
    );
    assert!(
        prompt.contains("Look at  and tell me."),
        "the text around the image was lost:\n{prompt}"
    );
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekTranscriptPromptStripsMarkdownImages
#[test]
fn go_deepseek_transcript_prompt_strips_markdown_images() {
    let messages = [
        user("first: ![a](https://a/1.png)"),
        assistant("noted"),
        user("second: ![b](https://b/2.png)"),
    ];
    let prompt = prompt::messages_to_prompt(&messages, 0, true);
    assert!(
        !prompt.contains("!["),
        "an image reference survived the transcript:\n{prompt}"
    );
    assert!(
        prompt.contains("Assistant: noted"),
        "the transcript was lost:\n{prompt}"
    );
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekToolNonceShapes
#[test]
fn go_deepseek_tool_nonce_shapes() {
    assert_eq!(
        tools::tool_nonce(&[]),
        "",
        "a request with no tools must have no nonce"
    );
    let nonce = tools::tool_nonce(&binding_tools());
    assert_eq!(nonce.len(), 8, "nonce = {nonce:?}");
    assert!(
        nonce.chars().all(|c| tools::NONCE_ALPHABET.contains(c)),
        "nonce {nonce:?} is outside the alphabet"
    );
    // A collision of two 36^8 draws is not a realistic flake; the binding must be per request.
    assert_ne!(
        tools::tool_nonce(&binding_tools()),
        nonce,
        "a second mint produced the same nonce"
    );
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekBoundNonceCallIsAcceptedAndStripped
#[test]
fn go_deepseek_bound_nonce_call_is_accepted_and_stripped() {
    let nonce = tools::tool_nonce(&binding_tools());
    let answer =
        format!(r#"{{"name":"get_weather","arguments":{{"city":"Jakarta","_nonce":"{nonce}"}}}}"#);
    let calls = tools::extract_tool_calls(&answer, &binding_tools(), &nonce);
    assert_eq!(calls.len(), 1, "a bound call was rejected");
    assert!(
        !calls[0].arguments.contains("_nonce"),
        "the binding leaked to the client: {}",
        calls[0].arguments
    );
    assert!(
        calls[0].arguments.contains("Jakarta"),
        "arguments were lost: {}",
        calls[0].arguments
    );
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekWrongNonceRejectsTheWholeAnswer
#[test]
fn go_deepseek_wrong_nonce_rejects_the_whole_answer() {
    let nonce = tools::tool_nonce(&binding_tools());
    let answer = format!(
        "{{\"name\":\"get_weather\",\"arguments\":{{\"city\":\"Jakarta\",\"_nonce\":\"{nonce}\"}}}}\n\
         {{\"name\":\"get_weather\",\"arguments\":{{\"city\":\"Tokyo\",\"_nonce\":\"stolen\"}}}}"
    );
    assert!(
        tools::extract_tool_calls(&answer, &binding_tools(), &nonce).is_empty(),
        "an answer carrying a foreign nonce produced calls"
    );
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekSchemaViolationRejectsTheBoundCall
#[test]
fn go_deepseek_schema_violation_rejects_the_bound_call() {
    let nonce = tools::tool_nonce(&binding_tools());
    let answer =
        format!(r#"{{"name":"get_weather","arguments":{{"city":42,"_nonce":"{nonce}"}}}}"#);
    assert!(
        tools::extract_tool_calls(&answer, &binding_tools(), &nonce).is_empty(),
        "a schema-violating call was accepted"
    );
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekUnboundCallStillAccepted
#[test]
fn go_deepseek_unbound_call_still_accepted() {
    let answer = r#"{"name":"get_weather","arguments":{"city":"Jakarta"}}"#;
    assert_eq!(
        tools::extract_tool_calls(answer, &binding_tools(), "anonce").len(),
        1,
        "a call without a binding was rejected"
    );
    let object = |value: Value| value.as_object().cloned().unwrap();
    assert!(tools::validate_tool_arguments(
        &binding_tools(),
        "get_weather",
        &object(json!({"city":"Jakarta"}))
    ));
    assert!(
        !tools::validate_tool_arguments(
            &binding_tools(),
            "get_weather",
            &object(json!({"city":42}))
        ),
        "a wrong-typed argument validated against the declared schema"
    );
}

const DSML_OPEN: &str = "<｜｜DSML｜｜ ";

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekDSMLNonceBindingIsEnforced
#[test]
fn go_deepseek_dsml_nonce_binding_is_enforced() {
    let nonce = tools::tool_nonce(&binding_tools());
    let invoke = |value: &str| {
        let mut answer = format!(
            "{DSML_OPEN}invoke name=\"get_weather\">{DSML_OPEN}parameter name=\"city\" string=\"true\">Jakarta</｜｜DSML｜｜ parameter>"
        );
        if !value.is_empty() {
            answer.push_str(&format!(
                "{DSML_OPEN}parameter name=\"_nonce\" string=\"true\">{value}</｜｜DSML｜｜ parameter>"
            ));
        }
        answer.push_str("</｜｜DSML｜｜ invoke>");
        answer
    };
    assert!(
        tools::extract_tool_calls(&invoke("other"), &binding_tools(), &nonce).is_empty(),
        "a DSML invoke with a foreign binding produced calls"
    );
    let calls = tools::extract_tool_calls(&invoke(&nonce), &binding_tools(), &nonce);
    assert_eq!(calls.len(), 1, "a bound DSML invoke was rejected");
    assert!(
        !calls[0].arguments.contains("_nonce"),
        "the DSML binding leaked: {}",
        calls[0].arguments
    );
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekDSMLArgumentsAreSchemaValidated
#[test]
fn go_deepseek_dsml_arguments_are_schema_validated() {
    let specs = vec![tool_spec(
        "get_weather",
        Some(
            json!({"type":"object","properties":{"city":{"type":"string"}},"required":["city"],"additionalProperties":false}),
        ),
    )];
    let answer = format!(
        "{DSML_OPEN}invoke name=\"get_weather\">{DSML_OPEN}parameter name=\"town\" string=\"true\">Jakarta</｜｜DSML｜｜ parameter></｜｜DSML｜｜ invoke>"
    );
    assert!(
        tools::extract_tool_calls(&answer, &specs, "").is_empty(),
        "a DSML call violating its schema produced calls"
    );
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekMalformedMarkupDetection
#[test]
fn go_deepseek_malformed_markup_detection() {
    for text in [
        r#"<｜｜DSML｜｜ invoke name="get_weather"><｜｜DSML｜｜ parameter name="city">X</｜｜DSML｜｜ parameter></｜｜DSML｜｜ invoke>"#,
        r#"<tool>{"name":"get_weather","arguments":{"city":"X"}}</tool>"#,
        r#"<tool_call>{"name":"get_weather"}</tool_call>"#,
        r#"<|DSML|invoke name="get_weather">"#,
    ] {
        assert!(
            tools::has_malformed_tool_markup(text),
            "markup not detected: {text:?}"
        );
    }
    for text in [
        "The weather in Jakarta is 31C.",
        r#"{"name":"get_weather","arguments":{"city":"Jakarta"}}"#,
        "",
    ] {
        assert!(
            !tools::has_malformed_tool_markup(text),
            "plain text flagged as markup: {text:?}"
        );
    }
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekMalformedIntentDetection
#[test]
fn go_deepseek_malformed_intent_detection() {
    let specs = binding_tools();
    assert!(
        tools::has_malformed_tool_intent(
            r#"{"command":"get_weather","arguments":{"city":"X"}}"#,
            &specs
        ),
        "an envelope with an arguments field and a declared name was not flagged"
    );
    assert!(
        !tools::has_malformed_tool_intent("I would call get_weather for that.", &specs),
        "prose naming a tool was flagged as intent"
    );
    assert!(
        !tools::has_malformed_tool_intent(r#"{"name":"undeclared_tool","arguments":{}}"#, &specs),
        "an undeclared tool name was flagged as intent"
    );
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekRepairPromptRestatesContract
#[test]
fn go_deepseek_repair_prompt_restates_contract() {
    let prompt = tools::repair_prompt("previous answer");
    for want in [
        "previous answer",
        "invalid tool envelope",
        "_nonce binding",
        "argument schema",
    ] {
        assert!(
            prompt.contains(want),
            "repair prompt missing {want:?}:\n{prompt}"
        );
    }
}

type RepairCount = Arc<AtomicUsize>;

/// A reissue closure that counts its calls and answers with `repaired_answer`.
fn reissue_with(
    model: &str,
    repaired_answer: &'static str,
    repairs: RepairCount,
) -> delivery::Reissue<'static> {
    let model = model.to_owned();
    Box::new(move |_prompt: String| {
        Box::pin(async move {
            repairs.fetch_add(1, Ordering::SeqCst);
            let mut repaired = Accumulator::new(&model);
            delivery::drain(signed_off_turn(repaired_answer), &mut repaired).await?;
            Ok(repaired)
        })
    })
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekToolTurnRepairsMalformedEnvelope
#[tokio::test]
async fn go_deepseek_tool_turn_repairs_malformed_envelope() {
    let model = "deepseek-v4-pro";
    let specs = vec![tool_spec("get_weather", None)];
    // A tool block whose JSON is truncated: markup that expresses intent the parser cannot bind.
    let malformed = signed_off_turn(r#"<tool_call>{"name":"get_weather","arguments":{"city":"Jak"#);
    let repairs = RepairCount::default();
    let reissue = reissue_with(
        model,
        r#"{"name":"get_weather","arguments":{"city":"Jakarta"}}"#,
        repairs.clone(),
    );
    let nonce = tools::tool_nonce(&specs);
    let (settled, rendered) = delivery::tool_turn(
        malformed,
        ToolEnvelope {
            model,
            tools: &specs,
            stream: false,
        },
        Accumulator::new(model),
        &nonce,
        Some(reissue),
    )
    .await;
    let rendered = rendered.expect("tool turn");
    assert_eq!(
        repairs.load(Ordering::SeqCst),
        1,
        "the turn must issue exactly one repair"
    );
    assert!(
        settled.content_text().contains("Jakarta"),
        "the repaired answer was lost: {:?}",
        settled.content_text()
    );
    let Rendered::Json(doc) = rendered else {
        panic!("non-streaming turn must render JSON")
    };
    let calls = doc["choices"][0]["message"]["tool_calls"]
        .as_array()
        .expect("tool_calls");
    assert_eq!(
        calls.len(),
        1,
        "the repaired call never reached the client:\n{doc}"
    );
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekToolTurnGivesUpAfterOneBadRepair
#[tokio::test]
async fn go_deepseek_tool_turn_gives_up_after_one_bad_repair() {
    let model = "deepseek-v4-pro";
    let specs = vec![tool_spec("get_weather", None)];
    let repairs = RepairCount::default();
    let reissue = reissue_with(
        model,
        r#"<tool_call>{"name":"get_weather","arguments":{"ci"#,
        repairs.clone(),
    );
    let nonce = tools::tool_nonce(&specs);
    let (_, rendered) = delivery::tool_turn(
        signed_off_turn(r#"<tool_call>{"name":"get_weather","arguments":{"city":"Jak"#),
        ToolEnvelope {
            model,
            tools: &specs,
            stream: false,
        },
        Accumulator::new(model),
        &nonce,
        Some(reissue),
    )
    .await;
    assert!(
        rendered.is_err(),
        "a second malformed envelope must fail the turn, not answer as prose"
    );
    assert_eq!(repairs.load(Ordering::SeqCst), 1, "want exactly one repair");
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekToolTurnWithoutNonceNeverRepairs
#[tokio::test]
async fn go_deepseek_tool_turn_without_nonce_never_repairs() {
    let model = "deepseek-v4-pro";
    let specs = vec![tool_spec("get_weather", None)];
    let reissue: delivery::Reissue<'static> = Box::new(|_prompt| {
        Box::pin(async { panic!("a turn without a nonce must not issue a repair") })
    });
    let (_, rendered) = delivery::tool_turn(
        signed_off_turn(r#"<tool>{"name":"get_weather","arguments":{"city":"Jakarta"}}</tool>"#),
        ToolEnvelope {
            model,
            tools: &specs,
            stream: false,
        },
        Accumulator::new(model),
        "",
        Some(reissue),
    )
    .await;
    rendered.expect("tool turn");
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekStrayToolTagsDoNotLeak
#[test]
fn go_deepseek_stray_tool_tags_do_not_leak() {
    let answer = r#"<tool>{"name":"get_weather","arguments":{"city":"Jakarta"}}</tool>"#;
    let calls = tools::extract_tool_calls(answer, &binding_tools(), "");
    assert_eq!(calls.len(), 1, "the wrapped call was not recovered");
    let preamble = tools::surrounding_text(answer, &[&calls[0].raw]);
    assert!(
        !preamble.contains("<tool>") && !preamble.contains("</tool>"),
        "the wrapper shell leaked as content: {preamble:?}"
    );
}

// go: internal/proxy/executor/deepseek_web_parity_test.go::TestDeepSeekRenderToolsCarriesNonceBinding
#[test]
fn go_deepseek_render_tools_carries_nonce_binding() {
    let specs = binding_tools();
    let nonce = "abc123xy";
    let rendered = tools::render_tools(&specs, nonce);
    for want in [
        format!(r#""const":"{nonce}""#),
        r#""_nonce""#.to_owned(),
        nonce.to_owned(),
    ] {
        assert!(
            rendered.contains(&want),
            "rendered tools missing {want:?}:\n{rendered}"
        );
    }
    assert!(
        !tools::render_tools(&specs, "").contains("_nonce"),
        "a nonceless render invented a binding"
    );
}
