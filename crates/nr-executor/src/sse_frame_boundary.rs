pub fn next_event_boundary(bytes: &[u8]) -> Option<usize> {
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index..].starts_with(b"\n\n") {
            return Some(index + 2);
        }
        if bytes[index..].starts_with(b"\r\n\r\n") {
            return Some(index + 4);
        }
        index += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_lf_and_crlf_boundaries() {
        assert_eq!(next_event_boundary(b"data: {}\n\ndata: next"), Some(10));
        assert_eq!(next_event_boundary(b"data: {}\r\n\r\ntail"), Some(12));
        assert_eq!(next_event_boundary(b"data: {incomplete"), None);
    }
}
