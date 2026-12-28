//! Perplexity's JSON event stream, read as it arrives (Go `readPplxEvents`, `cleanPplxResponse`).
//!
//! The stream is `data: {json}` frames separated by blank lines, ended by `event: end_of_stream`
//! or a `[DONE]` payload. Content lives in markdown blocks whose chunks accumulate; only the new
//! tail of the answer is reported.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

/// A line longer than this is not an event.
const MAX_LINE: usize = 4 << 20;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Event {
    /// A step of the search shown as reasoning.
    Thinking(String),
    /// The new tail of the answer.
    Delta(String),
    /// Perplexity refused or failed the turn.
    Error(String),
    /// The turn ended.
    Done,
}

#[derive(Default)]
pub(super) struct Reader {
    pending: Vec<u8>,
    data_lines: Vec<String>,
    answer: String,
    seen_len: usize,
    backend: String,
    seen_thinking: HashSet<String>,
    ended: bool,
}

impl Reader {
    /// The answer accumulated so far (uncleaned).
    pub(super) fn answer(&self) -> &str {
        &self.answer
    }

    /// The backend conversation id a follow-up continues.
    pub(super) fn backend(&self) -> &str {
        &self.backend
    }

    /// The events the bytes complete; a trailing partial line waits for more.
    pub(super) fn push(&mut self, bytes: &[u8]) -> Vec<Event> {
        let mut out = Vec::new();
        if self.ended {
            return out;
        }
        self.pending.extend_from_slice(bytes);
        let mut start = 0;
        while let Some(offset) = self.pending[start..].iter().position(|byte| *byte == b'\n') {
            let end = start + offset;
            let line = String::from_utf8_lossy(&self.pending[start..end]).into_owned();
            start = end + 1;
            self.line(line.strip_suffix('\r').unwrap_or(&line), &mut out);
            if self.ended {
                return out;
            }
        }
        self.pending.drain(..start);
        if self.pending.len() > MAX_LINE {
            self.pending.clear();
        }
        out
    }

    /// The events the end of the body completes: a final unterminated line, then `Done`.
    pub(super) fn finish(&mut self) -> Vec<Event> {
        let mut out = Vec::new();
        if self.ended {
            return out;
        }
        if !self.pending.is_empty() {
            let line = String::from_utf8_lossy(&std::mem::take(&mut self.pending)).into_owned();
            self.line(line.strip_suffix('\r').unwrap_or(&line), &mut out);
            if self.ended {
                return out;
            }
        }
        if !self.data_lines.is_empty() {
            self.flush(&mut out);
        }
        self.ended = true;
        out.push(Event::Done);
        out
    }

    fn line(&mut self, line: &str, out: &mut Vec<Event>) {
        if line.is_empty() {
            if !self.flush(out) {
                self.ended = true;
                out.push(Event::Done);
            }
        } else if let Some(data) = line.strip_prefix("data:") {
            self.data_lines.push(data.trim_start_matches(' ').to_owned());
        } else if line == "event: end_of_stream" {
            self.ended = true;
            out.push(Event::Done);
        }
    }

    fn think(&mut self, text: String, out: &mut Vec<Event>) {
        if !text.is_empty() && self.seen_thinking.insert(text.clone()) {
            out.push(Event::Thinking(text));
        }
    }

    /// Handles one event's payload; `false` ends the stream.
    fn flush(&mut self, out: &mut Vec<Event>) -> bool {
        if self.data_lines.is_empty() {
            return true;
        }
        let payload = self.data_lines.join("\n");
        self.data_lines.clear();
        let payload = payload.trim();
        if payload.is_empty() || payload == "[DONE]" {
            return false;
        }
        let Ok(event) = serde_json::from_str::<Value>(payload) else {
            return true;
        };
        if let Some(code) = event.get("error_code").filter(|code| !code.is_null()) {
            let message = match event["error_message"].as_str().filter(|text| !text.is_empty()) {
                Some(message) => message.to_owned(),
                None => format!("Perplexity error: {}", display(code)),
            };
            out.push(Event::Error(message));
            return false;
        }
        if let Some(backend) = event["backend_uuid"].as_str().filter(|id| !id.is_empty()) {
            self.backend = backend.to_owned();
        }
        let blocks = event["blocks"].as_array().map(Vec::as_slice).unwrap_or_default();
        for block in blocks {
            self.block(block, out);
        }
        if blocks.is_empty()
            && let Some(text) = event["text"].as_str()
        {
            let text = text.trim();
            if text.len() > self.seen_len {
                let delta = text.get(self.seen_len..).unwrap_or_default().to_owned();
                self.answer = text.to_owned();
                self.seen_len = text.len();
                out.push(Event::Delta(delta));
            }
        }
        !(event["final"].as_bool().unwrap_or(false) || event["status"] == "COMPLETED")
    }

    fn block(&mut self, block: &Value, out: &mut Vec<Event>) {
        let usage = block["intended_usage"].as_str().unwrap_or_default();
        let plan = &block["plan_block"];
        if usage == "pro_search_steps" {
            for step in plan["steps"].as_array().into_iter().flatten() {
                match step["step_type"].as_str() {
                    Some("SEARCH_WEB") => {
                        for query in step["search_web_content"]["queries"].as_array().into_iter().flatten() {
                            if let Some(query) = query["query"].as_str() {
                                self.think(format!("Searching: {query}"), out);
                            }
                        }
                    }
                    Some("READ_RESULTS") => {
                        for url in step["read_results_content"]["urls"].as_array().into_iter().flatten().take(3) {
                            if let Some(url) = url.as_str() {
                                self.think(format!("Reading: {url}"), out);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if usage == "plan" {
            for goal in plan["goals"].as_array().into_iter().flatten() {
                if let Some(description) = goal["description"].as_str() {
                    self.think(description.to_owned(), out);
                }
            }
        }
        if !usage.contains("markdown") {
            return;
        }
        let markdown = &block["markdown_block"];
        let chunks: String = match markdown["chunks"].as_array().filter(|chunks| !chunks.is_empty()) {
            Some(chunks) => chunks.iter().filter_map(Value::as_str).collect(),
            None => return,
        };
        if markdown["progress"] == "DONE" {
            self.answer = chunks;
            return;
        }
        let cumulative = format!("{}{chunks}", self.answer);
        if cumulative.len() > self.seen_len {
            let delta = cumulative.get(self.seen_len..).unwrap_or_default().to_owned();
            self.seen_len = cumulative.len();
            self.answer = cumulative;
            out.push(Event::Delta(delta));
        }
    }
}

fn display(value: &Value) -> String {
    value.as_str().map_or_else(|| value.to_string(), str::to_owned)
}

static CITATION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[\d+\]").expect("citation"));
static GROK_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<grok:[^>]*>.*?</grok:[^>]*>").expect("grok tag"));
static GROK_SELF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<grok:[^>]*/>").expect("grok"));
static XML_DECL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<\?xml[^?]*\?>").expect("xml"));
static RESPONSE_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)</?response\b[^>]*>").expect("response"));
static MULTI_SPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r" {2,}").expect("spaces"));
static MULTI_NEWLINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").expect("lines"));

/// Strips the artefacts Perplexity embeds in its markdown: citation markers, the `<grok:…>` tool
/// tags, an XML declaration and response wrappers. `strip` also collapses whitespace and trims, for
/// a finished answer rather than a delta.
pub(super) fn clean(text: &str, strip: bool) -> String {
    let mut text = XML_DECL.replace_all(text, "").into_owned();
    for pattern in [&CITATION, &GROK_TAG, &GROK_SELF, &RESPONSE_TAG] {
        text = pattern.replace_all(&text, "").into_owned();
    }
    if strip {
        text = MULTI_SPACE.replace_all(&text, " ").into_owned();
        text = MULTI_NEWLINE.replace_all(&text, "\n\n").into_owned();
        text = text.trim().to_owned();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(json: &str) -> String {
        format!("data: {json}\n\n")
    }

    fn markdown(progress: &str, chunks: &[&str]) -> String {
        data(&serde_json::json!({"blocks":[{"intended_usage":"markdown_block","markdown_block":{"progress":progress,"chunks":chunks}}]}).to_string())
    }

    // go: internal/proxy/executor/perplexity_web_test.go::TestReadPplxEventsEmitsOnlyTheNewTail
    #[test]
    fn only_the_new_tail_is_emitted() {
        let mut reader = Reader::default();
        let mut events = reader.push(markdown("PENDING", &["Hel"]).as_bytes());
        events.extend(reader.push(markdown("PENDING", &["lo"]).as_bytes()));
        events.extend(reader.push(markdown("DONE", &["Hello"]).as_bytes()));
        events.extend(reader.push(b"event: end_of_stream\n\n"));
        assert_eq!(
            events,
            vec![Event::Delta("Hel".into()), Event::Delta("lo".into()), Event::Done]
        );
        assert_eq!(reader.answer(), "Hello");
    }

    // go: internal/proxy/executor/perplexity_web_test.go::TestReadPplxEventsSurfacesSearchStepsOnce
    #[test]
    fn search_steps_are_reported_once() {
        let step = data(r#"{"blocks":[{"intended_usage":"pro_search_steps","plan_block":{"steps":[{"step_type":"SEARCH_WEB","search_web_content":{"queries":[{"query":"rust"}]}}]}}]}"#);
        let mut reader = Reader::default();
        let mut events = reader.push(step.as_bytes());
        events.extend(reader.push(step.as_bytes()));
        assert_eq!(events, vec![Event::Thinking("Searching: rust".into())]);
    }

    // go: internal/proxy/executor/perplexity_web_test.go::TestReadPplxEventsReportsAnUpstreamError
    #[test]
    fn an_error_code_ends_the_turn() {
        let mut reader = Reader::default();
        let events = reader.push(data(r#"{"error_code":"rate_limited","error_message":"slow down"}"#).as_bytes());
        assert_eq!(events, vec![Event::Error("slow down".into()), Event::Done]);
        assert!(reader.push(b"data: {}\n\n").is_empty());
    }

    // go: internal/proxy/executor/perplexity_web_test.go::TestCleanPplxResponse
    #[test]
    fn clean_strips_artefacts() {
        let input = "<?xml version=\"1.0\"?><response>Go is fast [1]. <grok:tool>x</grok:tool>It <grok:y/> scales [12].</response>";
        let got = clean(input, true);
        assert!(!got.contains("[1]") && !got.contains("grok:") && !got.contains("<response"), "{got}");
        assert!(got.contains("Go is fast") && got.contains("It"), "{got}");
    }

    #[test]
    fn a_line_split_across_reads_is_one_event() {
        let frame = markdown("PENDING", &["Hel"]);
        let (head, tail) = frame.as_bytes().split_at(20);
        let mut reader = Reader::default();
        assert!(reader.push(head).is_empty());
        assert_eq!(reader.push(tail), vec![Event::Delta("Hel".into())]);
    }
}
