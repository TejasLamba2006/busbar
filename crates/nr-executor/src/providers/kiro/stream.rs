//! Test-side builders for Kiro's AWS EventStream frames; the decoder is `live::EventSource`.

#[cfg(test)]
pub(crate) fn test_event(event_type: &str, payload: &str) -> Vec<u8> {
    let name = ":event-type";
    let mut headers = Vec::new();
    headers.push(name.len() as u8);
    headers.extend_from_slice(name.as_bytes());
    headers.push(7);
    headers.extend_from_slice(&(event_type.len() as u16).to_be_bytes());
    headers.extend_from_slice(event_type.as_bytes());
    let total = 16 + headers.len() + payload.len();
    let mut frame = Vec::with_capacity(total);
    frame.extend_from_slice(&(total as u32).to_be_bytes());
    frame.extend_from_slice(&(headers.len() as u32).to_be_bytes());
    let mut crc = flate2::Crc::new();
    crc.update(&frame);
    frame.extend_from_slice(&crc.sum().to_be_bytes());
    frame.extend_from_slice(&headers);
    frame.extend_from_slice(payload.as_bytes());
    let mut crc = flate2::Crc::new();
    crc.update(&frame);
    frame.extend_from_slice(&crc.sum().to_be_bytes());
    frame
}

#[cfg(test)]
mod tests {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(crc & 1)))
            }
        }
        !crc
    }
    fn frame(event: &str, payload: &str) -> Vec<u8> {
        let mut headers = vec![11];
        headers.extend_from_slice(b":event-type");
        headers.push(7);
        headers.push((event.len() >> 8) as u8);
        headers.push(event.len() as u8);
        headers.extend_from_slice(event.as_bytes());
        let total = 16 + headers.len() + payload.len();
        let mut raw = vec![0; 12];
        raw[..4].copy_from_slice(&(total as u32).to_be_bytes());
        raw[4..8].copy_from_slice(&(headers.len() as u32).to_be_bytes());
        let prelude_crc = crc32(&raw[..8]);
        raw[8..12].copy_from_slice(&prelude_crc.to_be_bytes());
        raw.extend_from_slice(&headers);
        raw.extend_from_slice(payload.as_bytes());
        let crc = crc32(&raw);
        raw.extend_from_slice(&crc.to_be_bytes());
        raw
    }
    #[test]
    fn aggregates_eventstream_text_and_tool_fragments() {
        use super::super::live::{ChunkSource, EventSource, fold};
        let raw = [
            frame("assistantResponseEvent", r#"{"content":"Hi"}"#),
            frame(
                "toolUseEvent",
                r#"{"name":"lookup","toolUseId":"call-1","input":"{\"q\":"}"#,
            ),
            frame(
                "toolUseEvent",
                r#"{"name":"lookup","toolUseId":"call-1","input":"\"x\"}"}"#,
            ),
        ]
        .concat();
        let mut source = EventSource::new("claude-sonnet-4.5");
        let mut chunks = source.push(&raw).unwrap();
        chunks.extend(source.finish());
        let completion = fold(&chunks, "claude-sonnet-4.5", source.usage()).unwrap();
        assert_eq!(completion["choices"][0]["message"]["content"], "Hi");
        assert_eq!(
            completion["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
            r#"{"q":"x"}"#
        );
    }
}
