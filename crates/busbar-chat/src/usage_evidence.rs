//! Where each stored token counter came from: reported by the provider, estimated by the
//! gateway, or unknown (Go `handlers/chat/usage_trailing.go`).

use busbar_core::Usage;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Reported,
    Estimated,
    Unknown,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Self::Reported => "reported",
            Self::Estimated => "estimated",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    pub source: Source,
    pub method: &'static str,
}

impl Field {
    const fn new(source: Source) -> Self {
        Self { source, method: "" }
    }

    fn push_json(self, out: &mut String) {
        out.push_str("{\"source\":\"");
        out.push_str(self.source.as_str());
        out.push('"');
        if !self.method.is_empty() {
            out.push_str(",\"method\":\"");
            out.push_str(self.method);
            out.push('"');
        }
        out.push('}');
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsageEvidence {
    pub input: Field,
    pub output: Field,
    pub cache_read: Field,
    pub cache_creation: Field,
}

impl UsageEvidence {
    fn any_estimated(&self) -> bool {
        [self.input, self.output, self.cache_read, self.cache_creation]
            .iter()
            .any(|field| field.source == Source::Estimated)
    }

    /// The `"usage_evidence":{..},"estimated":..` members, comma-free, for the stored tokens object.
    pub fn json_members(&self) -> String {
        let mut out = String::from("\"usage_evidence\":{\"input\":");
        self.input.push_json(&mut out);
        out.push_str(",\"output\":");
        self.output.push_json(&mut out);
        out.push_str(",\"cacheRead\":");
        self.cache_read.push_json(&mut out);
        out.push_str(",\"cacheCreation\":");
        self.cache_creation.push_json(&mut out);
        out.push_str("},\"estimated\":");
        out.push_str(if self.any_estimated() { "true" } else { "false" });
        out
    }
}

fn cache_evidence(count: u64) -> Field {
    Field::new(if count > 0 {
        Source::Reported
    } else {
        Source::Unknown
    })
}

/// Fills a missing input count from the request body, reporting whether it did. Go passes the raw
/// body bytes to `CountValueChars`, which counts a byte slice by its length, so the estimate is
/// `len / 4`.
pub fn repair_trailing_input(usage: &mut Usage, request_body: &[u8]) -> bool {
    if usage.prompt_tokens != 0 || request_body.is_empty() {
        return false;
    }
    let estimate = request_body.len() / 4;
    if estimate == 0 {
        return false;
    }
    usage.prompt_tokens = estimate as u64;
    true
}

/// Records where every counter came from and fills the ones the provider left at zero from the
/// request body or the response text. Only the evidence is new; the numbers match the legacy
/// estimate, so cost and aggregates stay identical.
pub fn derive_usage_evidence(
    usage: &mut Usage,
    request_body: &[u8],
    response_content: &str,
) -> UsageEvidence {
    let mut evidence = UsageEvidence {
        input: Field::new(Source::Unknown),
        output: Field::new(Source::Unknown),
        cache_read: cache_evidence(usage.cached_tokens),
        cache_creation: cache_evidence(usage.cache_creation_tokens),
    };
    if usage.prompt_tokens == 0 && !request_body.is_empty() {
        usage.prompt_tokens = ((request_body.len() / 4) as u64).max(1);
        evidence.input = Field {
            source: Source::Estimated,
            method: "body_estimate",
        };
    }
    if usage.completion_tokens == 0 && usage.reasoning_tokens == 0 && !response_content.is_empty() {
        usage.completion_tokens = ((response_content.len() / 4) as u64).max(1);
        evidence.output = Field {
            source: Source::Estimated,
            method: "response_estimate",
        };
    }
    if usage.prompt_tokens > 0 && evidence.input.source != Source::Estimated {
        evidence.input = Field::new(Source::Reported);
    }
    if usage.completion_tokens > 0 && evidence.output.source != Source::Estimated {
        evidence.output = Field::new(Source::Reported);
    }
    evidence
}

#[cfg(test)]
mod tests {
    use super::*;

    // go: internal/handlers/chat/usage_trailing_test.go (estimate vs reported evidence)
    #[test]
    fn reported_counts_stay_reported() {
        let mut usage = Usage {
            prompt_tokens: 10,
            completion_tokens: 2,
            ..Usage::default()
        };
        let evidence = derive_usage_evidence(&mut usage, b"{\"messages\":[]}", "hello");
        assert_eq!((usage.prompt_tokens, usage.completion_tokens), (10, 2));
        assert_eq!(
            evidence.json_members(),
            r#""usage_evidence":{"input":{"source":"reported"},"output":{"source":"reported"},"cacheRead":{"source":"unknown"},"cacheCreation":{"source":"unknown"}},"estimated":false"#
        );
    }

    #[test]
    fn zero_counts_are_estimated_from_body_and_response() {
        let mut usage = Usage::default();
        let evidence = derive_usage_evidence(&mut usage, &[b'x'; 96], &"y".repeat(417));
        assert_eq!((usage.prompt_tokens, usage.completion_tokens), (24, 104));
        assert_eq!(
            evidence.json_members(),
            r#""usage_evidence":{"input":{"source":"estimated","method":"body_estimate"},"output":{"source":"estimated","method":"response_estimate"},"cacheRead":{"source":"unknown"},"cacheCreation":{"source":"unknown"}},"estimated":true"#
        );
    }

    #[test]
    fn tiny_bodies_estimate_at_least_one_token_and_repair_skips_them() {
        let mut usage = Usage::default();
        assert!(!repair_trailing_input(&mut usage, b"abc"));
        assert_eq!(usage.prompt_tokens, 0);
        derive_usage_evidence(&mut usage, b"abc", "z");
        assert_eq!((usage.prompt_tokens, usage.completion_tokens), (1, 1));
    }

    #[test]
    fn an_answer_that_was_all_thinking_is_not_estimated() {
        let mut usage = Usage {
            prompt_tokens: 425,
            reasoning_tokens: 9,
            ..Usage::default()
        };
        derive_usage_evidence(&mut usage, b"{}", &"y".repeat(332));
        assert_eq!((usage.completion_tokens, usage.reasoning_tokens), (0, 9));
    }

    #[test]
    fn repair_fills_only_a_missing_input() {
        let mut usage = Usage {
            completion_tokens: 5,
            ..Usage::default()
        };
        let body = br#"{"messages":[{"role":"user","content":"estimate this request"}]}"#;
        assert!(repair_trailing_input(&mut usage, body));
        assert_eq!((usage.prompt_tokens, usage.completion_tokens), ((body.len() / 4) as u64, 5));
        assert!(!repair_trailing_input(&mut usage, body));
    }
}
