use super::engine::Engine;
use super::outbound::{BLOCKED_MESSAGE, Outbound, ResponseSink, StreamFormat, scan_response_body};
use super::schema::ResponseSchema;
use super::types::{Audit, Decision, MaskAllow, Switch, Target, switch_enabled};
use std::fmt;
use std::sync::Arc;

/// What a policy refusal reports to the response path. It carries no matched
/// value: a message a client can read must not confirm which patterns an install runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Blocked;

impl fmt::Display for Blocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(BLOCKED_MESSAGE)
    }
}

impl std::error::Error for Blocked {}

/// The response policy governing one request, with the sink that records what it decided.
#[derive(Clone)]
pub struct Policy {
    pub engine: Engine,
    pub audit: Option<Audit>,
    pub target: Target,
    /// Values the inbound tap masked for this request, so the response tap
    /// restores them instead of masking them again.
    pub mask_allow: Option<MaskAllow>,
}

impl Policy {
    pub fn new(engine: Engine) -> Self {
        Self {
            engine,
            audit: None,
            target: Target::default(),
            mask_allow: None,
        }
    }

    /// Record one decision against the request's policy. A policy without a
    /// sink still enforces; it just leaves no trail.
    pub fn audit_decision(&self, d: &Decision) {
        if let Some(a) = &self.audit {
            a(d, &self.target);
        }
    }
}

/// Everything the response taps need to know about one request: the explicit
/// replacement for Go's context keys. Executors are shared by every provider and
/// key, so the resolved policy travels with the request instead of through every
/// call site.
#[derive(Clone, Default)]
pub struct RequestTaps {
    switch: Option<Switch>,
    policy: Option<Policy>,
    schema: Option<ResponseSchema>,
    fence_request: Option<Arc<[u8]>>,
}

impl RequestTaps {
    pub fn new() -> Self {
        Self::default()
    }

    /// Install the global kill-switch so every tap downstream obeys the same switch.
    pub fn with_switch(mut self, sw: Option<Switch>) -> Self {
        self.switch = sw;
        self
    }

    /// Record the policy that governs this response. A policy that enables
    /// nothing is not recorded at all, so an install that never configured
    /// guardrails pays one resolution and nothing after it.
    pub fn with_policy(mut self, p: Option<Policy>) -> Self {
        if let Some(p) = p
            && p.engine.enabled()
        {
            self.policy = Some(p);
        }
        self
    }

    /// Record the request's compiled `response_format` schema.
    pub fn with_response_schema(mut self, rs: Option<ResponseSchema>) -> Self {
        if rs.is_some() {
            self.schema = rs;
        }
        self
    }

    /// Arm JSON-fence unwrapping: the schema judges the document the caller will
    /// actually parse, not the fence a model wrapped it in. `request` is the
    /// request body the fence rules are gated on.
    pub fn with_json_fence(mut self, request: &[u8]) -> Self {
        self.fence_request = Some(Arc::from(request));
        self
    }

    pub fn policy(&self) -> Option<&Policy> {
        self.policy.as_ref()
    }

    pub fn enabled(&self) -> bool {
        switch_enabled(self.switch.as_ref())
    }

    /// Apply the request's policy to a whole buffered response body. A block here
    /// can still become a real status code; the body to relay comes back
    /// unchanged when no policy applies.
    pub fn apply_buffered(&self, body: &[u8]) -> Result<Vec<u8>, Blocked> {
        if !self.enabled() {
            return Ok(body.to_vec());
        }
        let p = self.policy.as_ref();
        let mut out = body.to_vec();
        if let Some(p) = p.filter(|p| p.engine.enabled() && !body.is_empty()) {
            let (filtered, decision) = scan_response_body(&p.engine, body, p.mask_allow.as_ref());
            // A decision that found anything is reported, not only one that
            // rewrote or refused: log_only and warn exist to record what they saw.
            if !decision.findings.is_empty() {
                p.audit_decision(&decision);
            }
            if decision.blocked() {
                return Err(Blocked);
            }
            out = filtered;
        }
        // The schema is armed by the request alone, so it runs for installs with no policy.
        if let Some(rs) = self.schema.as_ref().filter(|_| !out.is_empty()) {
            let judged = match &self.fence_request {
                Some(req) => busbar_translator::thinking::apply_contents(req, &out),
                None => out.clone(),
            };
            if let Some(d) = rs.check_body(p.map(|p| &p.engine), &judged) {
                report_schema_decision(p, rs, &d);
                if d.blocked() {
                    return Err(Blocked);
                }
            }
        }
        Ok(out)
    }

    /// The writer-level tap for a streamed response: a stream has already put its
    /// first bytes on the wire, so it is filtered frame by frame with a window of
    /// context held back so a value straddling a frame boundary is still caught.
    pub fn apply_outbound<S: ResponseSink>(
        &self,
        sink: S,
        format: StreamFormat,
    ) -> Option<Outbound<S>> {
        if !self.enabled() {
            return None;
        }
        let p = self.policy.as_ref().filter(|p| p.engine.enabled())?;
        // Reported for the target the policy was resolved for: Outbound itself
        // knows the wire format, not the key or the model.
        let owner = p.clone();
        let audit: Audit = Arc::new(move |d, _| owner.audit_decision(d));
        Some(
            Outbound::new_for(
                sink,
                p.engine.clone(),
                Some(audit),
                format,
                p.mask_allow.clone(),
            )?
            .with_schema(self.schema.clone()),
        )
    }
}

/// Send a schema verdict to the sink that applies: the resolved policy when one
/// exists, the request's own sink otherwise.
fn report_schema_decision(p: Option<&Policy>, rs: &ResponseSchema, d: &Decision) {
    if let Some(p) = p {
        p.audit_decision(d);
    } else if let Some(a) = &rs.audit {
        a(d, &Target::default());
    }
}
