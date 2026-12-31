//! Busbar's per-key access rules, read from the columns Busbar adds to `apiKeys`.

use super::{ApiKey, CreateApiKeyParams, Repo};
use crate::{Result, SqlExt};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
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

/// Busbar's per-key limits (`tokenSaverSettings._limits`), as `normalizeKeyLimits` reads them.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyLimits {
    pub max_budget_usd: Option<f64>,
    /// `daily`, `monthly` or `total`.
    pub budget_reset_period: &'static str,
    pub max_requests_per_minute: Option<i64>,
}

impl KeyLimits {
    /// Zero or more dollars, a whole request rate above zero; anything else is no limit.
    pub fn normalize(raw: &Value) -> Self {
        let number = |name: &str| {
            let value = &raw[name];
            value
                .as_f64()
                .or_else(|| value.as_str()?.trim().parse().ok())
                .filter(|number: &f64| number.is_finite())
        };
        Self {
            max_budget_usd: number("maxBudgetUsd").filter(|usd| *usd >= 0.0),
            budget_reset_period: match raw["budgetResetPeriod"].as_str() {
                Some("monthly") => "monthly",
                Some("total") => "total",
                _ => "daily",
            },
            max_requests_per_minute: number("maxRequestsPerMinute")
                .filter(|rpm| *rpm > 0.0)
                .map(|rpm| rpm.floor() as i64)
                .filter(|rpm| *rpm > 0),
        }
    }

    /// Zero micros means "no limit" natively, so the smallest budget is one micro.
    fn micros(&self) -> Option<i64> {
        self.max_budget_usd
            .map(|usd| ((usd * 1e6).round() as i64).max(1))
    }
}

fn limits(extra: &Map<String, Value>) -> KeyLimits {
    let settings: Value =
        serde_json::from_str(text(extra, "tokenSaverSettings")).unwrap_or_default();
    KeyLimits::normalize(&settings["_limits"])
}

/// Trimmed strings without repeats in another case, the first spelling winning.
pub fn normalize_allow_list<'a>(entries: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    entries
        .into_iter()
        .map(str::trim)
        .filter(|entry| !entry.is_empty() && seen.insert(entry.to_lowercase()))
        .map(str::to_owned)
        .collect()
}

/// Whether `entry` may be written to `allowedEndpoints`: a scope id or a `/v1`, `/v1beta` path.
pub fn is_endpoint_entry(entry: &str) -> bool {
    ENDPOINT_SCOPES.iter().any(|(id, _)| *id == entry)
        || ["/v1", "/v1beta"].iter().any(|root| under(entry, root))
}

/// The Busbar rule columns to write; a `None` field is left as it is.
#[derive(Clone, Debug, Default)]
pub struct KeyRules {
    /// `Some(None)` unrestricted, `Some(Some(list))` restricted to the list.
    pub access: Option<Option<Vec<String>>>,
    pub allowed_endpoints: Option<Vec<String>>,
    /// `Some(None)` removes the client account.
    pub client_email: Option<Option<String>>,
    pub limits: Option<KeyLimits>,
}

/// The stored limit columns, without what Busbar's limits fill in.
#[derive(Clone, Debug, Default)]
pub struct NativeLimits {
    pub rate_limit_rpm: i64,
    pub limit_micros: i64,
    pub budget_period: String,
    pub hard_cutoff: bool,
}

/// Replaces `_limits` and keeps every other token saver setting.
fn write_limits_json(conn: &rusqlite::Connection, id: &str, limits: &KeyLimits) -> Result<()> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT tokenSaverSettings FROM apiKeys WHERE id=?",
            [id],
            |row| row.get(0),
        )
        .optional()
        .db()?
        .flatten();
    let mut settings: Map<String, Value> = stored
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    settings.insert("_limits".into(), serde_json::to_value(limits)?);
    conn.execute(
        "UPDATE apiKeys SET tokenSaverSettings=? WHERE id=?",
        params![Value::Object(settings).to_string(), id],
    )
    .db()?;
    Ok(())
}

pub(super) fn write_rules(conn: &rusqlite::Connection, id: &str, rules: &KeyRules) -> Result<()> {
    if let Some(access) = &rules.access {
        let allow = serde_json::to_string(access.as_deref().unwrap_or_default())?;
        conn.execute(
            "UPDATE apiKeys SET accessRestricted=?, accessAllow=? WHERE id=?",
            params![i64::from(access.is_some()), allow, id],
        )
        .db()?;
    }
    if let Some(endpoints) = &rules.allowed_endpoints {
        conn.execute(
            "UPDATE apiKeys SET allowedEndpoints=? WHERE id=?",
            params![serde_json::to_string(endpoints)?, id],
        )
        .db()?;
    }
    if let Some(email) = &rules.client_email {
        let email = email
            .as_deref()
            .map(|email| email.trim().to_lowercase())
            .filter(|email| !email.is_empty());
        conn.execute(
            "UPDATE apiKeys SET clientEmail=? WHERE id=?",
            params![email, id],
        )
        .db()?;
    }
    if let Some(new) = &rules.limits {
        let stored: Option<String> = conn
            .query_row(
                "SELECT tokenSaverSettings FROM apiKeys WHERE id=?",
                [id],
                |row| row.get(0),
            )
            .optional()
            .db()?
            .flatten();
        let mut extra = Map::new();
        extra.insert("tokenSaverSettings".into(), stored.into());
        let old = limits(&extra);
        write_limits_json(conn, id, new)?;
        // The native columns follow Busbar's, so a cleared limit is gone from both.
        if old.max_requests_per_minute.is_some() || new.max_requests_per_minute.is_some() {
            conn.execute(
                "UPDATE apiKeys SET rateLimitRPM=? WHERE id=?",
                params![new.max_requests_per_minute.unwrap_or(0), id],
            )
            .db()?;
        }
        match new.micros() {
            Some(micros) => {
                conn.execute(
                    "UPDATE apiKeys SET limitMicros=?, budgetPeriod=?, hardCutoff=1 WHERE id=?",
                    params![micros, new.budget_reset_period, id],
                )
                .db()?;
            }
            None if old.max_budget_usd.is_some() => {
                conn.execute("UPDATE apiKeys SET limitMicros=0 WHERE id=?", [id])
                    .db()?;
            }
            None => {}
        }
    }
    Ok(())
}

impl Repo {
    /// Creates a key together with its Busbar rules, so it never exists without them.
    pub fn create_api_key_with_rules(&self, p: CreateApiKeyParams, rules: &KeyRules) -> Result<()> {
        self.insert_api_key(p, Some(rules))
    }

    /// Writes Busbar's rule columns. A written access list replaces the native model list too:
    /// both are enforced, so a leftover one would keep restricting the key.
    pub fn set_api_key_rules(&self, id: &str, rules: &KeyRules) -> Result<()> {
        if rules.access.is_some() {
            self.set_allowed_models(id, &[])?;
        }
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            write_rules(&tx, id, rules)?;
            tx.commit().db()
        })
    }

    /// Writes a client's own token saver settings, keeping every other entry (`_limits` among
    /// them, which `changes` can never replace).
    pub fn merge_api_key_token_saver(&self, id: &str, changes: &Map<String, Value>) -> Result<()> {
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            let stored: Option<String> = tx
                .query_row("SELECT tokenSaverSettings FROM apiKeys WHERE id=?", [id], |row| row.get(0))
                .optional()
                .db()?
                .flatten();
            let mut settings: Map<String, Value> = stored
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or_default();
            settings.extend(
                changes.iter().filter(|(name, _)| *name != "_limits").map(|(k, v)| (k.clone(), v.clone())),
            );
            tx.execute(
                "UPDATE apiKeys SET tokenSaverSettings=? WHERE id=?",
                params![Value::Object(settings).to_string(), id],
            )
            .db()?;
            tx.commit().db()
        })
    }

    /// Rewrites Busbar's copy of the limits after a native edit, leaving the native columns.
    pub fn set_api_key_busbar_limits(&self, id: &str, limits: &KeyLimits) -> Result<()> {
        self.db().with(|conn| write_limits_json(conn, id, limits))
    }

    pub fn get_api_key_native_limits(&self, id: &str) -> Result<NativeLimits> {
        self.db().with(|conn| {
            conn.query_row(
                "SELECT rateLimitRPM, limitMicros, budgetPeriod, hardCutoff FROM apiKeys WHERE id=?",
                [id],
                |row| {
                    Ok(NativeLimits {
                        rate_limit_rpm: row.get::<_, Option<i64>>(0)?.unwrap_or(0),
                        limit_micros: row.get::<_, Option<i64>>(1)?.unwrap_or(0),
                        budget_period: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        hard_cutoff: row.get::<_, Option<i64>>(3)?.unwrap_or(0) != 0,
                    })
                },
            )
            .db()
        })
    }
}

/// Fills the native limit columns from Busbar's limits, so every reader of a key enforces them.
/// A native limit that is set wins.
pub(super) fn apply_limits(extra: &mut Map<String, Value>) {
    let limits = limits(extra);
    let unset = |extra: &Map<String, Value>, column: &str| {
        extra.get(column).and_then(Value::as_i64).unwrap_or(0) <= 0
    };
    if let Some(rpm) = limits.max_requests_per_minute
        && unset(extra, "rateLimitRPM")
    {
        extra.insert("rateLimitRPM".into(), rpm.into());
    }
    if let Some(micros) = limits.micros()
        && unset(extra, "limitMicros")
    {
        extra.insert("limitMicros".into(), micros.into());
        extra.insert("budgetPeriod".into(), limits.budget_reset_period.into());
        extra.insert("hardCutoff".into(), true.into());
    }
}

/// Which provider connections a client key may use: its own, and for a provider it has none of,
/// the operator's when the operator gave it models. Never another client's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientScope {
    pub key_id: String,
    /// The providers the key has a switched-on connection of its own for. There it uses only
    /// those, so a model outside its list can never land on an operator's connection.
    pub own_providers: std::collections::HashSet<String>,
    /// Whether the key reaches the operator's connections at all. A client without a model list
    /// was given nothing, so it does not.
    pub uses_operators: bool,
    /// The provider part (before the first `/`) of each model access list entry; `None` when the
    /// key's models are unrestricted. Only the no-auth virtual connection rule reads it.
    pub listed_providers: Option<Vec<String>>,
}

impl ClientScope {
    pub fn owns(&self, provider: &str) -> bool {
        self.own_providers.contains(super::canonical_provider(provider))
    }
}

impl ApiKey {
    /// The Busbar rule for which this key must be refused outright: a budget of zero, which
    /// no native limit can express (zero micros means "no limit" there).
    pub fn refused_rule(&self) -> Option<&'static str> {
        (self.busbar_limits().max_budget_usd == Some(0.0)).then_some("a budget of zero")
    }

    /// Whether Busbar narrowed this key in any way. Such a key is no dashboard credential.
    pub fn has_busbar_rule(&self) -> bool {
        let limits = self.busbar_limits();
        limits.max_budget_usd.is_some()
            || limits.max_requests_per_minute.is_some()
            || self.allowed_endpoints().is_some()
            || self.has_model_rule()
            || self.refused_rule().is_some()
    }

    /// Whether the key has a model list or a client account: the rules only routes that choose
    /// models can enforce.
    pub fn has_model_rule(&self) -> bool {
        self.model_access().is_some() || self.client_email().is_some()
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
        Some(normalize_allow_list(list.iter().filter_map(Value::as_str)))
    }

    pub fn busbar_limits(&self) -> KeyLimits {
        limits(&self.extra)
    }

    pub fn client_email(&self) -> Option<&str> {
        Some(text(&self.extra, "clientEmail")).filter(|email| !email.is_empty())
    }

    /// `allowedEndpoints` for the dashboard: empty is every endpoint, and a column the gate
    /// cannot read shows as Busbar's deny-all entry, never as empty.
    pub fn listed_endpoints(&self) -> Vec<String> {
        let column = text(&self.extra, "allowedEndpoints");
        if column.is_empty() {
            return Vec::new();
        }
        match serde_json::from_str::<Value>(column) {
            Ok(Value::Array(list)) => {
                normalize_allow_list(list.iter().filter_map(Value::as_str))
            }
            _ => vec!["__invalid__".to_owned()],
        }
    }

    /// The connections this key is confined to, given the providers it has its own for; `None`
    /// when it has neither a client account (`clientEmail`) nor a connection of its own. Requests
    /// take it from [`super::Repo::client_scope`].
    pub fn client_scope(&self, own_providers: std::collections::HashSet<String>) -> Option<ClientScope> {
        if self.client_email().is_none() && own_providers.is_empty() {
            return None;
        }
        let list = self.model_access();
        Some(ClientScope {
            key_id: self.id.clone(),
            own_providers,
            uses_operators: self.client_email().is_none() || list.is_some(),
            listed_providers: list.map(|list| {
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
        assert_eq!(restricted.client_scope(Default::default()), None);
        let own = restricted.client_scope(["claude".to_owned()].into()).unwrap();
        assert!(own.uses_operators && own.owns("claude") && !own.owns("openai"));
        let client = key(json!({"clientEmail": "a@example.com", "accessRestricted": 1, "accessAllow": "[\"oc/free\",\"openai/*\"]"}));
        assert!(client.has_busbar_rule());
        assert_eq!(client.refused_rule(), None);
        assert_eq!(
            client.client_scope(Default::default()).and_then(|scope| scope.listed_providers),
            Some(vec!["oc".to_owned(), "openai".to_owned()])
        );
        let open_client = key(json!({"clientEmail": "a@example.com"}));
        assert!(open_client.has_busbar_rule());
        let given_nothing = open_client.client_scope(Default::default()).unwrap();
        assert_eq!(given_nothing.listed_providers, None);
        assert!(!given_nothing.uses_operators);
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
