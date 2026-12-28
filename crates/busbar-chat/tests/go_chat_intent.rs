use std::collections::HashMap;

use async_trait::async_trait;
use busbar_chat::attempt::{AttemptRequest, ModelAttempt};
use busbar_chat::combo::intent::*;
use busbar_core::{ClientFormat, Error, Result};
use busbar_executor::{ExecBody, ExecMetrics, ExecResponse};
use serde_json::json;

fn v(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

// go: internal/handlers/chat/combo_intent_test.go::TestParseIntentLabelReadsWhatTheClassifierSaid
#[test]
fn parse_intent_label_reads_what_the_classifier_said() {
    let vocab = v(&["cheap", "standard", "strong"]);
    let cases = [
        ("a bare label", "strong", Some("strong")),
        (
            "a label in prose",
            "This is a quick question, so route it cheap.",
            Some("cheap"),
        ),
        ("a JSON answer", r#"{"label":"standard"}"#, Some("standard")),
        (
            "a word outside the vocabulary",
            r#"{"label":"warp-speed"}"#,
            None,
        ),
        ("an empty reply", "", None),
    ];
    for (name, reply, want) in cases {
        assert_eq!(
            parse_intent_label(reply.as_bytes(), &vocab).as_deref(),
            want,
            "{name}"
        );
    }
}

// go: internal/handlers/chat/combo_intent_test.go::TestNarrowMembersByIntentKeepsAnUnlabelledMember
#[test]
fn narrow_members_by_intent_keeps_an_unlabelled_member() {
    let members = v(&["a/strong", "b/cheap", "c/unlabelled"]);
    let labels = HashMap::from([
        ("a/strong".to_owned(), v(&["strong"])),
        ("b/cheap".to_owned(), v(&["cheap"])),
    ]);
    let (got, changed) = narrow_members_by_intent(&members, &labels, "cheap");
    assert!(changed, "narrowing to cheap changed nothing");
    for want in ["b/cheap", "c/unlabelled"] {
        assert!(
            got.iter().any(|m| m == want),
            "narrowing dropped {want}: {got:?}"
        );
    }
    assert!(
        !got.iter().any(|m| m == "a/strong"),
        "kept the strong-only member: {got:?}"
    );
}

// go: internal/handlers/chat/combo_intent_test.go::TestNarrowMembersByIntentFailsOpen
#[test]
fn narrow_members_by_intent_fails_open() {
    let members = v(&["a/strong", "b/cheap"]);
    let labels = HashMap::from([
        ("a/strong".to_owned(), v(&["strong"])),
        ("b/cheap".to_owned(), v(&["cheap"])),
    ]);
    let (got, changed) = narrow_members_by_intent(&members, &labels, "warp-speed");
    assert!(!changed && got.len() == members.len(), "{got:?}");
    let (got, changed) = narrow_members_by_intent(&members, &HashMap::new(), "strong");
    assert!(!changed && got.len() == members.len());
}

// go: internal/handlers/chat/combo_intent_test.go::TestNarrowMembersByIntentLeavesASingleMemberAlone
#[test]
fn narrow_members_by_intent_leaves_a_single_member_alone() {
    let labels = HashMap::from([("a/strong".to_owned(), v(&["cheap"]))]);
    let (got, changed) = narrow_members_by_intent(&v(&["a/strong"]), &labels, "cheap");
    assert!(!changed);
    assert_eq!(got, ["a/strong"]);
}

// go: internal/handlers/chat/combo_intent_test.go::TestLabelsFromMembersJSONReadsWhatTheComboCarries
#[test]
fn labels_from_members_json_reads_what_the_combo_carries() {
    let got = labels_from_members_json(
        r#"{"openai/gpt-4o":["strong"],"deepseek/v3":["cheap","standard"]}"#,
    )
    .expect("parse");
    assert_eq!(got["deepseek/v3"].len(), 2);
    assert!(!got.contains_key("absent/model"));
    assert!(labels_from_members_json("").expect("empty blob").is_empty());
    assert!(
        labels_from_members_json("not json").is_err(),
        "an unparseable blob was accepted"
    );
}

// go: internal/handlers/chat/combo_intent_test.go::TestIntentBodyForClassifierCarriesTheVocabulary
#[test]
fn intent_body_for_classifier_carries_the_vocabulary() {
    let body = json!({"messages": [{"role": "user", "content": "hi"}]});
    let got = intent_body(&body, &v(&["cheap", "strong"]))
        .expect("build")
        .to_string();
    for want in [
        r#""messages""#,
        r#""vocabulary""#,
        r#""cheap""#,
        r#""strong""#,
    ] {
        assert!(got.contains(want), "classifier body {got} lacks {want}");
    }
    assert!(
        intent_body(&json!("not json"), &[]).is_none(),
        "an unreadable body was accepted"
    );
}

// go: internal/handlers/chat/combo_intent_test.go::TestIntentVocabularySplitsAndTrims
#[test]
fn intent_vocabulary_splits_and_trims() {
    assert_eq!(
        intent_vocabulary(" cheap , strong ,, standard "),
        ["cheap", "strong", "standard"]
    );
    assert!(intent_vocabulary("").is_empty());
    assert!(intent_vocabulary(" , ").is_empty());
}

struct Scripted(std::sync::Mutex<Option<Result<&'static str>>>);

#[async_trait]
impl ModelAttempt for Scripted {
    async fn attempt(&self, _request: AttemptRequest) -> Result<ExecResponse> {
        let reply = self.0.lock().expect("script").take().expect("one reply");
        reply.map(|text| ExecResponse {
            status: 200,
            headers: http::HeaderMap::new(),
            body: ExecBody::Buffered(bytes::Bytes::from_static(text.as_bytes())),
            metrics: std::sync::Arc::new(ExecMetrics::default()),
        })
    }
}

async fn route(
    model: &str,
    labels: HashMap<String, Vec<String>>,
    reply: Result<&'static str>,
) -> (Vec<String>, Option<String>) {
    route_by_intent(
        &Scripted(std::sync::Mutex::new(Some(reply))),
        &v(&["a/strong", "b/cheap"]),
        &json!({"messages": []}),
        model,
        &v(&["strong", "cheap"]),
        &labels,
        ClientFormat::Chat,
    )
    .await
}

// go: internal/handlers/chat/combo_intent_test.go::TestApplyIntentRoutingDegradesEveryWayItCan
#[tokio::test]
async fn apply_intent_routing_degrades_every_way_it_can() {
    let members = v(&["a/strong", "b/cheap"]);
    let configured = || HashMap::from([("b/cheap".to_owned(), v(&["cheap"]))]);
    // An unconfigured combo (no classifier model) routes untouched; the scripted classifier
    // would panic on a second reply, and is never reached.
    let (got, label) = route("", configured(), Ok("strong")).await;
    assert_eq!(
        (got, label),
        (members.clone(), None),
        "an unconfigured combo"
    );
    let (got, label) = route("classifier/model", HashMap::new(), Ok("strong")).await;
    assert_eq!((got, label), (members.clone(), None), "no labels declared");
    let (got, label) = route(
        "classifier/model",
        configured(),
        Err(Error::Transport("classifier unavailable".into())),
    )
    .await;
    assert_eq!(
        (got, label),
        (members.clone(), None),
        "a failing classifier"
    );
    let (got, label) = route("classifier/model", configured(), Ok("warp-speed")).await;
    assert_eq!((got, label), (members, None), "an invented word");
}
