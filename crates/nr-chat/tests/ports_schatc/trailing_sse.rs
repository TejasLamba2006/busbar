//! Go `nonstream_trailing_sse_test.go`: a JSON object followed by a stray SSE frame (#4733).

use serde_json::Value;

use crate::common::{Reply, call, chat, fixture, spawn_mock};

// go: internal/handlers/chat/nonstream_trailing_sse_test.go::TestExtractLeadingJSONObject
#[tokio::test]
async fn a_stray_sse_frame_after_the_json_object_is_stripped() {
    let clean = r#"{"id":"chatcmpl-1","choices":[{"message":{"content":"hello"}}]}"#;
    let nested = r#"{"id":"1","choices":[{"message":{"content":"{inside} ok"}}],"obj":{"nested":"value","braces":"{inside}"}}"#;
    // (name, upstream body, the object the client must receive; None: the body is not a completion)
    let rows: [(&str, String, Option<&str>); 5] = [
        ("clean JSON without trailing content", clean.to_owned(), Some(clean)),
        (
            "JSON with trailing data: [DONE]",
            format!("{clean}data: [DONE]\n\n"),
            Some(clean),
        ),
        (
            "JSON with nested braces and trailing text",
            format!("{nested}\n\ndata: [DONE]\n\n"),
            Some(nested),
        ),
        ("no opening brace", "data: [DONE]".to_owned(), None),
        ("unbalanced braces", r#"{"id":"1","unbalanced": true"#.to_owned(), None),
    ];
    for (name, upstream_body, want) in rows {
        let up = spawn_mock(move |_, _| Reply::json(200, &upstream_body)).await;
        let f = fixture();
        f.upstream_conn("deepseek", "conn-trailing", 1, &up.url);
        let (status, _, body) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
        match want {
            Some(want) => {
                assert_eq!(status.as_u16(), 200, "{name}: {body}");
                let got: Value = serde_json::from_str(&body)
                    .unwrap_or_else(|error| panic!("{name}: not valid JSON ({error}): {body}"));
                let want: Value = serde_json::from_str(want).expect(name);
                assert_eq!(got["choices"], want["choices"], "{name}: {body}");
            }
            None => assert_ne!(status.as_u16(), 200, "{name}: a body with no completion is not a 200: {body}"),
        }
    }
}
