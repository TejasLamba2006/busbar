use busbar_chat::combo::capability::required_capabilities;
use busbar_chat::combo::routing::RequiredCapabilities;
use serde_json::{Value, json};

// The other three tests of Go `body_decode_test.go` pin the request path's decode-once holder
// (a counting `unmarshalChatBody` seam, map pointer identity, byte-rewrite invalidation); Rust
// passes one `serde_json::Value` through the pipeline, see docs/waivers/achatd.json.

// go: internal/handlers/chat/body_decode_test.go::TestDetectRequiredCapabilitiesMapMatchesBytesScan
#[test]
fn capability_scan_reads_every_shape_the_go_scan_understands() {
    let big_chat = json!({
        "model":"mock/mock-model",
        "tools":[{"type":"function","function":{"name":"tool_0","parameters":{"type":"object"}}}],
        "messages":[
            {"role":"user","content":"turn 0 paragraph 0: the quick brown fox"},
            {"role":"assistant","content":"turn 1"},
            {"role":"user","content":"turn 2"}
        ]
    });
    let caps = |vision, pdf, audio_input, tools| RequiredCapabilities { vision, pdf, audio_input, tools, ..RequiredCapabilities::default() };
    let cases = [
        (big_chat, caps(false, false, false, true)),
        (json!({"model":"m","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,AAA"}}]}]}), caps(true, false, false, false)),
        (json!({"model":"m","tools":[{"name":"t","input_schema":{}}],"messages":[{"role":"user","content":"hi"}]}), caps(false, false, false, true)),
        (json!({"model":"m","input":[{"role":"user","content":[{"type":"input_file","file_url":"https://x/y.pdf"}]}]}), caps(false, true, false, false)),
        (json!({"model":"m","messages":[{"role":"user","content":"data:audio/wav;base64,AAA"}]}), caps(false, false, true, false)),
        (json!({"model":"m"}), caps(false, false, false, false)),
        // Go's "not json" decodes to a nil map; `{"messages":null,"tools":null}` and null are as empty.
        (Value::Null, caps(false, false, false, false)),
        (json!({"messages":null,"tools":null}), caps(false, false, false, false)),
    ];
    for (body, want) in cases {
        assert_eq!(required_capabilities(&body), want, "{body}");
    }
}
