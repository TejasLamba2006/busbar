use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

use crate::ApiState;

#[derive(Deserialize, Default)]
struct PeriodQuery {
    period: Option<String>,
}
#[derive(Clone, Default)]
struct KeyInfo {
    id: String,
    name: String,
    display: String,
    active: bool,
}

pub(super) fn dashboard_routes() -> Router<ApiState> {
    Router::new().route("/api/usage/api-keys", get(usage_by_api_key))
}

async fn usage_by_api_key(
    State(state): State<ApiState>,
    Query(query): Query<PeriodQuery>,
) -> Response {
    super::blocking(move || usage_by_api_key_response(&state, &query)).await
}

fn usage_by_api_key_response(state: &ApiState, query: &PeriodQuery) -> Response {
    let raw = query.period.as_deref().unwrap_or("");
    let window = busbar_policy::analytics_range::resolve(raw, Utc::now());
    let period = window.label(raw).to_owned();
    let since = window
        .cutoff()
        .map(|cutoff| cutoff.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    let rows = match state
        .repo
        .get_usage_by_client_key_and_model_since(since.as_deref().unwrap_or(""))
    {
        Ok(rows) => rows,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":error.to_string()})),
            )
                .into_response();
        }
    };
    let api_keys = match state.repo.get_api_keys() {
        Ok(keys) => keys,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":error.to_string()})),
            )
                .into_response();
        }
    };
    let index = ClientKeyIndex::new(api_keys);
    let mut total = KeyUsage::default();
    let mut by_key = BTreeMap::<String, KeyUsage>::new();
    for row in &rows {
        // Only a masked key may leave the ledger; the Node version stored the caller's full key.
        let masked = if row.caller_key.is_empty() || row.caller_key.contains("***") {
            row.caller_key.clone()
        } else {
            mask_key(&row.caller_key)
        };
        let info = index.by_id.get(&row.api_key_id).or_else(|| {
            // A masked key without a client key column is the provider's, not the caller's.
            (!row.legacy || masked != row.caller_key)
                .then(|| index.lookup(&masked))
                .flatten()
        });
        let (group, key, name) = match info {
            Some(info) => {
                let name = [&info.name, &info.display, &masked]
                    .into_iter()
                    .find(|name| !name.is_empty())
                    .cloned()
                    .unwrap_or_default();
                (info.id.clone(), masked, name)
            }
            None if row.legacy => (String::new(), "***".to_owned(), "No client key".to_owned()),
            None => (format!("deleted {masked}"), masked, "Deleted key".to_owned()),
        };
        let usage = by_key.entry(group).or_insert_with(|| KeyUsage {
            key,
            name,
            info: info.cloned().unwrap_or_default(),
            ..KeyUsage::default()
        });
        usage.add(row);
        usage.models.push(json!({"provider":row.provider,"model":row.model,"requests":row.requests,"errors":row.errors,"promptTokens":row.prompt_tokens,"completionTokens":row.completion_tokens,"cachedTokens":row.cached_tokens,"cost":row.cost,"lastUsed":row.last_used}));
        total.add(row);
    }
    let mut keys: Vec<serde_json::Value> = by_key
        .into_values()
        .map(|usage| json!({"id":usage.info.id,"name":usage.name,"key":usage.key,"keyDisplay":usage.info.display,"active":usage.info.active,"requests":usage.requests,"errors":usage.errors,"promptTokens":usage.prompt,"completionTokens":usage.completion,"cachedTokens":usage.cached,"cost":usage.cost,"lastUsed":usage.last_used,"models":usage.models}))
        .collect();
    keys.sort_by(|a, b| {
        (b["promptTokens"].as_i64().unwrap_or_default()
            + b["completionTokens"].as_i64().unwrap_or_default())
        .cmp(
            &(a["promptTokens"].as_i64().unwrap_or_default()
                + a["completionTokens"].as_i64().unwrap_or_default()),
        )
        .then_with(|| b["requests"].as_i64().cmp(&a["requests"].as_i64()))
        .then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
    });
    Json(json!({"period":period,"keys":keys,"totals":{"requests":total.requests,"errors":total.errors,"promptTokens":total.prompt,"completionTokens":total.completion,"cachedTokens":total.cached,"cost":total.cost}})).into_response()
}

/// What one caller key spent, and on which provider models.
#[derive(Default)]
struct KeyUsage {
    key: String,
    name: String,
    info: KeyInfo,
    requests: i64,
    errors: i64,
    prompt: i64,
    completion: i64,
    cached: i64,
    cost: f64,
    last_used: String,
    models: Vec<serde_json::Value>,
}

impl KeyUsage {
    fn add(&mut self, row: &busbar_db::usage::UsageClientKeyModelRow) {
        self.requests += row.requests;
        self.errors += row.errors;
        self.prompt += row.prompt_tokens;
        self.completion += row.completion_tokens;
        self.cached += row.cached_tokens;
        self.cost += row.cost;
        if row.last_used > self.last_used {
            self.last_used.clone_from(&row.last_used);
        }
    }
}

/// Go `usageClientKeyIndex`: resolves the masked client key a ledger row carries to the key it
/// belongs to, first by exact mask and then by the last four characters when that is unambiguous.
pub(crate) struct ClientKeyIndex {
    by_id: BTreeMap<String, KeyInfo>,
    by_mask: BTreeMap<String, KeyInfo>,
    by_suffix: BTreeMap<String, KeyInfo>,
    ambiguous: BTreeSet<String>,
}

impl ClientKeyIndex {
    pub(crate) fn new(api_keys: Vec<busbar_db::repo::ApiKey>) -> Self {
        let mut index = Self {
            by_id: BTreeMap::new(),
            by_mask: BTreeMap::new(),
            by_suffix: BTreeMap::new(),
            ambiguous: BTreeSet::new(),
        };
        for key in api_keys {
            let display = key
                .key_display
                .clone()
                .unwrap_or_else(|| mask_key(&key.key));
            let info = KeyInfo {
                id: key.id,
                name: key.name.unwrap_or_default().trim().to_owned(),
                display: display.clone(),
                active: key.is_active == 1,
            };
            index.by_id.insert(info.id.clone(), info.clone());
            let stored_key_mask = mask_key(&key.key);
            if !stored_key_mask.is_empty() && stored_key_mask != "***" {
                index.by_mask.insert(stored_key_mask, info.clone());
            }
            let tail = key_tail(if busbar_db::repo::is_hashed_api_key(&key.key) {
                &display
            } else {
                &key.key
            });
            if !tail.is_empty() && !index.ambiguous.contains(&tail) {
                match index.by_suffix.entry(tail) {
                    std::collections::btree_map::Entry::Occupied(entry) => {
                        index.ambiguous.insert(entry.remove_entry().0);
                    }
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(info);
                    }
                }
            }
        }
        index
    }

    fn lookup(&self, client_key: &str) -> Option<&KeyInfo> {
        let tail = key_tail(client_key);
        self.by_mask.get(client_key).or_else(|| {
            if self.ambiguous.contains(&tail) {
                None
            } else {
                self.by_suffix.get(&tail)
            }
        })
    }

    /// The operator-chosen name of the key a ledger row belongs to, when one is set.
    pub(crate) fn name_of(&self, client_key: &str) -> Option<&str> {
        self.lookup(client_key)
            .map(|info| info.name.as_str())
            .filter(|name| !name.is_empty())
    }
}

fn mask_key(key: &str) -> String {
    let key = key.trim();
    if key.chars().count() <= 8 {
        return "***".into();
    }
    format!(
        "{}***{}",
        key.chars().take(8).collect::<String>(),
        key.chars()
            .rev()
            .take(4)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>()
    )
}
fn key_tail(key: &str) -> String {
    let key = key.trim();
    if key.is_empty() || key == "***" {
        return String::new();
    }
    key.chars()
        .rev()
        .take(4)
        .collect::<String>()
        .chars()
        .rev()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    #[tokio::test]
    async fn reports_named_key_and_keyless_spend() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = busbar_db::Db::open(dir.path().join("usage.sqlite")).expect("db");
        busbar_db::schema::ensure_core_schema(&db).expect("schema");
        let repo = std::sync::Arc::new(busbar_db::repo::Repo::new(db.clone()));
        let now = Utc::now().to_rfc3339();
        db.with(|conn| {
            conn.execute("INSERT INTO apiKeys(id,key,name,isActive,createdAt) VALUES('client-a','client-secret-tail','Alice',1,?)",[&now]).map_err(|error|busbar_core::Error::Db(error.to_string()))?;
            conn.execute("INSERT INTO usageHistory(timestamp,provider,model,clientKey,promptTokens,completionTokens,cost,status,tokens) VALUES(?,'openai','model','client-s***tail',20,5,0.25,'success','{\"cached_tokens\":4}')",[&now]).map_err(|error|busbar_core::Error::Db(error.to_string()))?;
            conn.execute("INSERT INTO usageHistory(timestamp,provider,model,clientKey,promptTokens,completionTokens,cost,status,tokens) VALUES(?,'openai','model','',10,2,0.1,'success','{}')",[&now]).map_err(|error|busbar_core::Error::Db(error.to_string()))?;
            Ok(())
        }).expect("seed");
        let auth = busbar_auth::AuthState {
            repo: repo.clone(),
            jwt_secret: std::sync::Arc::from("secret"),
            cli_token: std::sync::Arc::from("cli"),
            initial_password: None,
        };
        let chat_db = busbar_db::Db::open(dir.path().join("chat.sqlite")).expect("chat db");
        let chat_repo = std::sync::Arc::new(busbar_db::repo::Repo::new(chat_db.clone()));
        let state = crate::ApiState::from(crate::ApiParts {
            config: std::sync::Arc::new(busbar_core::config::Config::isolated()),
            db,
            repo,
            auth,
            http: reqwest::Client::new(),
            token_refresher: std::sync::Arc::new(busbar_auth::token_refresh::NoRefresher),
            process_runner: crate::system::process::default_runner(),
            chat: busbar_chat::ChatState::new(chat_db, chat_repo),
            console_log: crate::system::install_console_log(),
            shutdown: tokio::sync::broadcast::channel(1).0,
            draining: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
        let response = dashboard_routes()
            .with_state(state)
            .oneshot(
                Request::builder()
                    .uri("/api/usage/api-keys?period=all")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let payload: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .expect("payload");
        assert_eq!(payload["keys"].as_array().unwrap().len(), 2);
        assert_eq!(payload["keys"][0]["name"], "Alice");
        assert_eq!(payload["keys"][0]["cachedTokens"], 4);
        assert_eq!(payload["totals"]["requests"], 2);
        assert_eq!(payload["keys"][1]["name"], "No client key");
    }
}

#[cfg(test)]
mod go_tests {
    use chrono::SecondsFormat;
    use serde_json::{Value, json};

    use crate::{
        ApiState,
        admin::test_support::{call, test_state},
    };

    /// Go `writeUsageRow`: one ledger row for a client key.
    fn write_usage_row(
        state: &ApiState,
        client_key: &str,
        prompt: i64,
        completion: i64,
        cost: f64,
    ) {
        let stamp = chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        state
            .db
            .with(|conn| {
                conn.execute(
                    "INSERT INTO usageHistory (timestamp, provider, model, connectionId, apiKey, endpoint, promptTokens, completionTokens, cost, status, tokens, meta, clientKey) \
                     VALUES (?, 'prov', 'model', 'conn', 'upstream-key', '/v1/chat/completions', ?, ?, ?, 'ok', ?, '', ?)",
                    rusqlite::params![stamp, prompt, completion, cost, prompt + completion, client_key],
                )
                .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
                Ok(())
            })
            .expect("insert usage row");
    }

    async fn open_state() -> (tempfile::NamedTempFile, ApiState) {
        let (file, state) = test_state();
        state
            .repo
            .update_settings_raw(json!({"requireLogin": false}).as_object().unwrap())
            .unwrap();
        (file, state)
    }

    async fn create_key(state: &ApiState, name: &str) -> (String, String) {
        let (status, body) = call(
            state,
            "POST",
            "/api/keys",
            Some(&json!({"name": name}).to_string()),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        (
            body["id"].as_str().unwrap().to_owned(),
            body["key"].as_str().unwrap().to_owned(),
        )
    }

    async fn by_key(state: &ApiState) -> Value {
        let (status, body) = call(state, "GET", "/api/usage/api-keys?period=7d", None).await;
        assert_eq!(status, 200, "{body}");
        body
    }

    // go: internal/handlers/dashboard/usage_by_api_key_test.go::TestUsageByAPIKeyGroupsByTheCallerKey
    #[tokio::test]
    async fn usage_by_api_key_groups_by_the_caller_key() {
        let (_f, state) = open_state().await;
        let (_, first) = create_key(&state, "First Client").await;
        let (_, second) = create_key(&state, "Second Client").await;
        write_usage_row(
            &state,
            &busbar_chat::usage_log::mask_api_key(&first),
            120,
            30,
            0.01,
        );
        write_usage_row(
            &state,
            &busbar_chat::usage_log::mask_api_key(&second),
            40,
            10,
            0.002,
        );
        // A request that carried no client key still spent tokens, so it must not vanish from the totals.
        write_usage_row(&state, "", 5, 1, 0.0001);

        let body = by_key(&state).await;
        let keys = body["keys"].as_array().expect("keys");
        assert_eq!(keys.len(), 3, "two clients and the keyless row: {body}");
        // Ordered by spend, heaviest first.
        assert_eq!(keys[0]["promptTokens"], 120);
        assert_eq!(keys[0]["requests"], 1);
        assert_eq!(keys[0]["cost"], 0.01);
        assert_eq!(body["totals"]["promptTokens"], 165);
        assert_eq!(body["totals"]["requests"], 3);
        assert!(
            keys.iter().any(|k| k["name"] == "No client key"),
            "the keyless spend is missing from the rows: {body}"
        );
    }

    // go: internal/handlers/dashboard/usage_by_api_key_test.go::TestUsageByAPIKeyResolvesTheKeyName
    #[tokio::test]
    async fn usage_by_api_key_resolves_the_key_name() {
        let (_f, state) = open_state().await;
        let (id, plaintext) = create_key(&state, "Named Client").await;
        let masked = busbar_chat::usage_log::mask_api_key(&plaintext);
        write_usage_row(&state, &masked, 10, 2, 0.001);

        let body = by_key(&state).await;
        let keys = body["keys"].as_array().expect("keys");
        assert_eq!(keys.len(), 1, "{body}");
        assert_eq!(keys[0]["name"], "Named Client");
        assert_eq!(keys[0]["id"], id.as_str());
        assert_eq!(keys[0]["active"], true, "a key that exists and is enabled");
        assert_eq!(
            keys[0]["key"],
            masked.as_str(),
            "the row carries the masked form the ledger holds"
        );
    }

    /// One key is one row whatever wrote it: the Node version kept the caller's full key in the
    /// `apiKey` column, this version keeps the mask and the key's id.
    #[tokio::test]
    async fn usage_by_api_key_splits_one_key_by_provider_and_model() {
        let (_f, state) = open_state().await;
        let (id, plaintext) = create_key(&state, "Mallu").await;
        let masked = busbar_chat::usage_log::mask_api_key(&plaintext);
        let stamp = chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        for (provider, model, api_key, client_key, key_id, status) in [
            ("groq", "llama", "gsk_abcd***wxyz", masked.as_str(), id.as_str(), "ok"),
            ("claude", "opus", "sk-ant-a***wxyz", masked.as_str(), id.as_str(), "error"),
            ("groq", "llama", plaintext.as_str(), "", "", "ok"),
            ("groq", "llama", "gsk_abcd***wxyz", "", "", "ok"),
        ] {
            state
                .db
                .with(|conn| {
                    conn.execute(
                        "INSERT INTO usageHistory (timestamp, provider, model, apiKey, clientKey, apiKeyId, promptTokens, completionTokens, cost, status, tokens) VALUES (?, ?, ?, ?, ?, ?, 10, 1, 0.5, ?, '{}')",
                        rusqlite::params![stamp, provider, model, api_key, client_key, key_id, status],
                    )
                    .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
                    Ok(())
                })
                .expect("insert usage row");
        }
        let body = by_key(&state).await;
        assert!(!body.to_string().contains(&plaintext), "the full key must not leave the ledger");
        let keys = body["keys"].as_array().expect("keys");
        assert_eq!(keys.len(), 2, "one key and the keyless request: {body}");
        assert_eq!(keys[0]["name"], "Mallu");
        assert_eq!(keys[0]["requests"], 3);
        assert_eq!(keys[0]["errors"], 1);
        let on = |provider: &str| -> i64 {
            keys[0]["models"].as_array().expect("models").iter()
                .filter(|row| row["provider"] == provider)
                .filter_map(|row| row["requests"].as_i64())
                .sum()
        };
        assert_eq!((on("groq"), on("claude")), (2, 1));
        assert_eq!(keys[1]["name"], "No client key");
        assert_eq!(keys[1]["key"], "***");
    }

    // go: internal/handlers/dashboard/usage_by_api_key_test.go::TestUsageByAPIKeyEmptyWindow
    #[tokio::test]
    async fn usage_by_api_key_empty_window() {
        let (_f, state) = open_state().await;
        let body = by_key(&state).await;
        assert_eq!(body["keys"].as_array().map(Vec::len), Some(0), "{body}");
        assert!(
            !body["period"].as_str().unwrap_or_default().is_empty(),
            "the client needs to know which window it got"
        );
    }
}
