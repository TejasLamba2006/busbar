use super::engine::Engine;
use super::types::{Action, Audit, Decision, Finding, Severity};
use jsonschema::Validator;
use serde_json::Value;
use std::sync::Arc;

/// Violations one decision lists. A pathological document can fail hundreds of
/// rules; the audit row needs the shape of the failure, not every leaf.
const MAX_SCHEMA_FINDINGS: usize = 10;

/// The request's `response_format.json_schema`, compiled and ready to judge
/// answers against. Armed by the request alone: a traffic shape that carries no
/// schema pays nothing.
#[derive(Clone)]
pub struct ResponseSchema {
    compiled: Arc<Validator>,
    /// Records the decisions taken for requests no policy covers. A resolved
    /// policy supplies its own sink and this one is ignored.
    pub audit: Option<Audit>,
}

impl std::fmt::Debug for ResponseSchema {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponseSchema").finish_non_exhaustive()
    }
}

impl ResponseSchema {
    /// Extract `response_format.json_schema.schema` from a request body and
    /// compile it. `None` when the request carries no schema, and when one is
    /// present but does not compile: a schema the gateway cannot read must not
    /// break the request, and a remote `$ref` fails here (no retriever is
    /// registered) rather than dialing out mid-request.
    pub fn compile_from_body(body: &[u8]) -> Option<Self> {
        let root: Value = serde_json::from_slice(body).ok()?;
        let format = root.get("response_format")?;
        if format.get("type")?.as_str()? != "json_schema" {
            return None;
        }
        let schema = format.get("json_schema")?.get("schema")?;
        let compiled = jsonschema::options().build(schema).ok()?;
        Some(Self {
            compiled: Arc::new(compiled),
            audit: None,
        })
    }

    /// Judge a whole buffered response (already unfenced by the caller). `None`
    /// when the body conforms or carries no answer the schema applies to.
    ///
    /// Only a JSON-parseable response is validated: a body the gateway cannot
    /// parse passes with a flag, never a refusal.
    pub(crate) fn check_body(
        &self,
        policy_engine: Option<&Engine>,
        body: &[u8],
    ) -> Option<Decision> {
        let action = if policy_engine.is_some() {
            schema_action_for(policy_engine)
        } else {
            Action::LogOnly
        };
        let Ok(payload) = serde_json::from_slice::<Value>(body) else {
            return Some(schema_decision(
                &["(response): not JSON-parseable".to_owned()],
                Action::LogOnly,
                "response is not JSON-parseable; response_format json_schema not checked",
            ));
        };
        let violations = self.completion_violations(&payload);
        if violations.is_empty() {
            return None;
        }
        Some(schema_decision(
            &violations,
            action,
            "response does not match response_format json_schema",
        ))
    }

    /// Validate every message content of a chat completion; a turn that answered
    /// with a tool call carries no structured document and is skipped.
    fn completion_violations(&self, payload: &Value) -> Vec<String> {
        let Some(choices) = payload.get("choices").and_then(Value::as_array) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (i, choice) in choices.iter().enumerate() {
            let Some(msg) = choice.get("message").and_then(Value::as_object) else {
                continue;
            };
            if msg
                .get("tool_calls")
                .and_then(Value::as_array)
                .is_some_and(|t| !t.is_empty())
            {
                continue;
            }
            let Some(content) = msg.get("content").and_then(Value::as_str) else {
                continue;
            };
            if content.trim().is_empty() {
                continue;
            }
            for v in self.content_violations(content) {
                out.push(format!("(choices/{i}/content) {v}"));
            }
        }
        out
    }

    /// Validate one answer document, returning `instanceLocation: keyword`
    /// locators. The message is left out because keyword messages may embed the
    /// offending value and the log must never carry the content it judged.
    fn content_violations(&self, content: &str) -> Vec<String> {
        let Ok(doc) = serde_json::from_str::<Value>(content) else {
            return vec!["(content): not valid JSON".to_owned()];
        };
        self.compiled
            .iter_errors(&doc)
            .map(|e| {
                let loc = e.instance_path().to_string();
                let loc = if loc.is_empty() {
                    "(root)".to_owned()
                } else {
                    loc
                };
                format!("{loc}: {}", e.schema_path())
            })
            .collect()
    }

    /// Judge a streamed answer once the stream has ended. Audit-only by
    /// construction: a stream's bytes are on the wire before the last frame lands.
    pub(crate) fn check_stream(&self, content: &str, engine: Option<&Engine>) -> Option<Decision> {
        if content.trim().is_empty() {
            return None;
        }
        let violations = self.content_violations(content);
        if violations.is_empty() {
            return None;
        }
        Some(schema_decision(
            &violations,
            schema_action_for(engine),
            "streamed content does not match response_format json_schema",
        ))
    }
}

/// Only a policy that names the `json_schema` detector supplies its own action,
/// and only block is enforceable (a schema verdict has nothing to mask). Every
/// other configuration flags: the default must be the one that cannot break traffic.
pub(crate) fn schema_action_for(e: Option<&Engine>) -> Action {
    match e {
        Some(e) if e.runs("json_schema") && e.action() == Action::Block => Action::Block,
        _ => Action::LogOnly,
    }
}

/// Build the decision for a set of violations. Findings carry the locator of
/// each failure, never the content that failed.
fn schema_decision(violations: &[String], action: Action, summary: &str) -> Decision {
    let shown = &violations[..violations.len().min(MAX_SCHEMA_FINDINGS)];
    let findings = shown
        .iter()
        .map(|v| Finding {
            detector: "json_schema".to_owned(),
            entity: v.clone(),
            start: 0,
            end: 0,
            severity: Severity::Medium,
            redacted: String::new(),
        })
        .collect();
    let mut reason = summary.to_owned();
    if violations.len() > shown.len() {
        reason.push_str(&format!(
            " ({} more not listed)",
            violations.len() - shown.len()
        ));
    }
    Decision {
        detector: "json_schema".to_owned(),
        action,
        findings,
        reason,
        ..Decision::default()
    }
}
