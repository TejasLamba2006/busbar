use super::detectors::{
    Detector, INJECTION, PII, REDACT_MASK, SECRETS, group_of, mask_findings, run,
};
use super::rx::go_regex;
use super::types::{
    Action, CustomPattern, Decision, Finding, MaskAllow, Severity, strictest_action,
};
use serde_json::Value;

/// Applies a resolved policy to text. Immutable after construction, so safe to
/// share between requests.
#[derive(Debug, Clone)]
pub struct Engine {
    /// Detector sets that run: `pii`, `injection`, `secrets`, or an unknown name
    /// kept verbatim so a misspelling is not silently dropped.
    detectors: Vec<String>,
    action: Action,
    custom: Vec<CustomDetector>,
}

#[derive(Debug, Clone)]
struct CustomDetector {
    name: String,
    re: regex::Regex,
    replacement: String,
}

impl Engine {
    /// Build an engine from detector names (groups or single detectors) and action.
    pub fn new(names: &[&str], action: Action) -> Self {
        let mut detectors: Vec<String> = Vec::with_capacity(names.len());
        for name in names {
            let n = group_of(name).unwrap_or(name);
            if !detectors.iter().any(|d| d == n) {
                detectors.push(n.to_owned());
            }
        }
        Self {
            detectors,
            action,
            custom: Vec::new(),
        }
    }

    /// Build an engine with custom regex detectors; an empty or invalid regex is skipped.
    pub fn with_custom(names: &[&str], action: Action, patterns: &[CustomPattern]) -> Self {
        let mut e = Self::new(names, action);
        for p in patterns {
            if p.regex.is_empty() {
                continue;
            }
            let Ok(re) = go_regex(&p.regex) else {
                continue;
            };
            e.custom.push(CustomDetector {
                name: if p.name.is_empty() {
                    "custom".to_owned()
                } else {
                    p.name.clone()
                },
                re,
                replacement: p.replacement.clone(),
            });
        }
        e
    }

    /// The action that fires when any detector matches.
    pub fn action(&self) -> Action {
        self.action
    }

    /// Whether the engine runs anything at all. A disabled engine must not
    /// rewrite content, so callers check this before touching a body.
    pub fn enabled(&self) -> bool {
        (!self.detectors.is_empty() || !self.custom.is_empty()) && self.action != Action::Allow
    }

    /// Whether the named detector set is selected.
    pub fn runs(&self, name: &str) -> bool {
        self.detectors.iter().any(|d| d == name)
    }

    /// Evaluate text. Findings from every enabled detector are collected before
    /// the action is applied, so one decision covers the whole message.
    pub fn scan(&self, text: &str) -> Decision {
        self.scan_with(text, None)
    }

    /// [`Engine::scan`] with an optional restore set: values the inbound tap
    /// already masked are written back as themselves, so a reply echoing one is
    /// restored rather than masked a second time.
    pub fn scan_with(&self, text: &str, allow: Option<&MaskAllow>) -> Decision {
        if !self.enabled() || text.is_empty() {
            return Decision::allow();
        }
        let mut findings: Vec<Finding> = Vec::new();
        for (group, list) in [
            ("pii", &*PII as &[Detector]),
            ("injection", &INJECTION),
            ("secrets", &SECRETS),
        ] {
            if self.runs(group) {
                findings.extend(run(list, text));
            }
        }
        for c in &self.custom {
            for m in c.re.find_iter(text) {
                findings.push(Finding {
                    detector: c.name.clone(),
                    entity: "CUSTOM_PATTERN".to_owned(),
                    start: m.start(),
                    end: m.end(),
                    severity: Severity::Medium,
                    redacted: if c.replacement.is_empty() {
                        REDACT_MASK.to_owned()
                    } else {
                        c.replacement.clone()
                    },
                });
            }
        }
        if findings.is_empty() {
            return Decision::allow();
        }
        if let Some(allow) = allow.filter(|a| self.action == Action::Mask && !a.is_empty()) {
            for f in &mut findings {
                if let Some(orig) = text.get(f.start..f.end).filter(|_| f.start < f.end)
                    && allow.contains(orig)
                {
                    f.redacted = orig.to_owned();
                }
            }
        }
        let mut d = Decision {
            action: self.action,
            findings,
            ..Decision::default()
        };
        if self.action == Action::Mask {
            let (mutated, applied) = mask_findings(text, &d.findings);
            if mutated != text {
                d.mutated = Some(mutated);
                d.masked = applied;
            }
        }
        d
    }

    /// Walk a decoded payload and scan every string, rewriting in place when the
    /// action is mask. A map's string value is scanned with its key in front so
    /// the labelled-secret detector can fire on structured bodies.
    pub fn scan_json(&self, payload: &mut Value) -> Decision {
        self.scan_json_allow(payload, None)
    }

    /// [`Engine::scan_json`] with the restore set.
    pub fn scan_json_allow(&self, payload: &mut Value, allow: Option<&MaskAllow>) -> Decision {
        if !self.enabled() {
            return Decision::allow();
        }
        let mut acc = Acc {
            worst: Action::Allow,
            all: Vec::new(),
            masked: Vec::new(),
            mutated: false,
        };
        self.walk(payload, allow, &mut acc);
        if acc.all.is_empty() {
            return Decision::allow();
        }
        Decision {
            action: acc.worst,
            findings: acc.all,
            masked: acc.masked,
            mutated: acc.mutated.then(|| "1".to_owned()),
            ..Decision::default()
        }
    }

    fn walk(&self, v: &mut Value, allow: Option<&MaskAllow>, acc: &mut Acc) {
        match v {
            Value::String(s) => {
                let d = self.scan_with(s, allow);
                acc.worst = strictest_action(acc.worst, d.action);
                acc.all.extend(d.findings);
                acc.masked.extend(d.masked);
                if let Some(m) = d.mutated {
                    acc.mutated = true;
                    *s = m;
                }
            }
            Value::Array(items) => {
                for x in items {
                    self.walk(x, allow, acc);
                }
            }
            Value::Object(map) => {
                let keys: Vec<String> = map.keys().cloned().collect();
                for k in keys {
                    let Some(val) = map.get_mut(&k) else { continue };
                    if let Value::String(s) = val {
                        let prefix = k.len() + 2;
                        let d = self.scan_with(&format!("{k}: {s}"), allow);
                        acc.worst = strictest_action(acc.worst, d.action);
                        let (kept, spans) = split_map_findings(prefix, d.findings);
                        acc.all.extend(kept);
                        // d.masked already covers these spans from the joined scan;
                        // only the value-only re-mask's applied list is kept here.
                        if d.action == Action::Mask {
                            let (masked, applied) = mask_findings(s, &spans);
                            if masked != *s {
                                acc.mutated = true;
                                *s = masked;
                                acc.masked.extend(applied);
                            }
                        }
                    } else {
                        self.walk(val, allow, acc);
                    }
                }
            }
            _ => {}
        }
    }
}

struct Acc {
    worst: Action,
    all: Vec<Finding>,
    masked: Vec<String>,
    mutated: bool,
}

/// Split the findings of a "key: value" scan into audit entries and mask spans.
///
/// Key matches keep key-relative offsets in the audit entries but never become
/// mask spans (renaming a JSON key would change the request's shape); a match
/// that starts in the key and runs into the value masks only the value's half,
/// flat. Spans are ordered widest-first at the same start.
fn split_map_findings(prefix: usize, findings: Vec<Finding>) -> (Vec<Finding>, Vec<Finding>) {
    let mut kept = Vec::with_capacity(findings.len());
    let mut spans = Vec::new();
    for f in findings {
        // Signed arithmetic: a match wholly inside the key ends before the prefix.
        let start = f.start as isize - prefix as isize;
        let end = f.end as isize - prefix as isize;
        let span_of = |s: usize, e: usize, redacted: &str| Finding {
            detector: String::new(),
            entity: String::new(),
            start: s,
            end: e,
            severity: Severity::Low,
            redacted: redacted.to_owned(),
        };
        if end <= 0 {
            kept.push(f);
        } else if start < 0 {
            let end = end as usize;
            kept.push(Finding {
                detector: f.detector,
                entity: f.entity,
                start: 0,
                end,
                severity: f.severity,
                redacted: REDACT_MASK.to_owned(),
            });
            spans.push(span_of(0, end, REDACT_MASK));
        } else {
            let (s, e) = (start as usize, end as usize);
            spans.push(span_of(s, e, &f.redacted));
            kept.push(Finding {
                start: s,
                end: e,
                ..f
            });
        }
    }
    spans.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    (kept, spans)
}
