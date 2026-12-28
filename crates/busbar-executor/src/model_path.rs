use busbar_core::{Error, Result};

pub(crate) fn model_url_segment(model: &str) -> Result<String> {
    if matches!(model, "" | "." | "..") {
        return Err(Error::bad_request("model must not be empty, '.' or '..'"));
    }
    let mut encoded = String::with_capacity(model.len());
    for byte in model.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~:@!$&'()*+,;=".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write;
            write!(encoded, "%{byte:02X}").expect("writing to String cannot fail");
        }
    }
    Ok(encoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_url_segment_preserves_one_path_segment() {
        for (model, expected) in [
            ("anthropic.claude-v2:0", "anthropic.claude-v2:0"),
            ("meta-llama/llama-3.1-70b", "meta-llama%2Fllama-3.1-70b"),
            ("model?alt=sse", "model%3Falt=sse"),
            ("model with space", "model%20with%20space"),
        ] {
            assert_eq!(model_url_segment(model).unwrap(), expected);
        }
        for model in ["", ".", ".."] {
            assert!(model_url_segment(model).is_err());
        }
    }
}
