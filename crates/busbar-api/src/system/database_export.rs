use super::snapshot;
use crate::ApiState;
use axum::{
    Json, Router,
    extract::{ConnectInfo, Extension, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use busbar_db::SqlExt;
use rusqlite::{OptionalExtension, types::ValueRef};
use serde_json::{Map, Value, json};
use std::net::SocketAddr;

/// Settings the export leaves out; a restore keeps the live value when the file has none.
const SECRET_SETTINGS: [&str; 9] = ["password", "oidcClientSecret", "samlCert", "jwtSecret", "apiKey", "outboundProxyPassword", "tunnelCfApiToken", "tailscaleAuthKey", "ssoLoginOk"];
const SECTION_KEYS: [&str; 10] = ["settings", "providerConnections", "providerNodes", "proxyPools", "apiKeys", "combos", "modelAliases", "customModels", "mitmAlias", "pricing"];
// The columns a backup row holds beside the fields of its `data`.
const CONNECTION_COLUMNS: [&str; 9] = ["id", "provider", "authType", "name", "email", "priority", "isActive", "createdAt", "updatedAt"];
const NODE_COLUMNS: [&str; 17] = ["id", "type", "name", "createdAt", "updatedAt", "rpmLimit", "tpmLimit", "concurrencyLimit", "tokenQuota", "queueTimeoutMs", "upstreamTimeoutMs", "quotaResetId", "contractExpiresAt", "costLimitMicros", "costPeriod", "costAlertPct", "costHardCutoff"];
const POOL_COLUMNS: [&str; 5] = ["id", "isActive", "testStatus", "createdAt", "updatedAt"];
/// Connection columns that share a name with a field of `data` (the token's `expiresAt`) or hold
/// sealed credentials: they travel in their own object.
const CONNECTION_EXTRA: &str = "busbarColumns";
const CONNECTION_EXTRA_COLUMNS: [&str; 13] = ["lastUsedAt", "consecutiveUseCount", "expiresAt", "expiryType", "alertDays", "lastChecked", "note", "secretWrappedDEK", "secretCiphertext", "tokenWrappedDEK", "tokenCiphertext", "refreshWrappedDEK", "refreshCiphertext"];
const SEALED_COLUMNS: [&str; 6] = ["secretWrappedDEK", "secretCiphertext", "tokenWrappedDEK", "tokenCiphertext", "refreshWrappedDEK", "refreshCiphertext"];

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route(
        "/api/settings/database",
        get(export_database).post(import_database),
    )
}

async fn export_database(
    State(state): State<ApiState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: axum::http::HeaderMap,
    uri: axum::http::Uri,
) -> Response {
    // The owner's session, the CLI token or the password. Never the peer address: tunnels and
    // same-host proxies are loopback too.
    if !owner_credential(&state, &headers).await {
        let password = headers
            .get("x-9r-password")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        let peer = peer.map(|Extension(ConnectInfo(peer))| peer);
        if let Err(refusal) = busbar_auth::password_proof(&state.auth, peer, &headers, password).await {
            return refusal;
        }
    }
    let mut output = match export_payload(&state).await {
        Ok(value) => value,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":"Failed to export database"})),
            )
                .into_response();
        }
    };
    let (sections, providers) = match uri.query().filter(|query| query.split('&').any(|item| item.starts_with("scope=") || item.starts_with("provider=") || item == "scope" || item == "provider")).map(parse_export_scope).transpose() {
        Ok(Some(scope)) => scope,
        Ok(None) => (None, None),
        Err(()) => return (StatusCode::BAD_REQUEST, Json(json!({"error":"invalid database export scope"}))).into_response(),
    };
    if sections.is_some() {
        let sections = sections.unwrap_or_default();
        let allowed: &[&str] = &["settings", "providers", "apiKeys", "combos", "proxyPools"];
        if sections.is_empty() || sections.iter().any(|section| !allowed.contains(&section.as_str())) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"invalid database export scope"})),
            )
                .into_response();
        }
        let root = output.as_object_mut().expect("backup JSON object");
        let mut selected = Map::new();
        for section in &sections {
            let keys: &[&str] = match section.as_str() {
                "settings" => &["settings", "modelAliases", "customModels", "mitmAlias", "pricing"],
                "providers" => &["providerConnections", "providerNodes"],
                "apiKeys" => &["apiKeys", "modelGroups"],
                "combos" => &["combos"],
                "proxyPools" => &["proxyPools"],
                _ => &[],
            };
            for key in keys {
                if let Some(value) = root.remove(*key) {
                    selected.insert((*key).to_owned(), value);
                }
            }
        }
        if let Some(providers) = &providers {
            for (key, owner_key) in [("providerConnections", "provider"), ("providerNodes", "id")] {
                if let Some(Value::Array(rows)) = selected.get_mut(key) {
                    rows.retain(|row| row.get(owner_key).and_then(Value::as_str).is_some_and(|owner| providers.iter().any(|provider| provider == owner)));
                }
            }
        }
        let mut scope = Map::new();
        scope.insert("sections".into(), json!(sections));
        if let Some(providers) = providers {
            scope.insert("providers".into(), json!(providers));
        }
        selected.insert("scope".into(), Value::Object(scope));
        output = Value::Object(selected);
    }
    export_response(output)
}

fn export_response(output: Value) -> Response {
    let body = match serde_json::to_vec_pretty(&output) {
        Ok(body) => body,
        Err(_) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":"Failed to export database"}))).into_response(),
    };
    let mut response = (StatusCode::OK, body).into_response();
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    let date = chrono::Utc::now().format("%Y-%m-%d");
    response.headers_mut().insert(header::CONTENT_DISPOSITION, HeaderValue::from_str(&format!("attachment; filename=\"busbar-backup-{date}.json\"")).expect("valid header"));
    response
}

type ExportScope = (Option<Vec<String>>, Option<Vec<String>>);

fn parse_export_scope(query: &str) -> Result<ExportScope, ()> {
    if !valid_percent_encoding(query) { return Err(()); }
    let mut sections = None::<Vec<String>>;
    let mut providers = None::<Vec<String>>;
    let mut seen_scope = false;
    let mut seen_provider = false;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "scope" if !seen_scope => { seen_scope = true; sections = Some(value.split(',').map(|part| part.trim().to_owned()).collect()); }
            "provider" if !seen_provider => { seen_provider = true; providers = Some(value.split(',').map(|part| part.trim().to_owned()).collect()); }
            "scope" | "provider" => return Err(()),
            _ => {}
        }
    }
    if sections.as_ref().is_some_and(|items| items.is_empty()) || providers.as_ref().is_some_and(|items| items.is_empty() || items.iter().any(|item| item.trim().is_empty())) { return Err(()); }
    if sections.is_none() && providers.is_some() { sections = Some(vec!["providers".to_owned()]); }
    Ok((sections, providers))
}

fn valid_percent_encoding(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() || !bytes[index + 1].is_ascii_hexdigit() || !bytes[index + 2].is_ascii_hexdigit() { return false; }
            index += 3;
        } else { index += 1; }
    }
    true
}

/// Export contains credentials; callers must not log it or send it anywhere but a 0600 file or an authenticated admin.
pub async fn export_payload(state: &ApiState) -> Result<Value, String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || db.with(|conn| {
        // A read-only export must not hold the write lock while it runs.
        let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Deferred).db()?;
        let mut settings: Map<String,Value> = tx.query_row("SELECT data FROM settings WHERE id=1",[],|r|r.get::<_,String>(0)).optional().db()?.and_then(|raw|serde_json::from_str(&raw).ok()).unwrap_or_default();
        for key in SECRET_SETTINGS.into_iter().chain(["audit_chain_key"]) { settings.remove(key); }
        let mut provider_connections=rows(&tx,"SELECT * FROM providerConnections ORDER BY id")?;
        for row in &mut provider_connections {
            let extra = CONNECTION_EXTRA_COLUMNS.iter().filter_map(|column| row.remove(*column).map(|value| ((*column).to_owned(), value))).collect::<Map<_, _>>();
            merge_data(row,&CONNECTION_COLUMNS); normalize_bool(row, "isActive");
            row.insert(CONNECTION_EXTRA.into(), Value::Object(extra));
        }
        let mut provider_nodes=rows(&tx,"SELECT * FROM providerNodes ORDER BY id")?;
        for row in &mut provider_nodes { merge_data(row,&NODE_COLUMNS); }
        let mut proxy_pools=rows(&tx,"SELECT * FROM proxyPools ORDER BY id")?;
        for row in &mut proxy_pools { merge_data(row,&POOL_COLUMNS); normalize_bool(row, "isActive"); }
        let mut api_keys=rows(&tx,"SELECT * FROM apiKeys ORDER BY createdAt DESC")?;
        let access=rows(&tx,"SELECT api_key_id,model FROM api_key_model_access ORDER BY api_key_id,model")?;
        let mut allowlists=std::collections::BTreeMap::<String,Vec<String>>::new();
        for row in access { if let (Some(key),Some(model))=(row.get("api_key_id").and_then(Value::as_str),row.get("model").and_then(Value::as_str)){allowlists.entry(key.to_owned()).or_default().push(model.to_owned());} }
        for key in &mut api_keys {
            normalize_bool(key, "isActive");
            let models = key.get("id").and_then(Value::as_str).and_then(|id| allowlists.get(id)).cloned().unwrap_or_default();
            let expressible = models.iter().all(|model| !model.contains('*') && !(model.trim().len() >= 2 && (model.trim().starts_with('!') || model.trim().starts_with('-')) && !model.trim()[1..].trim().is_empty()));
            let restricted = allowlists.get(key.get("id").and_then(Value::as_str).unwrap_or_default()).is_some_and(|stored| !stored.is_empty());
            let allow = if restricted && expressible { models.clone() } else { Vec::new() };
            key.insert("allowedModels".into(), json!(models));
            // Busbar's own columns, in the form its import accepts.
            let busbar = busbar_allowlist(key);
            let access = match &busbar {
                Some(allow) => json!({"restricted": true, "allow": allow}),
                None => json!({"restricted": restricted, "allow": allow}),
            };
            key.insert("access".into(), access);
            match key.remove("allowedEndpoints") {
                Some(Value::String(raw)) if !raw.is_empty() => {
                    let list = serde_json::from_str::<Vec<String>>(&raw).unwrap_or_else(|_| vec!["__invalid__".into()]);
                    key.insert("allowedEndpoints".into(), json!(list));
                }
                // Stated, so that a restore clears a list the live key has.
                _ => { key.insert("allowedEndpoints".into(), Value::Null); }
            }
        }
        let model_groups=rows(&tx,"SELECT name,models,created_at,updated_at FROM model_access_groups ORDER BY name")?;
        let mut combos=rows(&tx,"SELECT * FROM combos ORDER BY createdAt")?;
        for combo in &mut combos { for key in ["models","matchRules"] { if let Some(raw)=combo.get(key).and_then(Value::as_str){combo.insert(key.into(),serde_json::from_str(raw).unwrap_or_else(|_|json!([])));} } }
        let mut model_aliases=Map::new();let mut custom_models=Vec::new();let mut mitm_alias=Map::new();let mut pricing=Map::new();
        let mut query=tx.prepare("SELECT scope,key,value FROM kv WHERE scope IN ('modelAliases','customModels','mitmAlias','pricing') ORDER BY scope,key").db()?;
        for row in query.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).db()? {let(scope,key,raw)=row.db()?;let value=serde_json::from_str(&raw).unwrap_or(Value::String(raw));match scope.as_str(){"modelAliases"=>{model_aliases.insert(key,value);},"customModels"=>custom_models.push(value),"mitmAlias"=>{mitm_alias.insert(key,value);},"pricing"=>{pricing.insert(key,value);},_=>{}}}
        drop(query);
        tx.commit().db()?;
        Ok(json!({"settings":settings,"providerConnections":provider_connections,"providerNodes":provider_nodes,"proxyPools":proxy_pools,"apiKeys":api_keys,"combos":combos,"modelAliases":model_aliases,"customModels":custom_models,"mitmAlias":mitm_alias,"pricing":pricing,"modelGroups":model_groups}))
    }))
    .await
    .map_err(|_| "database export worker failed".to_owned())?
    .map_err(|error| error.to_string())
}

/// Go `RunAutoBackupPass`: one daily-snapshot attempt, the body of the registry job `auto_backup`.
/// A pass with the feature off, or with today's snapshot already written, is a no-op reporting zero
/// records, so a gateway that restarts every hour does not stack one snapshot per restart.
pub async fn auto_backup_pass(state: &ApiState) -> Result<usize, String> {
    let Ok(settings) = state.chat.settings() else {
        return Ok(0);
    };
    if !settings.auto_backup_enabled {
        return Ok(0);
    }
    let directory = state.config.data_dir.join("backups");
    // Go `defaultAutoBackupKeep`: no (or a non-positive) retention means the daily default of 7.
    let keep = usize::try_from(settings.auto_backup_keep).ok().filter(|keep| *keep > 0).unwrap_or(7);
    let today = chrono::Utc::now().format("busbar-daily-%Y%m%d").to_string();
    let exists = tokio::task::spawn_blocking({
        let directory = directory.clone();
        move || std::fs::read_dir(directory).map(|files| files.filter_map(Result::ok).any(|file| file.file_name().to_string_lossy().starts_with(&today) && snapshot::is_complete(&file.path()))).unwrap_or(false)
    })
    .await
    .map_err(|error| error.to_string())?;
    if exists {
        return Ok(0);
    }
    // Go `writeSnapshot`: the export and the write wait for any import holding the snapshot lock.
    let _guard = snapshot::LOCK.lock().await;
    let written = async {
        let payload = export_payload(state).await?;
        tokio::task::spawn_blocking(move || snapshot::write_snapshot(&directory, "busbar-daily-", &payload, keep))
            .await
            .map_err(|error| error.to_string())?
    }
    .await;
    if let Err(error) = &written {
        tracing::warn!(tag = "dashboard", %error, "daily snapshot failed");
    }
    written.map(|_| 1)
}

/// The owner's session or the CLI token.
async fn owner_credential(state: &ApiState, headers: &axum::http::HeaderMap) -> bool {
    headers
        .get(busbar_auth::CLI_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|token| busbar_auth::valid_cli_token(token, &state.auth.cli_token))
        || busbar_auth::current_session(headers.clone(), &state.auth).await
}

async fn import_database(
    State(state): State<ApiState>,
    request: axum::extract::Request,
) -> Response {
    let owner = owner_credential(&state, request.headers()).await;
    let query = request.uri().query().unwrap_or_default();
    let dry_run = url::form_urlencoded::parse(query.as_bytes()).any(|(key, value)| key == "dryRun" && matches!(value.as_ref(), "1" | "true" | "yes"));
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|peer| peer.0);
    let headers = request.headers().clone();
    let bytes = match axum::body::to_bytes(request.into_body(), 64 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"failed to read body"})),
            )
                .into_response();
        }
    };
    // Go: archives downloaded before the JSON-only export (PK\x03\x04 header) must still restore.
    let zipped = bytes.starts_with(b"PK\x03\x04");
    let bytes = if zipped {
        let archive = bytes.clone();
        match tokio::task::spawn_blocking(move || zip_json(&archive)).await {
            Ok(Ok(json)) => axum::body::Bytes::from(json),
            Ok(Err(message)) => return (StatusCode::BAD_REQUEST, Json(json!({"error":message}))).into_response(),
            Err(_) => return (StatusCode::BAD_REQUEST, Json(json!({"error":"Invalid zip archive"}))).into_response(),
        }
    } else {
        bytes
    };
    let payload = match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(payload)) => Some(payload),
        _ => None,
    };
    let Some(mut payload) = payload else {
        let message = if zipped { "Invalid database payload inside zip" } else { "Invalid database payload" };
        return (StatusCode::BAD_REQUEST, Json(json!({"error":message}))).into_response();
    };
    if let Some(Value::Object(mut scope)) = payload.get("scope").cloned()
        && scope.get("sections").is_none()
        && scope.get("providers").is_some()
    {
        scope.insert("sections".into(), json!(["providers"]));
        payload.insert("scope".into(), Value::Object(scope));
    }
    let scope_value = payload.get("scope").cloned();
    let providers = match scope_value
        .as_ref()
        .and_then(|value| value.get("providers"))
    {
        Some(value) => {
            let Some(providers) = value.as_array() else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error":"invalid database provider scope"})),
                )
                    .into_response();
            };
            let Some(providers) = providers.iter().map(Value::as_str).collect::<Option<Vec<_>>>() else {
                return (StatusCode::BAD_REQUEST, Json(json!({"error":"invalid database provider scope"}))).into_response();
            };
            let providers = providers.into_iter().map(str::to_owned).collect::<Vec<_>>();
            if providers.is_empty() || providers.iter().any(|provider| provider.trim().is_empty()) {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error":"invalid database provider scope"})),
                )
                    .into_response();
            }
            Some(providers)
        }
        None => None,
    };
    let _sections = match scope_value {
        Some(value) => {
            let sections = match value.get("sections") {
                Some(value) => {
                    let Some(sections) = value.as_array() else {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error":"invalid database import scope"})),
                        )
                            .into_response();
                    };
                    let Some(sections) = sections.iter().map(Value::as_str).collect::<Option<Vec<_>>>() else {
                        return (StatusCode::BAD_REQUEST, Json(json!({"error":"invalid database import scope"}))).into_response();
                    };
                    sections.into_iter().map(str::to_owned).collect::<Vec<_>>()
                }
                None if providers.is_some() => vec!["providers".to_owned()],
                None => {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error":"invalid database import scope"})),
                    )
                        .into_response();
                }
            };
            if sections.is_empty()
                || (providers.is_some() && !sections.iter().any(|section| section == "providers"))
                || sections.iter().any(|section| {
                    !["settings", "providers", "apiKeys", "combos", "proxyPools"]
                        .iter()
                        .any(|allowed| allowed == section)
                })
            {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"error":"invalid database import scope"})),
                )
                    .into_response();
            }
            Some(sections)
        }
        None => None,
    };
    let password = payload
        .remove("password")
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default();
    let header_password = headers
        .get("x-9r-password")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    if !owner {
        let password = if password.is_empty() { &header_password } else { &password };
        if let Err(refusal) = busbar_auth::password_proof(&state.auth, peer, &headers, password).await {
            return refusal;
        }
    }
    if !validate_scope_payload(&payload) {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"invalid scoped database payload"}))).into_response();
    }
    // Go `payloadKeysInScope`: a scoped restore drops every key its sections do not own.
    retain_scoped_keys(&mut payload);
    // Both refusals come before anything is written or deleted.
    if !SECTION_KEYS.iter().any(|key| carries(&payload, key)) {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"This file is not a database backup: it has none of the backup sections. Nothing was changed."}))).into_response();
    }
    let vault = state.repo.vault().filter(|vault| vault.enabled());
    if !sealed_rows_open(&payload, vault.as_deref()) {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"This backup holds credentials sealed with a master key this server does not have. Set ROUTER_MASTER_KEY to the key of the server that made the backup, then restore. Nothing was changed."}))).into_response();
    }
    let mut report = import_report(&payload);
    report.insert("warnings".into(), Value::Array(header_limit_warnings(&payload)));
    // Go `importDatabase`: a real import serializes behind the snapshot lock and takes a safety
    // snapshot first; a dry run walks the identical transaction and rolls it back instead.
    let _snapshot_guard = if dry_run { None } else { Some(snapshot::LOCK.lock().await) };
    if !dry_run {
        let snapshot_payload = match export_payload(&state).await {
            Ok(payload) => payload,
            Err(_) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error":"Failed to write safety snapshot"})),
                )
                    .into_response();
            }
        };
        let directory = state.config.data_dir.join("backups");
        let snapshot_result = tokio::task::spawn_blocking(move || {
            snapshot::write_snapshot(&directory, "busbar-safety-", &snapshot_payload, 3)
        })
        .await;
        if !matches!(snapshot_result, Ok(Ok(_))) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":"Failed to write safety snapshot"})),
            )
                .into_response();
        }
    }
    let db = state.db.clone();
    let repo = state.repo.clone();
    let result=tokio::task::spawn_blocking(move||db.with(|conn|{
        let tx=conn.unchecked_transaction().db()?;let live:String=tx.query_row("SELECT data FROM settings WHERE id=1",[],|row|row.get(0)).optional().db()?.unwrap_or_else(||"{}".into());let live:Map<String,Value>=serde_json::from_str(&live).unwrap_or_default();
        let scope = payload.remove("scope");
        let sections = scope.as_ref().and_then(|scope| scope.get("sections")).and_then(Value::as_array).map(|values| values.iter().filter_map(Value::as_str).collect::<Vec<_>>()).or_else(|| providers.as_ref().map(|_| vec!["providers"]));
        let selected = |section: &str| sections.as_ref().is_none_or(|sections| sections.contains(&section));
        // A restore replaces only what the file carries: an absent section keeps its live rows.
        let wipe_connections = selected("providers") && carries(&payload, "providerConnections");
        let wipe_nodes = selected("providers") && carries(&payload, "providerNodes");
        let wipe_keys = selected("apiKeys") && carries(&payload, "apiKeys");
        let wipe_combos = selected("combos") && carries(&payload, "combos");
        let wipe_pools = selected("proxyPools") && carries(&payload, "proxyPools");
        let wipe_settings = selected("settings") && carries(&payload, "settings");
        // Go: a payload without `modelGroups` predates groups and leaves the target's alone.
        let restore_groups = payload.contains_key("modelGroups");
        let live_connections = rows_by_id(&tx, "providerConnections")?;
        let live_nodes = rows_by_id(&tx, "providerNodes")?;
        let live_combos = rows_by_id(&tx, "combos")?;
        let live_rules = live_key_rules(&tx)?;
        let mut warnings: Vec<Value> = Vec::new();
        if wipe_connections{if let Some(providers)=providers.as_ref(){for provider in providers{tx.execute("DELETE FROM providerConnections WHERE provider=?",[provider]).db()?;}}else{tx.execute("DELETE FROM providerConnections",[]).db()?;}}
        if wipe_nodes{if let Some(providers)=providers.as_ref(){for provider in providers{tx.execute("DELETE FROM providerNodes WHERE id=?",[provider]).db()?;}}else{tx.execute("DELETE FROM providerNodes",[]).db()?;}}
        if wipe_keys{tx.execute("DELETE FROM api_key_model_access",[]).db()?;tx.execute("DELETE FROM apiKeys",[]).db()?;if restore_groups{tx.execute("DELETE FROM model_access_groups",[]).db()?;}}
        if wipe_combos{tx.execute("DELETE FROM combos",[]).db()?;}
        if wipe_pools{tx.execute("DELETE FROM proxyPools",[]).db()?;}
        if wipe_settings {
            let mut settings = payload.remove("settings").and_then(|value| value.as_object().cloned()).unwrap_or_default();
            for key in SECRET_SETTINGS {
                if settings.get(key).and_then(Value::as_str).is_none_or(str::is_empty) && let Some(value) = live.get(key) {
                    settings.insert(key.into(), value.clone());
                }
            }
            // Another installation's key would make this one's audit log fail its check.
            match live.get("audit_chain_key") { Some(key) => settings.insert("audit_chain_key".into(), key.clone()), None => settings.remove("audit_chain_key") };
            tx.execute("INSERT INTO settings(id,data) VALUES(1,?) ON CONFLICT(id) DO UPDATE SET data=excluded.data",[serde_json::to_string(&settings)?]).db()?;
        }
        if wipe_connections {
            let rows = keep_live_credentials(payload.remove("providerConnections"), &live_connections);
            match providers.as_ref() {
                Some(providers) => restore_provider_rows(&tx, "providerConnections", rows, providers)?,
                None => restore_rows(&tx, "providerConnections", rows)?,
            }
        }
        if wipe_nodes {
            let rows = keep_live_columns(payload.remove("providerNodes"), &live_nodes, &["upstreamTimeoutMs"]);
            match providers.as_ref() {
                Some(providers) => restore_provider_rows(&tx, "providerNodes", rows, providers)?,
                None => restore_rows(&tx, "providerNodes", rows)?,
            }
        }
        if wipe_pools{restore_rows(&tx,"proxyPools",payload.remove("proxyPools"))?;}
        if wipe_keys {
            let exported_model_groups = payload.remove("modelGroups");
            let mut unknown_clients = Vec::new();
            let columns = table_columns(&tx, "apiKeys")?;
            for key in payload.remove("apiKeys").and_then(|value| value.as_array().cloned()).unwrap_or_default() {
                let Some(mut key) = key.as_object().cloned() else { continue };
                // Go: a row without a string id is skipped, not inserted.
                if !key.get("id").and_then(Value::as_str).is_some_and(|id| !id.is_empty()) { continue; }
                // An older file lacks columns: the live key keeps its own. The rule columns are settled below.
                if let Some(live) = live_rules.find(&key) {
                    for (column, value) in live {
                        if !RULE_COLUMNS.contains(&column.as_str()) && !key.contains_key(column) {
                            key.insert(column.clone(), value.clone());
                        }
                    }
                }
                let now = now_iso();
                string_default(&mut key, "createdAt", Some(now.as_str()));
                key.insert("isActive".into(), json!(bool_value(key.get("isActive"))));
                key.insert("hardCutoff".into(), json!(bool_to_int(key.get("hardCutoff"))));
                for column in ["rateLimitRPM", "rateLimitTPM", "rateLimitConcurrency", "tokenQuota", "queueTimeoutMs", "limitMicros", "limitTokens", "alertPct"] {
                    int_default(&mut key, column);
                }
                string_default(&mut key, "budgetPeriod", Some(""));
                let (models, busbar) = import_access(&key);
                // A raw column the file carries goes back as it is; a key without a list gets none.
                let carries_access = carries_access(&key);
                if let Some(allow) = busbar {
                    key.insert("accessRestricted".into(), json!(1));
                    key.insert("accessAllow".into(), json!(json!(allow).to_string()));
                }
                for column in ["allowedEndpoints", "tokenSaverSettings"] {
                    match key.get(column) {
                        Some(value @ (Value::Array(_) | Value::Object(_))) => {
                            let text = value.to_string();
                            key.insert(column.into(), json!(text));
                        }
                        Some(Value::String(_) | Value::Null) | None => {}
                        Some(_) => { key.remove(column); }
                    }
                }
                // Only Busbar's own files have an endpoint list.
                let busbar_file = key.contains_key("allowedEndpoints");
                keep_live_rules(&mut key, &live_rules, carries_access);
                if !key.contains_key("clientEmail") {
                    unknown_clients.push((key["id"].as_str().unwrap_or_default().to_owned(), busbar_file));
                }
                let fields = columns.iter().map(String::as_str).filter(|column| key.contains_key(*column)).collect::<Vec<_>>();
                if fields.is_empty() { continue; }
                let sql = format!("INSERT OR REPLACE INTO apiKeys (\"{}\") VALUES ({})", fields.join("\",\""), vec!["?"; fields.len()].join(","));
                let values = fields.iter().map(|field| sql_value(key.get(*field))).collect::<Vec<_>>();
                tx.execute(&sql, rusqlite::params_from_iter(values)).db()?;
                let id = key.get("id").and_then(Value::as_str).unwrap_or_default();
                // Backups carry no plans: a key whose plan is not here runs without its limits.
                if let Some(plan) = key.get("planId").and_then(Value::as_str).filter(|plan| !plan.is_empty())
                    && !tx.query_row("SELECT EXISTS(SELECT 1 FROM plans WHERE id=?)", [plan], |row| row.get::<_, bool>(0)).db()?
                {
                    warnings.push(json!({"code": "key_plan_missing", "keyId": id, "reason": "the key's plan does not exist on this server, so its limits do not apply; check it"}));
                }
                for model in models {
                    tx.execute("INSERT OR IGNORE INTO api_key_model_access(api_key_id,model,created_at) VALUES(?,?,?)", rusqlite::params![id,model,key.get("createdAt").and_then(Value::as_str).unwrap_or_default()]).db()?;
                }
            }
            warnings.extend(settle_unknown_clients(&tx, &unknown_clients).db()?);
            restore_model_groups(&tx, exported_model_groups)?;
        }
        if wipe_combos{restore_rows(&tx,"combos",keep_live_columns(payload.remove("combos"),&live_combos,&["matchRules","customPrompt","fallbackStatusCodes"]))?;}
        if selected("settings") {
            for scope in ["modelAliases", "customModels", "mitmAlias", "pricing"] {
                if !carries(&payload, scope) { continue; }
                tx.execute("DELETE FROM kv WHERE scope=?", [scope]).db()?;
                let rows = match payload.remove(scope) {
                    Some(Value::Object(map)) => map.into_iter().collect::<Vec<_>>(),
                    Some(Value::Array(rows)) => rows.into_iter().filter(|value| value.is_object()).map(|value| (custom_model_key(&value), value)).collect(),
                    _ => Vec::new(),
                };
                for (key, value) in rows {
                    tx.execute("INSERT OR REPLACE INTO kv(scope,key,value) VALUES(?,?,?)", rusqlite::params![scope, key, serde_json::to_string(&value)?]).db()?;
                }
            }
        }
        if dry_run { return Ok(warnings); } // dropping `tx` rolls the whole restore back
        tx.commit().db()?;repo.invalidate_custom_model_extra_body();repo.reload_runtime_state();Ok(warnings)})).await;
    let Ok(Ok(restore_warnings)) = result else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"database restore failed"})),
        )
            .into_response();
    };
    if !dry_run {
        // The restore replaced keys and their rules; a cached row must not outlive it.
        busbar_auth::invalidate_all_api_keys();
    }
    if !dry_run {
        let mut answer = json!({"success":true});
        if !restore_warnings.is_empty() {
            answer["warnings"] = Value::Array(restore_warnings);
        }
        return (StatusCode::OK, Json(answer)).into_response();
    }
    if let Some(Value::Array(warnings)) = report.get_mut("warnings") {
        warnings.extend(restore_warnings);
    }
    report.insert("success".into(), json!(true));
    report.insert("dryRun".into(), json!(true));
    (StatusCode::OK, Json(Value::Object(report))).into_response()
}


/// The Busbar rule columns of `apiKeys`: model list (two columns), endpoint list, client account
/// and limits.
const RULE_COLUMNS: [&str; 5] = [
    "accessRestricted",
    "accessAllow",
    "allowedEndpoints",
    "clientEmail",
    "tokenSaverSettings",
];

/// The live `apiKeys` rows, by key id and by key string, read before a restore deletes them.
#[derive(Default)]
struct LiveKeyRules {
    by_id: LiveRows,
    by_key: LiveRows,
}

impl LiveKeyRules {
    fn find(&self, key: &Map<String, Value>) -> Option<&Map<String, Value>> {
        let text = |column: &str| key.get(column).and_then(Value::as_str).unwrap_or_default();
        self.by_id.get(text("id")).or_else(|| self.by_key.get(text("key")))
    }
}

fn live_key_rules(conn: &rusqlite::Connection) -> busbar_core::Result<LiveKeyRules> {
    let by_id = rows_by_id(conn, "apiKeys")?;
    let by_key = by_id
        .values()
        .filter_map(|row| Some((row.get("key")?.as_str()?.to_owned(), row.clone())))
        .collect();
    Ok(LiveKeyRules { by_id, by_key })
}

type LiveRows = std::collections::HashMap<String, Map<String, Value>>;

fn rows_by_id(conn: &rusqlite::Connection, table: &str) -> busbar_core::Result<LiveRows> {
    Ok(rows(conn, &format!("SELECT * FROM {table}"))?
        .into_iter()
        .filter_map(|row| {
            let id = row.get("id")?.as_str()?.to_owned();
            Some((id, row))
        })
        .collect())
}

/// A row the file carries without one of `columns` keeps it from the live row of the same id.
fn keep_live_columns(rows: Option<Value>, live: &LiveRows, columns: &[&str]) -> Option<Value> {
    let mut rows = rows?;
    for row in rows.as_array_mut().into_iter().flatten().filter_map(Value::as_object_mut) {
        let Some(live) = row.get("id").and_then(Value::as_str).and_then(|id| live.get(id)) else { continue };
        for column in columns {
            if !row.contains_key(*column) && let Some(value) = live.get(*column) {
                row.insert((*column).to_owned(), value.clone());
            }
        }
    }
    Some(rows)
}

/// A file from before the extra connection columns keeps the live ones. The sealed credentials
/// are kept only when the file has no readable ones, which they would otherwise override.
fn keep_live_credentials(rows: Option<Value>, live: &LiveRows) -> Option<Value> {
    let mut rows = rows?;
    for row in rows.as_array_mut().into_iter().flatten().filter_map(Value::as_object_mut) {
        if row.contains_key(CONNECTION_EXTRA) {
            continue;
        }
        let Some(live) = row.get("id").and_then(Value::as_str).and_then(|id| live.get(id)) else { continue };
        let readable = match row.get("data").and_then(Value::as_str) {
            Some(data) => busbar_db::repo::has_secrets(data),
            None => serde_json::to_string(row).is_ok_and(|data| busbar_db::repo::has_secrets(&data)),
        };
        let extra = CONNECTION_EXTRA_COLUMNS
            .iter()
            .filter(|column| !readable || !SEALED_COLUMNS.contains(column))
            .filter_map(|column| live.get(*column).map(|value| ((*column).to_owned(), value.clone())))
            .collect::<Map<_, _>>();
        row.insert(CONNECTION_EXTRA.into(), Value::Object(extra));
    }
    Some(rows)
}

/// Whether every sealed credential in the file opens with this server's master key.
fn sealed_rows_open(payload: &Map<String, Value>, vault: Option<&dyn busbar_db::repo::Vault>) -> bool {
    payload.get("providerConnections").and_then(Value::as_array).into_iter().flatten().all(|row| {
        SEALED_COLUMNS.chunks(2).all(|pair| {
            let text = |column: &str| row[CONNECTION_EXTRA][column].as_str().unwrap_or_default();
            let (wrapped, ciphertext) = (text(pair[0]), text(pair[1]));
            ciphertext.is_empty() || vault.is_some_and(|vault| vault.open(wrapped, ciphertext).is_ok())
        })
    })
}

/// Whether the file carries the section `key` in a shape a restore reads.
fn carries(payload: &Map<String, Value>, key: &str) -> bool {
    payload.get(key).is_some_and(|value| match key {
        "settings" => value.is_object(),
        "modelAliases" | "customModels" | "mitmAlias" | "pricing" => value.is_object() || value.is_array(),
        _ => value.is_array(),
    })
}

fn table_columns(conn: &rusqlite::Connection, table: &str) -> busbar_core::Result<Vec<String>> {
    let mut statement = conn
        .prepare(&format!("PRAGMA table_info(\"{table}\")"))
        .map_err(|e| busbar_core::Error::Db(e.to_string()))?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| busbar_core::Error::Db(e.to_string()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| busbar_core::Error::Db(e.to_string()))?;
    Ok(columns)
}

/// A backup that does not carry a rule column (a Busbar `exportDb` has no `clientEmail` or
/// `tokenSaverSettings`; older files carry none) must not wipe what the live row has: each such
/// column keeps the live value. A row the live database does not know starts without them.
fn keep_live_rules(key: &mut Map<String, Value>, live: &LiveKeyRules, carries_access: bool) {
    let Some(live) = live.find(key) else { return };
    for column in RULE_COLUMNS {
        let carried = match column {
            "accessRestricted" | "accessAllow" => carries_access,
            other => key.contains_key(other),
        };
        if !carried && let Some(value) = live.get(column) {
            key.insert(column.to_owned(), value.clone());
        }
    }
}

/// Whether the file carries the model list: the raw columns, or Busbar's `access` beside its
/// endpoint list.
fn carries_access(key: &Map<String, Value>) -> bool {
    key.contains_key("accessRestricted")
        || (key.contains_key("access") && key.get("allowedEndpoints").is_some_and(Value::is_array))
}

/// Settles restored keys whose client account neither the file nor the live row knows (Busbar's
/// `exportDb` leaves `clientEmail` and the limits out). A connection the key owns may still name
/// the client. Otherwise the key comes back inactive as soon as the data shows client accounts:
/// active, a client's key would use the operator's connections. `unknown` pairs a key id with
/// whether Busbar wrote the file. Returns the report warnings.
fn settle_unknown_clients(conn: &rusqlite::Connection, unknown: &[(String, bool)]) -> rusqlite::Result<Vec<Value>> {
    let mut owners = std::collections::HashMap::<String, String>::new();
    let mut statement = conn.prepare("SELECT data FROM providerConnections WHERE data LIKE '%ownerKeyId%'")?;
    for data in statement.query_map([], |row| row.get::<_, String>(0))? {
        let data: Value = serde_json::from_str(&data?).unwrap_or_default();
        let owned = &data["providerSpecificData"];
        if let Some(owner) = owned["ownerKeyId"].as_str().filter(|owner| !owner.is_empty()) {
            let email = owned["ownerEmail"].as_str().unwrap_or_default().trim().to_lowercase();
            let known = owners.entry(owner.to_owned()).or_default();
            if known.is_empty() {
                *known = email;
            }
        }
    }
    let mut warnings = Vec::new();
    for (id, busbar_file) in unknown {
        let (code, reason) = match owners.get(id) {
            Some(email) if !email.is_empty() => {
                conn.execute("UPDATE apiKeys SET clientEmail=? WHERE id=?", [email, id])?;
                continue;
            }
            None if owners.is_empty() && !busbar_file => continue,
            None if owners.is_empty() => (
                "key_limits_unknown",
                "the backup does not say whether this key belongs to a client or has a budget or request limit; check it",
            ),
            _ => {
                conn.execute("UPDATE apiKeys SET isActive=0 WHERE id=?", [id])?;
                (
                    "client_key_inactive",
                    "the backup has client accounts but does not say whether this key is one; it was restored inactive",
                )
            }
        };
        warnings.push(json!({"code": code, "keyId": id, "reason": reason}));
    }
    Ok(warnings)
}

/// Go `HandleImportDatabase` zip branch: the first `.json` entry, read up to 64 MiB.
fn zip_json(archive: &[u8]) -> Result<Vec<u8>, &'static str> {
    use std::io::Read as _;
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(archive)).map_err(|_| "Invalid zip archive")?;
    let mut json = Vec::new();
    for index in 0..archive.len() {
        let Ok(entry) = archive.by_index(index) else { continue };
        if !entry.name().to_lowercase().ends_with(".json") {
            continue;
        }
        let _ = entry.take(64 << 20).read_to_end(&mut json);
        break;
    }
    if json.is_empty() {
        return Err("No json file found inside zip archive");
    }
    Ok(json)
}

/// Go `nowISO`: a UTC RFC 3339 timestamp for rows that arrive without one.
fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Go `normalizeBool`: SQLite 0/1 integers leave an export as JSON booleans.
fn normalize_bool(row: &mut Map<String, Value>, key: &str) {
    if let Some(number) = row.get(key).and_then(Value::as_f64) {
        row.insert(key.to_owned(), Value::Bool(number == 1.0));
    }
}

/// Go `boolValue`/`boolToInt`: a JSON boolean reads as itself, a 0/1 number (the spelling older
/// backups used) as `!= 0`, and anything else, including a missing field, keeps the default of true.
fn bool_value(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_f64().is_some_and(|number| number != 0.0),
        _ => true,
    }
}

fn bool_to_int(value: Option<&Value>) -> i64 {
    i64::from(bool_value(value))
}

/// Go `stringDefault`: keep a non-empty string, otherwise store `fallback` (`None` leaves NULL).
fn string_default(row: &mut Map<String, Value>, key: &str, fallback: Option<&str>) {
    if row.get(key).and_then(Value::as_str).is_some_and(|value| !value.is_empty()) {
        return;
    }
    match fallback {
        Some(fallback) => { row.insert(key.to_owned(), json!(fallback)); }
        None => { row.remove(key); }
    }
}

/// Go `intDefault(.., 0)`: a whole non-negative number, anything else restores as 0.
fn int_default(row: &mut Map<String, Value>, key: &str) {
    let value = row.get(key).and_then(Value::as_f64).filter(|number| *number >= 0.0).map_or(0, |number| number as i64);
    row.insert(key.to_owned(), json!(value));
}

/// Go `importDatabase` column defaults for rows a backup from another runtime leaves incomplete.
fn apply_backup_defaults(table: &str, row: &mut Map<String, Value>) {
    let now = now_iso();
    let now = Some(now.as_str());
    match table {
        "providerConnections" => {
            string_default(row, "authType", Some("oauth"));
            string_default(row, "name", None);
            string_default(row, "email", None);
            row.insert("isActive".into(), json!(bool_value(row.get("isActive"))));
            string_default(row, "createdAt", now);
            string_default(row, "updatedAt", now);
        }
        "providerNodes" => {
            string_default(row, "type", None);
            string_default(row, "name", None);
            for column in ["rpmLimit", "tpmLimit", "concurrencyLimit", "tokenQuota", "queueTimeoutMs", "quotaResetId", "costLimitMicros", "costAlertPct"] {
                int_default(row, column);
            }
            string_default(row, "contractExpiresAt", Some(""));
            string_default(row, "costPeriod", Some(""));
            row.insert("costHardCutoff".into(), json!(bool_to_int(row.get("costHardCutoff"))));
            string_default(row, "createdAt", now);
            string_default(row, "updatedAt", now);
        }
        "proxyPools" => {
            row.insert("isActive".into(), json!(bool_value(row.get("isActive"))));
            string_default(row, "testStatus", Some("unknown"));
            string_default(row, "createdAt", now);
            string_default(row, "updatedAt", now);
        }
        "combos" => {
            string_default(row, "kind", None);
            for column in ["models", "matchRules"] {
                if row.get(column).is_none_or(Value::is_null) {
                    row.insert(column.to_owned(), json!("[]"));
                }
            }
            string_default(row, "createdAt", now);
            string_default(row, "updatedAt", now);
        }
        "model_access_groups" => {
            string_default(row, "created_at", now);
            string_default(row, "updated_at", now);
        }
        _ => {}
    }
}

/// Go `writeKVPayload`: a custom model is stored under `providerAlias|id|type`.
fn custom_model_key(value: &Value) -> String {
    let text = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or_default();
    let kind = Some(text("type")).filter(|kind| !kind.is_empty()).unwrap_or("llm");
    format!("{}|{}|{kind}", text("providerAlias"), text("id"))
}

/// Busbar's model list on a key row, `None` when the row is not restricted that way. An
/// unreadable list allows nothing.
fn busbar_allowlist(key: &Map<String, Value>) -> Option<Vec<String>> {
    match key.get("accessRestricted") {
        None | Some(Value::Null | Value::Bool(false)) => return None,
        Some(flag) if *flag == 0 => return None,
        Some(_) => {}
    }
    let raw = key.get("accessAllow").and_then(Value::as_str).unwrap_or_default();
    Some(serde_json::from_str(raw).unwrap_or_default())
}

/// What a backup row's key may call: its native allowlist and Busbar's model list. The two match
/// models by different rules, so a list goes back to the side it came from. Only Busbar writes
/// `allowedEndpoints` without the raw columns; its malformed `access` restores as "nothing".
fn import_access(key: &Map<String, Value>) -> (Vec<String>, Option<Vec<String>>) {
    if let Some(allow) = busbar_allowlist(key) {
        let native = key.get("allowedModels").cloned().unwrap_or_default();
        return (serde_json::from_value(native).unwrap_or_default(), Some(allow));
    }
    if key.contains_key("accessRestricted") || !key.get("allowedEndpoints").is_some_and(Value::is_array) {
        return (import_allowlist(key), None);
    }
    let busbar = match key.get("access") {
        None => None,
        Some(access) if access["restricted"] == false => None,
        Some(access) => Some(serde_json::from_value(access["allow"].clone()).unwrap_or_default()),
    };
    (Vec::new(), busbar)
}

/// Go `importAllowlist` (G05): a Node backup's `access{restricted,allow}` wins over the Go
/// `allowedModels`; a restricted key that allows nothing restores as the deny-all sentinel, so a
/// blocked key never comes back open. Rust exports leave `allow` empty for patterns it cannot
/// express as plain names, so a restricted key falls back to its `allowedModels` first.
fn import_allowlist(key: &Map<String, Value>) -> Vec<String> {
    let strings = |value: Option<&Value>| {
        value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).filter(|model| !model.is_empty()).map(str::to_owned).collect::<Vec<_>>()
    };
    let Some(access) = key.get("access").and_then(Value::as_object) else {
        return strings(key.get("allowedModels"));
    };
    if access.get("restricted").and_then(Value::as_bool) != Some(true) {
        return Vec::new();
    }
    let allow = strings(access.get("allow"));
    if !allow.is_empty() {
        return allow;
    }
    let exported = strings(key.get("allowedModels"));
    if exported.is_empty() { vec![busbar_db::repo::MODEL_ACCESS_DENY_ALL.to_owned()] } else { exported }
}

/// Go `importReport`: what a payload carried, counting accepted rows only.
fn import_report(payload: &Map<String, Value>) -> Map<String, Value> {
    let mut report = Map::new();
    let mut access = Map::new();
    for table in ["providerConnections", "providerNodes", "proxyPools", "apiKeys", "combos", "modelGroups"] {
        let mut accepted = 0u64;
        for row in payload.get(table).and_then(Value::as_array).into_iter().flatten() {
            let Some(row) = row.as_object() else { continue };
            if table == "apiKeys" {
                if !row.get("id").and_then(Value::as_str).is_some_and(|id| !id.is_empty()) { continue; }
                let (models, busbar) = import_access(row);
                let kind = match (models.as_slice(), busbar.as_deref()) {
                    ([], None) => "unrestricted",
                    (_, Some([])) => "restrictedEmpty",
                    ([only], _) if only == busbar_db::repo::MODEL_ACCESS_DENY_ALL => "restrictedEmpty",
                    _ => "restrictedList",
                };
                let count = access.get(kind).and_then(Value::as_u64).unwrap_or(0) + 1;
                access.insert(kind.to_owned(), json!(count));
            }
            accepted += 1;
        }
        report.insert(table.to_owned(), json!(accepted));
    }
    report.insert("apiKeyAccess".into(), Value::Object(access));
    report
}

fn header_limit_warnings(payload: &Map<String, Value>) -> Vec<Value> {
    let Some(overrides) = payload.get("settings").and_then(|settings| settings.get("providerOverrides")).and_then(Value::as_object) else { return Vec::new(); };
    let mut warnings = Vec::new();
    for (connection_id, entry) in overrides {
        let Some(headers) = entry.get("headers").and_then(Value::as_object) else { continue; };
        if headers.len() > busbar_db::settings::MAX_OVERRIDE_HEADERS {
            warnings.push(json!({"code":"incompatible_header_limit","connectionId":connection_id,"headerName":"","length":headers.len(),"limit":busbar_db::settings::MAX_OVERRIDE_HEADERS,"reason":"too many headers"}));
        }
        for (name, value) in headers {
            if let Some(value) = value.as_str().filter(|value| value.len() > busbar_db::settings::MAX_OVERRIDE_HEADER_VALUE_SIZE) {
                warnings.push(json!({"code":"incompatible_header_limit","connectionId":connection_id,"headerName":name,"length":value.len(),"limit":busbar_db::settings::MAX_OVERRIDE_HEADER_VALUE_SIZE,"reason":"header value too long"}));
            }
        }
    }
    warnings
}
fn restore_model_groups(
    conn: &rusqlite::Connection,
    payload: Option<Value>,
) -> busbar_core::Result<()> {
    let Some(groups) = payload.and_then(|value| value.as_array().cloned()) else {
        return Ok(());
    };
    for group in groups {
        let Some(group) = group.as_object() else {
            continue;
        };
        let Some(name) = group
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
        else {
            continue;
        };
        let models = match group.get("models") {
            Some(Value::Array(models)) => models
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .collect::<Vec<_>>()
                .join(","),
            Some(Value::String(models)) => models.clone(),
            _ => String::new(),
        };
        conn.execute(
            "INSERT OR REPLACE INTO model_access_groups(name,models,created_at,updated_at) VALUES(?,?,?,?)",
            rusqlite::params![
                name,
                models,
                group.get("createdAt").or_else(|| group.get("created_at")).and_then(Value::as_str).filter(|value| !value.is_empty()).unwrap_or("1970-01-01T00:00:00Z"),
                group.get("updatedAt").or_else(|| group.get("updated_at")).and_then(Value::as_str).filter(|value| !value.is_empty()).unwrap_or("1970-01-01T00:00:00Z"),
            ],
        )
        .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
    }
    Ok(())
}
/// The sections a scoped payload restores: its `sections`, or `providers` for a legacy
/// provider-only scope.
fn scope_owns(payload: &Map<String, Value>, key: &str) -> bool {
    let Some(scope) = payload.get("scope").and_then(Value::as_object) else { return true };
    let has_section = |section: &str| match scope.get("sections").and_then(Value::as_array) {
        Some(sections) => sections.iter().any(|value| value.as_str() == Some(section)),
        None => section == "providers",
    };
    match key {
        "scope" => true,
        "settings" | "modelAliases" | "customModels" | "mitmAlias" | "pricing" => has_section("settings"),
        "providerConnections" | "providerNodes" => has_section("providers"),
        "apiKeys" | "modelGroups" => has_section("apiKeys"),
        "combos" => has_section("combos"),
        "proxyPools" => has_section("proxyPools"),
        _ => false,
    }
}

/// Go `payloadKeysInScope`: drop every payload key the scope does not own, so a hand-edited
/// file cannot write tables a scoped restore deliberately leaves alone.
fn retain_scoped_keys(payload: &mut Map<String, Value>) {
    if !payload.contains_key("scope") { return; }
    let owned = payload.keys().filter(|key| scope_owns(payload, key)).cloned().collect::<Vec<_>>();
    payload.retain(|key, _| owned.contains(key));
}

fn validate_scope_payload(payload: &Map<String, Value>) -> bool {
    let Some(scope) = payload.get("scope") else { return true; };
    let Some(scope) = scope.as_object() else { return false; };
    if scope.is_empty() || scope.keys().any(|key| !["sections", "providers"].contains(&key.as_str())) { return false; }
    if scope.get("sections").is_some_and(|sections| sections.is_array() && sections.as_array().is_some_and(Vec::is_empty)) { return false; }
    if scope.get("providers").is_some_and(|providers| providers.is_array() && providers.as_array().is_some_and(Vec::is_empty)) { return false; }
    let has_section = |section: &str| scope.get("sections").and_then(Value::as_array).is_some_and(|sections| sections.iter().any(|value| value.as_str() == Some(section)));
    let belongs = |key: &str| match key {
        "scope" => true,
        "settings" | "modelAliases" | "customModels" | "mitmAlias" | "pricing" => has_section("settings"),
        "providerConnections" | "providerNodes" => has_section("providers"),
        "apiKeys" | "modelGroups" => has_section("apiKeys"),
        "combos" => has_section("combos"),
        "proxyPools" => has_section("proxyPools"),
        _ => false,
    };
    let providers = match scope.get("providers") {
        Some(Value::Array(items)) if !items.is_empty() => {
            let Some(items) = items.iter().map(Value::as_str).collect::<Option<Vec<_>>>() else { return false; };
            if items.iter().any(|item| item.trim().is_empty()) { return false; }
            Some(items)
        }
        Some(_) => return false,
        None => None,
    };
    let sections = match scope.get("sections") {
        Some(Value::Array(items)) if !items.is_empty() => {
            let Some(items) = items.iter().map(Value::as_str).collect::<Option<Vec<_>>>() else { return false; };
            if items.iter().any(|item| !["settings", "providers", "apiKeys", "combos", "proxyPools"].contains(item)) { return false; }
            if providers.is_some() && !items.contains(&"providers") { return false; }
            items
        }
        Some(_) => return false,
        None if providers.is_some() => vec!["providers"],
        None => return false,
    };
    let valid_rows = |key: &str| payload.get(key).and_then(Value::as_array).is_some_and(|rows| rows.iter().all(|row| row.get("id").and_then(Value::as_str).is_some_and(|id| !id.trim().is_empty())));
    for key in ["settings", "modelAliases", "customModels", "mitmAlias", "pricing", "providerConnections", "providerNodes", "apiKeys", "modelGroups", "combos", "proxyPools"] {
        if !belongs(key) { continue; }
        // A backup that predates groups carries no `modelGroups`: absence is tolerated, a present key must be valid.
        if key == "modelGroups" && !payload.contains_key(key) { continue; }
        let valid = match key {
            "settings" | "modelAliases" | "mitmAlias" | "pricing" => payload.get(key).is_some_and(Value::is_object),
            _ => valid_rows(key),
        };
        if !valid { return false; }
    }
    for section in sections {
        let required_rows: &[&str] = match section {
            "settings" => {
                if !payload.get("settings").is_some_and(Value::is_object)
                    || !payload.get("modelAliases").is_some_and(Value::is_object)
                    || !payload.get("mitmAlias").is_some_and(Value::is_object)
                    || !payload.get("pricing").is_some_and(Value::is_object)
                    || !valid_rows("customModels") { return false; }
                &[]
            }
            "providers" => &["providerConnections", "providerNodes"],
            "apiKeys" => {
                if payload.contains_key("modelGroups") && !valid_rows("modelGroups") { return false; }
                &["apiKeys"]
            }
            "combos" => &["combos"],
            "proxyPools" => &["proxyPools"],
            _ => return false,
        };
        if required_rows.iter().any(|key| !valid_rows(key)) { return false; }
        if section == "providers" && let Some(providers) = &providers {
            for (key, owner_key) in [("providerConnections", "provider"), ("providerNodes", "id")] {
                if payload.get(key).and_then(Value::as_array).is_some_and(|rows| rows.iter().any(|row| !row.get(owner_key).and_then(Value::as_str).is_some_and(|owner| providers.contains(&owner)))) { return false; }
            }
        }
    }
    true
}

fn merge_data(row: &mut Map<String, Value>, columns: &[&str]) {
    let mut merged = row
        .get("data")
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str::<Map<String, Value>>(raw).ok())
        .unwrap_or_default();
    for column in columns {
        if let Some(value) = row.remove(*column) {
            merged.insert((*column).to_owned(), value);
        }
    }
    row.clear();
    row.extend(merged);
}

fn rows(conn: &rusqlite::Connection, sql: &str) -> busbar_core::Result<Vec<Map<String, Value>>> {
    let mut statement = conn
        .prepare(sql)
        .map_err(|e| busbar_core::Error::Db(e.to_string()))?;
    let columns = statement
        .column_names()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut result = Vec::new();
    let mut query = statement
        .query([])
        .map_err(|e| busbar_core::Error::Db(e.to_string()))?;
    while let Some(row) = query
        .next()
        .map_err(|e| busbar_core::Error::Db(e.to_string()))?
    {
        let mut object = Map::with_capacity(columns.len());
        for (index, column) in columns.iter().enumerate() {
            let value = match row
                .get_ref(index)
                .map_err(|e| busbar_core::Error::Db(e.to_string()))?
            {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(v) => Value::from(v),
                ValueRef::Real(v) => Value::from(v),
                ValueRef::Text(v) => Value::String(String::from_utf8_lossy(v).into_owned()),
                ValueRef::Blob(v) => Value::String(String::from_utf8_lossy(v).into_owned()),
            };
            object.insert(column.clone(), value);
        }
        result.push(object);
    }
    Ok(result)
}

fn restore_provider_rows(
    conn: &rusqlite::Connection,
    table: &str,
    rows: Option<Value>,
    providers: &[String],
) -> busbar_core::Result<()> {
    let Some(rows) = rows.and_then(|value| value.as_array().cloned()) else {
        return Ok(());
    };
    for row in rows {
        let Some(row) = row.as_object() else { continue };
        if table == "providerConnections"
            && !providers.iter().any(|provider| {
                Some(provider.as_str()) == row.get("provider").and_then(Value::as_str)
            })
        {
            continue;
        }
        if table == "providerNodes"
            && !providers
                .iter()
                .any(|provider| Some(provider.as_str()) == row.get("id").and_then(Value::as_str))
        {
            continue;
        }
        if table == "providerConnections"
            && let (Some(id), Some(provider)) = (
                row.get("id").and_then(Value::as_str),
                row.get("provider").and_then(Value::as_str),
            )
        {
            let existing = conn
                .query_row("SELECT provider FROM providerConnections WHERE id=?", [id], |row| row.get::<_, String>(0))
                .optional()
                .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            if existing.is_some_and(|existing| existing != provider) {
                return Err(busbar_core::Error::BadRequest("provider connection ID belongs to another provider".into()));
            }
        }
        restore_rows(
            conn,
            table,
            Some(Value::Array(vec![Value::Object(row.clone())])),
        )?;
    }
    Ok(())
}

fn restore_rows(
    conn: &rusqlite::Connection,
    table: &str,
    rows: Option<Value>,
) -> busbar_core::Result<()> {
    let Some(rows) = rows.and_then(|value| value.as_array().cloned()) else {
        return Ok(());
    };
    const TABLES: [&str; 5] = [
        "providerConnections",
        "providerNodes",
        "proxyPools",
        "model_access_groups",
        "combos",
    ];
    if !TABLES.contains(&table) {
        return Err(busbar_core::Error::BadRequest(
            "unsupported backup table".into(),
        ));
    }
    let columns = table_columns(conn, table)?;
    for row in rows {
        let Some(mut row) = row.as_object().cloned() else {
            continue;
        };
        // Only a connection has these; a file's `data` fields of the same names stay in `data`.
        let extra = (table == "providerConnections").then(|| row.remove(CONNECTION_EXTRA)).flatten();
        let (explicit, json_fields): (&[&str], &[&str]) = match table {
            "providerConnections" => (&CONNECTION_COLUMNS, &[]),
            "providerNodes" => (&NODE_COLUMNS, &[]),
            "proxyPools" => (&POOL_COLUMNS, &[]),
            "combos" => (
                &["id", "name", "kind", "models", "matchRules", "createdAt", "updatedAt"],
                &["models", "matchRules"],
            ),
            "model_access_groups" => (&["name", "models", "created_at", "updated_at"], &[]),
            _ => (&[], &[]),
        };
        if matches!(
            table,
            "providerConnections" | "providerNodes" | "proxyPools"
        ) && !row.contains_key("data")
        {
            let data = row
                .iter()
                .filter(|(key, _)| !explicit.contains(&key.as_str()))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<Map<_, _>>();
            row.insert(
                "data".into(),
                Value::String(
                    serde_json::to_string(&data).map_err(|e| busbar_core::Error::Db(e.to_string()))?,
                ),
            );
        }
        if table == "model_access_groups" {
            for (json, column) in [("createdAt", "created_at"), ("updatedAt", "updated_at")] {
                if let Some(value) = row.remove(json) {
                    row.entry(column.to_owned()).or_insert(value);
                }
            }
        }
        apply_backup_defaults(table, &mut row);
        if let Some(Value::Object(extra)) = extra {
            row.extend(extra.into_iter().filter(|(column, _)| CONNECTION_EXTRA_COLUMNS.contains(&column.as_str())));
        }
        for key in json_fields {
            if let Some(value) = row.get(*key)
                && !value.is_string()
            {
                row.insert((*key).to_owned(), Value::String(value.to_string()));
            }
        }
        let fields = columns
            .iter()
            .filter(|field| row.contains_key(*field))
            .collect::<Vec<_>>();
        if fields.is_empty() {
            continue;
        }
        let sql = format!(
            "INSERT OR REPLACE INTO \"{table}\" ({}) VALUES ({})",
            fields
                .iter()
                .map(|field| format!("\"{field}\""))
                .collect::<Vec<_>>()
                .join(","),
            vec!["?"; fields.len()].join(",")
        );
        let values = fields
            .iter()
            .map(|field| sql_value(row.get(*field)))
            .collect::<Vec<_>>();
        conn.execute(&sql, rusqlite::params_from_iter(values))
            .map_err(|e| busbar_core::Error::Db(e.to_string()))?;
    }
    Ok(())
}

fn sql_value(value: Option<&Value>) -> rusqlite::types::Value {
    match value {
        None | Some(Value::Null) => rusqlite::types::Value::Null,
        Some(Value::Bool(value)) => rusqlite::types::Value::Integer(i64::from(*value)),
        Some(Value::Number(value)) => value
            .as_i64()
            .map(rusqlite::types::Value::Integer)
            .or_else(|| value.as_f64().map(rusqlite::types::Value::Real))
            .unwrap_or(rusqlite::types::Value::Null),
        Some(Value::String(value)) => rusqlite::types::Value::Text(value.clone()),
        Some(value) => rusqlite::types::Value::Text(value.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{bool_to_int, bool_value};
    use serde_json::json;

    const RULES: [&str; 5] = ["accessRestricted", "accessAllow", "allowedEndpoints", "clientEmail", "tokenSaverSettings"];

    async fn backup(state: &crate::ApiState, body: Option<String>) -> serde_json::Value {
        use tower::ServiceExt;
        let request = axum::http::Request::builder()
            .method(if body.is_some() { "POST" } else { "GET" })
            .uri("/api/settings/database")
            .header(busbar_auth::CLI_TOKEN_HEADER, state.auth.cli_token.as_ref())
            .header("content-type", "application/json")
            .body(body.map_or_else(axum::body::Body::empty, Into::into))
            .unwrap();
        let response = crate::routes().dashboard.with_state(state.clone()).oneshot(request).await.unwrap();
        assert_eq!(response.status(), 200);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn rules(state: &crate::ApiState, id: &str) -> Vec<serde_json::Value> {
        let key = state.repo.get_api_key_by_id(id).unwrap().unwrap();
        RULES.iter().map(|column| key.extra[*column].clone()).collect()
    }

    #[tokio::test]
    async fn download_names_follow_the_brand() {
        use tower::ServiceExt;
        let (_dir, state) = crate::admin::test_support::test_state();
        for (uri, kind) in [("/api/settings/database", "backup"), ("/api/translator/console-logs/export", "console-logs")] {
            let request = axum::http::Request::builder()
                .uri(uri)
                .header(busbar_auth::CLI_TOKEN_HEADER, state.auth.cli_token.as_ref())
                .body(axum::body::Body::empty())
                .unwrap();
            let response = crate::routes().dashboard.with_state(state.clone()).oneshot(request).await.unwrap();
            let name = response.headers()[axum::http::header::CONTENT_DISPOSITION].to_str().unwrap();
            assert!(name.starts_with(&format!("attachment; filename=\"busbar-{kind}-")), "{name}");
        }
    }

    /// A restore must never hand a restricted key back without its restriction.
    #[tokio::test]
    async fn busbar_key_rules_survive_a_backup_and_restore() {
        let (_dir, state) = crate::admin::test_support::test_state();
        state.db.with(|conn| {
            conn.execute_batch(
                r#"INSERT INTO apiKeys(id,key,isActive,createdAt,accessRestricted,accessAllow,allowedEndpoints,clientEmail,tokenSaverSettings)
                   VALUES('all','sk-all',1,'2026-01-01','1','["cx/gpt-5","main"]','["chat"]','a@example.com','{"_limits":{"maxRequestsPerMinute":5}}'),
                         ('blocked','sk-blocked',1,'2026-01-01','1','not json','not json',NULL,NULL)"#,
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        }).unwrap();
        let before = rules(&state, "all");
        let exported = backup(&state, None).await;
        let row = |id: &str| exported["apiKeys"].as_array().unwrap().iter().find(|key| key["id"] == id).unwrap().clone();
        // The form Busbar's own import reads.
        assert_eq!(row("all")["access"], json!({"restricted": true, "allow": ["cx/gpt-5", "main"]}));
        assert_eq!(row("all")["allowedEndpoints"], json!(["chat"]));
        assert_eq!(row("blocked")["access"], json!({"restricted": true, "allow": []}));
        assert_eq!(row("blocked")["allowedEndpoints"], json!(["__invalid__"]));

        backup(&state, Some(exported.to_string())).await;
        assert_eq!(rules(&state, "all"), before);
        assert_eq!(rules(&state, "blocked")[..2], [json!(1), json!("[]")]);
        assert!(state.repo.get_api_key_by_id("blocked").unwrap().unwrap().refused_endpoint("/chat/completions").is_some());

        let from_busbar = json!({"settings": {}, "apiKeys": [
            {"id": "listed", "key": "sk-1", "isActive": true, "access": {"restricted": true, "allow": ["cx/gpt-5"]}, "allowedEndpoints": ["chat"]},
            {"id": "malformed", "key": "sk-2", "isActive": true, "access": {"restricted": "yes"}, "allowedEndpoints": []},
            {"id": "open", "key": "sk-3", "isActive": true, "access": {"restricted": false, "allow": []}, "allowedEndpoints": []},
        ]});
        let answer = backup(&state, Some(from_busbar.to_string())).await;
        let warned: Vec<_> = answer["warnings"].as_array().unwrap().iter().map(|warning| (&warning["code"], &warning["keyId"])).collect();
        assert_eq!(warned, [(&json!("key_limits_unknown"), &json!("listed")), (&json!("key_limits_unknown"), &json!("malformed")), (&json!("key_limits_unknown"), &json!("open"))]);
        assert_eq!(state.repo.get_api_key_by_id("open").unwrap().unwrap().is_active, 1);
        assert_eq!(rules(&state, "listed")[..3], [json!(1), json!(r#"["cx/gpt-5"]"#), json!(r#"["chat"]"#)]);
        assert_eq!(rules(&state, "malformed")[..2], [json!(1), json!("[]")]);
        assert!(!state.repo.get_api_key_by_id("open").unwrap().unwrap().has_busbar_rule());
        // Busbar's list is matched by Busbar's rules, never as native patterns.
        assert!(state.repo.get_allowed_models("listed").unwrap().is_empty());
    }

    async fn restore(state: &crate::ApiState, body: &serde_json::Value) -> (u16, serde_json::Value) {
        use tower::ServiceExt;
        let request = axum::http::Request::builder()
            .method("POST")
            .uri("/api/settings/database")
            .header(busbar_auth::CLI_TOKEN_HEADER, state.auth.cli_token.as_ref())
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        let response = crate::routes().dashboard.with_state(state.clone()).oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    fn seal_with(state: &crate::ApiState, byte: u8) {
        let vault = busbar_auth::vault::Vault::new(&[byte; 32]).unwrap();
        state.repo.set_vault(Some(std::sync::Arc::new(busbar_auth::vault::RepoVault(vault))));
    }

    fn table(state: &crate::ApiState, table: &str) -> Vec<serde_json::Map<String, serde_json::Value>> {
        state.db.with(|conn| super::rows(conn, &format!("SELECT * FROM {table} ORDER BY id"))).unwrap()
    }

    /// Fills every column of one row, so that a column added later is covered too.
    fn fill_every_column(state: &crate::ApiState, table: &str, fixed: &[(&str, &str)]) {
        state.db.with(|conn| {
            let mut statement = conn.prepare(&format!("PRAGMA table_info({table})")).unwrap();
            let columns = statement.query_map([], |row| Ok((row.get::<_, String>(1)?, row.get::<_, String>(2)?))).unwrap();
            let (names, values): (Vec<String>, Vec<String>) = columns
                .map(Result::unwrap)
                .map(|(name, kind)| {
                    let value = match fixed.iter().find(|(column, _)| *column == name) {
                        Some((_, value)) => (*value).to_owned(),
                        None if kind.starts_with("INTEGER") => "7".to_owned(),
                        None => format!("'v-{name}'"),
                    };
                    (name, value)
                })
                .unzip();
            conn.execute_batch(&format!("INSERT INTO {table}({}) VALUES({})", names.join(","), values.join(",")))
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
        }).unwrap();
    }

    #[tokio::test]
    async fn every_key_and_node_column_survives_a_backup_and_restore() {
        let (_dir, state) = crate::admin::test_support::test_state();
        fill_every_column(&state, "apiKeys", &[("isActive", "1"), ("hardCutoff", "1"), ("accessRestricted", "1"), ("accessAllow", r#"'["cx/gpt-5"]'"#), ("allowedEndpoints", r#"'["chat"]'"#)]);
        fill_every_column(&state, "providerNodes", &[("data", r#"'{"prefix":"personal"}'"#), ("costHardCutoff", "1")]);
        let (keys, nodes) = (table(&state, "apiKeys"), table(&state, "providerNodes"));
        let exported = backup(&state, None).await;
        backup(&state, Some(exported.to_string())).await;
        assert_eq!(table(&state, "apiKeys"), keys);
        assert_eq!(table(&state, "providerNodes"), nodes);
        // An older file does not carry the newer columns: the live ones stay.
        let mut older = exported;
        older["apiKeys"][0].as_object_mut().unwrap().retain(|column, _| ["id", "key", "name", "createdAt"].contains(&column.as_str()));
        older["providerNodes"][0].as_object_mut().unwrap().remove("upstreamTimeoutMs");
        backup(&state, Some(older.to_string())).await;
        assert_eq!(table(&state, "apiKeys"), keys);
        assert_eq!(table(&state, "providerNodes"), nodes);
    }

    #[tokio::test]
    async fn sealed_credentials_survive_a_restore_and_a_wrong_key_changes_nothing() {
        let (_dir, state) = crate::admin::test_support::test_state();
        seal_with(&state, 4);
        let data = json!({"apiKey": "sk-sealed", "refreshToken": "rt-sealed", "expiresAt": "2030-01-01T00:00:00Z"});
        state.repo.create_provider_connection("sealed", "openai", "apikey", "a", None, data.as_object().unwrap()).unwrap();
        let before = table(&state, "providerConnections");
        let exported = backup(&state, None).await;
        assert!(!exported.to_string().contains("sk-sealed"));
        backup(&state, Some(exported.to_string())).await;
        assert_eq!(table(&state, "providerConnections"), before);
        // A file from before the sealed columns were exported keeps the live credentials.
        let mut older = exported.clone();
        older["providerConnections"][0].as_object_mut().unwrap().remove("busbarColumns");
        backup(&state, Some(older.to_string())).await;
        let stored = state.repo.get_provider_connection_by_id("sealed").unwrap().unwrap();
        assert!(stored.data.contains("sk-sealed") && stored.data.contains("rt-sealed"), "{}", stored.data);
        let before = table(&state, "providerConnections");
        seal_with(&state, 5);
        let (status, answer) = restore(&state, &exported).await;
        assert_eq!(status, 400, "{answer}");
        assert!(answer["error"].as_str().unwrap().contains("ROUTER_MASTER_KEY"), "{answer}");
        assert_eq!(table(&state, "providerConnections"), before);
    }

    #[tokio::test]
    async fn an_unrelated_json_file_is_refused_and_a_partial_one_keeps_the_rest() {
        let (_dir, state) = crate::admin::test_support::test_state();
        state.repo.create_provider_connection("kept", "openai", "apikey", "a", None, &Default::default()).unwrap();
        for body in [json!({}), json!({"name": "my-app", "scripts": {}})] {
            let (status, answer) = restore(&state, &body).await;
            assert_eq!(status, 400, "{answer}");
        }
        let (status, answer) = restore(&state, &json!({"combos": []})).await;
        assert_eq!(status, 200, "{answer}");
        assert_eq!(table(&state, "providerConnections").len(), 1);
    }

    // go: internal/handlers/dashboard/settings_import_bool_bind_test.go::TestBoolToIntReadsIntShapedBackups
    #[test]
    fn bool_to_int_reads_int_shaped_backups() {
        for value in [json!(false), json!(0), json!(0.0)] {
            assert_eq!(bool_to_int(Some(&value)), 0, "{value}");
        }
        for value in [json!(true), json!(1), json!(1.0)] {
            assert_eq!(bool_to_int(Some(&value)), 1, "{value}");
        }
        assert_eq!(bool_to_int(None), 1, "the historical default");
    }

    // go: internal/handlers/dashboard/settings_import_bool_bind_test.go::TestBoolValueDefault
    #[test]
    fn bool_value_defaults_to_true_and_reads_legacy_integers() {
        assert!(bool_value(None), "a missing field restores as true");
        assert!(!bool_value(Some(&json!(false))));
        assert!(bool_value(Some(&json!(true))));
        assert!(bool_value(Some(&json!("not a bool"))), "a non-bool keeps the default");
        for value in [json!(0), json!(0.0)] {
            assert!(!bool_value(Some(&value)), "{value}");
        }
        for value in [json!(1), json!(1.0)] {
            assert!(bool_value(Some(&value)), "{value}");
        }
    }
}
