//! Whether an SSE chunk carries client-visible assistant output (Go
//! `proxy.HasSSEContent`): visible text, reasoning/thinking or tool calls.
//! Role-only, empty-thinking and empty-finish frames are not content.


pub fn has_sse_content(chunk: &[u8]) -> bool {
    if chunk.is_empty() {
        return false;
    }
    // One chunk can hold several events; judge each line on its own so an empty
    // content_block_start cannot mask a later non-empty delta.
    String::from_utf8_lossy(chunk)
        .split('\n')
        .any(line_has_content)
}

fn line_has_content(s: &str) -> bool {
    let non_empty = |key: &str, empties: &[&str]| {
        s.contains(key) && !empties.iter().any(|empty| s.contains(empty))
    };
    if non_empty(r#""content":""#, &[r#""content":"""#, r#""content":null"#]) {
        return true;
    }
    if non_empty(
        r#""reasoning_content":""#,
        &[r#""reasoning_content":"""#, r#""reasoning_content":null"#],
    ) {
        return true;
    }
    if non_empty(
        r#""reasoning":""#,
        &[r#""reasoning":"""#, r#""reasoning":null"#],
    ) {
        return true;
    }
    if s.contains(r#""tool_calls":["#) && !s.contains(r#""tool_calls":[]"#) {
        return true;
    }
    let delta = s.contains(r#""type":"content_block_delta""#);
    if delta && non_empty(r#""text":""#, &[r#""text":"""#]) {
        return true;
    }
    if delta
        && non_empty(
            r#""thinking":""#,
            &[r#""thinking":"""#, r#""thinking":null"#],
        )
    {
        return true;
    }
    if delta && s.contains(r#""signature_delta""#) {
        return true;
    }
    if s.contains(r#""type":"content_block_start""#)
        && [
            r#""type":"tool_use""#,
            r#""type":"thinking""#,
            r#""type":"redacted_thinking""#,
        ]
        .iter()
        .any(|marker| s.contains(marker))
    {
        return true;
    }
    if s.contains(r#""redacted_thinking""#) {
        return true;
    }
    if s.contains(r#""response.output_text.delta""#)
        || s.contains(r#""response.output_item.added""#)
    {
        return true;
    }
    (s.contains(r#""response.reasoning_text.delta""#)
        || s.contains(r#""response.reasoning_summary_text.delta""#)
        || s.contains(r#""response.reasoning_summary_text.done""#))
        && !s.contains(r#""delta":"""#)
        && !s.contains(r#""text":"""#)
}
