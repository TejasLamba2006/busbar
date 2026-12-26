//! Busbar's per-key access rules, read from the columns Busbar adds to `apiKeys`.

use super::ApiKey;
use serde_json::{Map, Value};

/// Busbar's endpoint scopes: id and the paths it covers (`src/shared/constants/keyAccess.js`).
const ENDPOINT_SCOPES: &[(&str, &[&str])] = &[
    ("chat", &["/v1/chat/completions", "/v1/api/chat"]),
    ("messages", &["/v1/messages"]),
    ("responses", &["/v1/responses"]),
    ("models", &["/v1/models"]),
    ("embeddings", &["/v1/embeddings"]),
    ("images", &["/v1/images"]),
    ("audio_speech", &["/v1/audio/speech", "/v1/audio/voices"]),
    ("audio_transcriptions", &["/v1/audio/transcriptions"]),
    ("search", &["/v1/search", "/v1/web/search"]),
    ("fetch", &["/v1/web/fetch"]),
    ("rerank", &["/v1/rerank"]),
    ("systemone", &["/v1/systemone"]),
    ("videos", &["/v1/videos"]),
    ("gemini", &["/v1beta"]),
];

fn text<'a>(extra: &'a Map<String, Value>, column: &str) -> &'a str {
    extra
        .get(column)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
}

/// `maxBudgetUsd` (zero or more), `maxRequestsPerMinute` (above zero) and the budget period.
fn limits(extra: &Map<String, Value>) -> (Option<f64>, Option<f64>, &'static str) {
    let settings: Value =
        serde_json::from_str(text(extra, "tokenSaverSettings")).unwrap_or_default();
    let limits = &settings["_limits"];
    let number = |name: &str| {
        let value = &limits[name];
        value
            .as_f64()
            .or_else(|| value.as_str()?.trim().parse().ok())
            .filter(|number: &f64| number.is_finite())
    };
    let period = match limits["budgetResetPeriod"].as_str() {
        Some("monthly") => "monthly",
        Some("total") => "total",
        _ => "daily",
    };
    (
        number("maxBudgetUsd").filter(|usd| *usd >= 0.0),
        number("maxRequestsPerMinute")
            .map(f64::floor)
            .filter(|rpm| *rpm > 0.0),
        period,
    )
}

/// Fills the native limit columns from Busbar's limits, so every reader of a key enforces them.
/// A native limit that is set wins.
pub(super) fn apply_limits(extra: &mut Map<String, Value>) {
    let (budget, rpm, period) = limits(extra);
    let unset = |extra: &Map<String, Value>, column: &str| {
        extra.get(column).and_then(Value::as_i64).unwrap_or(0) <= 0
    };
    if let Some(rpm) = rpm
        && unset(extra, "rateLimitRPM")
    {
        extra.insert("rateLimitRPM".into(), (rpm as i64).into());
    }
    if let Some(usd) = budget
        && unset(extra, "limitMicros")
    {
        // Zero micros means "no limit" natively, so the smallest budget is one micro.
        let micros = ((usd * 1e6).round() as i64).max(1);
        extra.insert("limitMicros".into(), micros.into());
        extra.insert("budgetPeriod".into(), period.into());
        extra.insert("hardCutoff".into(), true.into());
    }
}

/// What a client key may reach: its own provider connections and nobody else's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientScope {
    pub key_id: String,
    /// The provider part (before the first `/`) of each model access list entry; `None` when the
    /// key's models are unrestricted. Only the no-auth virtual connection rule reads it.
    pub listed_providers: Option<Vec<String>>,
}

impl ApiKey {
    /// The Busbar rule for which this key must be refused outright: a budget of zero, which
    /// no native limit can express (zero micros means "no limit" there).
    pub fn refused_rule(&self) -> Option<&'static str> {
        (limits(&self.extra).0 == Some(0.0)).then_some("a budget of zero")
    }

    /// Whether Busbar narrowed this key in any way. Such a key is no dashboard credential.
    pub fn has_busbar_rule(&self) -> bool {
        let (budget, rpm, _) = limits(&self.extra);
        budget.is_some()
            || rpm.is_some()
            || self.allowed_endpoints().is_some()
            || self.model_access().is_some()
            || self.client_scope().is_some()
            || self.refused_rule().is_some()
    }

    /// Whether the key has a model list or a client account: the rules only routes that choose
    /// models can enforce.
    pub fn has_model_rule(&self) -> bool {
        self.model_access().is_some() || self.client_scope().is_some()
    }

    /// The model access list when the key is restricted to it (`accessRestricted`), `None` when
    /// every model is open. A restricted key whose list is unreadable or empty may call nothing.
    pub fn model_access(&self) -> Option<Vec<String>> {
        let restricted = match self.extra.get("accessRestricted") {
            None | Some(Value::Null | Value::Bool(false)) => false,
            Some(Value::Number(flag)) => flag.as_f64() != Some(0.0),
            Some(Value::String(flag)) => !matches!(flag.trim(), "" | "0"),
            Some(_) => true,
        };
        if !restricted {
            return None;
        }
        let Ok(Value::Array(list)) = serde_json::from_str(text(&self.extra, "accessAllow")) else {
            return Some(Vec::new());
        };
        let mut seen = std::collections::HashSet::new();
        Some(
            list.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|entry| !entry.is_empty() && seen.insert(entry.to_lowercase()))
                .map(str::to_owned)
                .collect(),
        )
    }

    /// The connections this key is confined to, `None` when it has no client account
    /// (`clientEmail`).
    pub fn client_scope(&self) -> Option<ClientScope> {
        if text(&self.extra, "clientEmail").is_empty() {
            return None;
        }
        Some(ClientScope {
            key_id: self.id.clone(),
            listed_providers: self.model_access().map(|list| {
                list.iter()
                    .map(|entry| entry.split('/').next().unwrap_or_default().to_owned())
                    .collect()
            }),
        })
    }

    /// Scope ids and path prefixes the key may call; `None` is every endpoint. An unreadable
    /// list allows nothing.
    fn allowed_endpoints(&self) -> Option<Vec<String>> {
        let column = text(&self.extra, "allowedEndpoints");
        if column.is_empty() {
            return None;
        }
        let Ok(Value::Array(list)) = serde_json::from_str(column) else {
            return Some(Vec::new());
        };
        let entries: Vec<String> = list
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect();
        (!entries.is_empty()).then_some(entries)
    }

    /// The endpoint as Busbar names it when this key may not call `path`, `None` when it may.
    /// `path` may come with or without its `/v1` prefix.
    pub fn refused_endpoint(&self, path: &str) -> Option<String> {
        let allowed = self.allowed_endpoints()?;
        let path = path
            .strip_prefix("/api")
            .filter(|rest| rest.starts_with("/v1"))
            .unwrap_or(path)
            .trim_end_matches('/');
        let path = if ["/v1", "/v1beta"].iter().any(|root| under(path, root)) {
            path.to_owned()
        } else {
            format!("/v1{path}")
        };
        let permitted = allowed.iter().any(|entry| {
            match ENDPOINT_SCOPES.iter().find(|(id, _)| id == entry) {
                Some((_, prefixes)) => prefixes.iter().any(|prefix| under(&path, prefix)),
                None => entry.starts_with('/') && under(&path, entry.trim_end_matches('/')),
            }
        });
        (!permitted).then_some(path)
    }
}

fn under(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn key(extra: Value) -> ApiKey {
        let mut row = json!({"id": "k", "createdAt": ""});
        row.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(row).unwrap()
    }

    #[test]
    fn endpoint_lists_match_scopes_and_whole_path_segments() {
        let refused = |list: &str, path: &str| {
            key(json!({"allowedEndpoints": list}))
                .refused_endpoint(path)
                .is_some()
        };
        for open in ["", "[]", r#"["  "]"#] {
            assert!(!refused(open, "/messages"), "{open}");
        }
        assert!(!refused(r#"["chat"]"#, "/chat/completions"));
        assert!(!refused(r#"["chat"]"#, "/api/chat"));
        assert!(refused(r#"["chat"]"#, "/messages"));
        assert!(refused(r#"["chat"]"#, "/batches"));
        assert!(!refused(r#"["messages"]"#, "/messages/count_tokens"));
        assert!(!refused(r#"["models"]"#, "/api/v1/models"));
        assert!(!refused(r#"["gemini"]"#, "/v1beta/models/x:generateContent"));
        assert!(refused(r#"["gemini"]"#, "/chat/completions"));
        assert!(!refused(r#"["/v1/images/"]"#, "/images/edits"));
        assert!(refused(r#"["/v1/image"]"#, "/images/edits"));
        for broken in [r#"["chat"#, "{}", r#"["Chat"]"#, r#"["nope"]"#] {
            assert!(refused(broken, "/chat/completions"), "{broken}");
        }
        assert_eq!(
            key(json!({"allowedEndpoints": "[\"chat\"]"}))
                .refused_endpoint("/responses/")
                .as_deref(),
            Some("/v1/responses")
        );
    }

    #[test]
    fn model_access_reads_the_list_and_fails_closed() {
        let access = |extra: Value| key(extra).model_access();
        assert_eq!(access(json!({})), None);
        assert_eq!(access(json!({"accessRestricted": 0, "accessAllow": "[\"x\"]"})), None);
        assert_eq!(access(json!({"accessRestricted": 1})), Some(vec![]));
        assert_eq!(
            access(json!({"accessRestricted": 1, "accessAllow": "[\" a \",\"A\",\"\",3,\"b\"]"})),
            Some(vec!["a".to_owned(), "b".to_owned()])
        );
        for unreadable in ["not json", "{\"a\":1}", ""] {
            assert_eq!(
                access(json!({"accessRestricted": 1, "accessAllow": unreadable})),
                Some(vec![]),
                "{unreadable}"
            );
        }
    }

    #[test]
    fn client_and_model_rules_enforced_by_the_server_are_no_dashboard_credential() {
        let restricted = key(json!({"accessRestricted": 1, "accessAllow": "[\"oc/free\"]"}));
        assert!(restricted.has_busbar_rule());
        assert_eq!(restricted.refused_rule(), None);
        assert_eq!(restricted.client_scope(), None);
        let client = key(json!({"clientEmail": "a@example.com", "accessRestricted": 1, "accessAllow": "[\"oc/free\",\"openai/*\"]"}));
        assert!(client.has_busbar_rule());
        assert_eq!(client.refused_rule(), None);
        assert_eq!(
            client.client_scope().and_then(|scope| scope.listed_providers),
            Some(vec!["oc".to_owned(), "openai".to_owned()])
        );
        let open_client = key(json!({"clientEmail": "a@example.com"}));
        assert!(open_client.has_busbar_rule());
        assert_eq!(open_client.client_scope().unwrap().listed_providers, None);
        assert!(!key(json!({"clientEmail": "  "})).has_busbar_rule());
    }

    #[test]
    fn busbar_limits_fill_only_unset_native_columns() {
        let apply = |limits: Value, native: Value| {
            let mut extra = native.as_object().unwrap().clone();
            extra.insert(
                "tokenSaverSettings".into(),
                json!({ "_limits": limits }).to_string().into(),
            );
            apply_limits(&mut extra);
            extra
        };
        let filled = apply(
            json!({"maxBudgetUsd": "5.5", "budgetResetPeriod": "monthly", "maxRequestsPerMinute": 12.9}),
            json!({"rateLimitRPM": 0, "limitMicros": 0, "budgetPeriod": "", "hardCutoff": false}),
        );
        assert_eq!(filled["rateLimitRPM"], 12);
        assert_eq!(filled["limitMicros"], 5_500_000);
        assert_eq!(filled["budgetPeriod"], "monthly");
        assert_eq!(filled["hardCutoff"], true);
        let tiny = apply(json!({"maxBudgetUsd": 1e-9}), json!({}));
        assert_eq!(tiny["limitMicros"], 1, "never the native \"no limit\"");
        assert_eq!(tiny["budgetPeriod"], "daily");
        let native = apply(
            json!({"maxBudgetUsd": 5, "maxRequestsPerMinute": 5}),
            json!({"rateLimitRPM": 60, "limitMicros": 9, "budgetPeriod": "total"}),
        );
        assert_eq!(
            (&native["rateLimitRPM"], &native["limitMicros"], &native["budgetPeriod"]),
            (&json!(60), &json!(9), &json!("total"))
        );
        let none = apply(json!({"maxBudgetUsd": -1, "maxRequestsPerMinute": 0}), json!({}));
        assert_eq!(none.len(), 1, "{none:?}");
    }
}
