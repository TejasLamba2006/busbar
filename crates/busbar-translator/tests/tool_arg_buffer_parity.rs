use busbar_translator::shared::tool_arg_buffer::ToolArgBuffer;

#[test]
fn test_translate_open_ai_to_claude_stream_tool_args() {
    let mut buffer = ToolArgBuffer::default();
    let fragment = "x".repeat(64);
    for _ in 0..2000 {
        buffer.push(0, &fragment);
    }
    assert_eq!(buffer.get(0).len(), 2000 * 64);
    assert_eq!(buffer.take(0).unwrap().len(), 2000 * 64);
    assert_eq!(buffer.get(0), "");
}
