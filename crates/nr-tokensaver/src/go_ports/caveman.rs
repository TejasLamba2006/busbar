use super::*;
use crate::caveman;
use crate::prompt_text::CAVEMAN_FULL;
use crate::prompts::get_caveman_prompt;

// go: internal/tokensaver/caveman_test.go::TestCaveman_PromptLanguages
#[test]
fn prompt_languages() {
    assert!(caveman::get_prompt("full", "en").contains("terse caveman"));
    assert!(caveman::get_prompt("full", "id").contains("manusia purba"));
}

// go: internal/tokensaver/caveman_test.go::TestCaveman_WenyanLevelsAreTheirOwnPrompt
#[test]
fn wenyan_levels_are_their_own_prompt() {
    for (level, want) in [
        ("wenyan-lite", "semi-classical"),
        ("wenyan", "文言文"),
        ("wenyan-ultra", "文言文 ultra"),
    ] {
        let got = get_caveman_prompt(level);
        assert!(got.contains(want), "{level:?} does not contain {want:?}");
        assert_ne!(
            got, CAVEMAN_FULL,
            "{level:?} returned the English full prompt"
        );
    }
}

// go: internal/tokensaver/caveman_test.go::TestCaveman_EveryLevelCarriesTheSharedTail
#[test]
fn every_level_carries_the_shared_tail() {
    for level in [
        "lite",
        "full",
        "ultra",
        "wenyan-lite",
        "wenyan",
        "wenyan-ultra",
    ] {
        let got = get_caveman_prompt(level);
        assert!(
            got.contains("Auto-Clarity"),
            "level {level:?} lost the Auto-Clarity clause"
        );
        assert!(
            got.contains("keep exact"),
            "level {level:?} lost the verbatim-payload clause"
        );
    }
}

// go: internal/tokensaver/caveman_test.go::TestCaveman_ShouldBypassCaveman
#[test]
fn should_bypass_caveman() {
    for (text, want) in [
        ("Please run rm -rf /var/log/* and restart the server", true),
        ("DROP TABLE users;", true),
        (
            "We found a critical CVE-2024-1234 remote code execution vulnerability",
            true,
        ),
        (
            "Can you explain in detail how this hashing algorithm works?",
            true,
        ),
        ("Write a function to sort an array of ints", false),
    ] {
        assert_eq!(
            caveman::should_bypass(&Value::String(text.into())),
            want,
            "{text}"
        );
    }
}

// go: internal/tokensaver/caveman_test.go::TestCaveman_CompressInputPrompt
#[test]
fn compress_input_prompt() {
    let compressed = caveman::compress_prompt(
        "Hello, can you please help me to write a quicksort in Go? Thank you!",
        "",
    );
    let lower = compressed.to_lowercase();
    assert!(
        !lower.contains("hello"),
        "greeting not stripped: {compressed}"
    );
    assert!(
        !lower.contains("can you please help me to"),
        "request lead not stripped: {compressed}"
    );
    assert!(
        !lower.contains("thank you"),
        "pleasantry tail not stripped: {compressed}"
    );
    assert!(
        compressed.contains("quicksort in Go"),
        "core substance lost: {compressed}"
    );
    let preserved = caveman::compress_prompt("Please help me debug this error", "please");
    assert!(preserved.to_lowercase().contains("please"), "{preserved}");
}

// go: internal/tokensaver/caveman_test.go::TestCaveman_CompressInputMessages
#[test]
fn compress_input_messages() {
    let mut body = json!({"messages":[{"role":"user","content":"Hi, please help me to create a Dockerfile. Thanks!"}]});
    assert!(
        caveman::compress_messages(&mut body, ""),
        "expected changed = true"
    );
    let content = body["messages"][0]["content"]
        .as_str()
        .expect("content")
        .to_lowercase();
    assert!(
        !content.contains("hi") && !content.contains("thanks"),
        "filler not stripped: {content}"
    );
}
