use super::*;

pub(super) fn blob(chars: usize) -> String {
    "QUJD".repeat(chars / 4)
}

// go: internal/tokensaver/base64_blob_filter_test.go::TestBase64BlobCollapsesDataURI
#[test]
fn collapses_data_uri() {
    let b = blob(40000);
    let input =
        format!(r#"{{"name":"logo","mime":"image/png","data":"data:image/png;base64,{b}"}}"#);
    let got = with_command(&input, "curl -s https://example.com/logo");
    assert!(
        got.contains("data:image/png;base64,… (40000 base64 chars elided)"),
        "{}",
        truncate_for_message(&got)
    );
    assert!(!got.contains(&b[..64]));
}

// go: internal/tokensaver/base64_blob_filter_test.go::TestBase64BlobKeepsJSONParseable
#[test]
fn keeps_json_parseable() {
    let input = format!(r#"{{"ok":true,"thumbnail":"{}"}}"#, blob(20000));
    let got = with_command(&input, "curl -s https://example.com/thumb");
    let decoded: Value = serde_json::from_str(&got)
        .unwrap_or_else(|e| panic!("{e}\n{}", truncate_for_message(&got)));
    assert!(
        decoded["thumbnail"]
            .as_str()
            .unwrap_or("")
            .contains("base64 chars elided")
    );
}

// go: internal/tokensaver/base64_blob_filter_test.go::TestBase64BlobKeepsShortTokens
#[test]
fn keeps_short_tokens() {
    let jwt = "eyJhbGciOi".repeat(10);
    let input = format!(
        "Authorization: Bearer {jwt}\n{}",
        "filler line\n".repeat(80)
    );
    assert!(with_command(&input, "cat notes.txt").contains(&jwt));
    let run400 = blob(400);
    let got = with_command(
        &format!("prefix {run400} suffix\n{}", "filler line\n".repeat(80)),
        "cat blob.txt",
    );
    assert!(got.contains(&run400));
}

// go: internal/tokensaver/base64_blob_filter_test.go::TestBase64BlobShortBodyUntouched
#[test]
fn short_body_untouched() {
    let input = format!("data:image/png;base64,{}", blob(200));
    assert_eq!(crate::base64_blob::collapse(&input), None);
}

// go: internal/tokensaver/base64_blob_filter_test.go::TestBase64BlobLaneDiscipline
#[test]
fn lane_discipline() {
    let input = format!("blob: {}\n", blob(4000));
    assert!(!with_command(&input, "").contains("base64 chars elided"));
    let tool = compress_text(&input, "", "bash", &RTKConfig::default()).text;
    assert!(
        tool.contains("base64 chars elided"),
        "{}",
        truncate_for_message(&tool)
    );
}

// go: internal/tokensaver/base64_blob_filter_test.go::TestBase64BlobToggleOff
#[test]
fn toggle_off() {
    let mut cfg = RTKConfig::default();
    cfg.filters.insert("base64-blob".into(), false);
    let input = format!("blob: {}\n", blob(4000));
    assert_eq!(compress_text(&input, "", "bash", &cfg).text, input);
}
