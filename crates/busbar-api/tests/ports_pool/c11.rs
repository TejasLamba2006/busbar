//! Batch of ported Go tests.

use crate::support::{Group, Resp, call, send, state, with_data_dir};
use axum::{body::Body, http::Request};
use serde_json::{Value, json};
use tempfile::tempdir;

/// One dashboard request carrying the CLI token, like the Go tests' `cliTokenHeader`.
async fn db_request(state: &busbar_api::ApiState, method: &str, uri: &str, body: Option<&Value>) -> Resp {
    let mut builder = Request::builder().method(method).uri(uri).header(busbar_auth::CLI_TOKEN_HEADER, "cli-secret");
    let body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    send(state, Group::Dashboard, builder.body(body).unwrap()).await
}

/// Go `exportDatabaseRequest`.
async fn export_db(state: &busbar_api::ApiState, query: &str) -> Value {
    let response = db_request(state, "GET", &format!("/api/settings/database{query}"), None).await;
    assert_eq!(response.status.as_u16(), 200, "export {query} failed: {}", response.text());
    response.json()
}

/// Go `importDatabasePayload`.
async fn import_db(state: &busbar_api::ApiState, payload: &Value) -> Resp {
    db_request(state, "POST", "/api/settings/database", Some(payload)).await
}

fn exec(state: &busbar_api::ApiState, sql: &str) {
    state.db.with(|conn| conn.execute_batch(sql).map_err(|error| busbar_db::Error::Db(error.to_string()))).unwrap();
}

fn count(state: &busbar_api::ApiState, sql: &str) -> i64 {
    state.db.with(|conn| conn.query_row(sql, [], |row| row.get(0)).map_err(|error| busbar_db::Error::Db(error.to_string()))).unwrap()
}

fn texts(state: &busbar_api::ApiState, sql: &str) -> Vec<String> {
    state.db.with(|conn| {
        let mut statement = conn.prepare(sql).map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0)).map_err(|error| busbar_db::Error::Db(error.to_string()))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|error| busbar_db::Error::Db(error.to_string()))
    }).unwrap()
}

fn connection_ids(state: &busbar_api::ApiState) -> Vec<String> {
    texts(state, "SELECT id FROM providerConnections ORDER BY id")
}

fn safety_snapshots(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir.join("backups")).map_or(0, |files| files.filter_map(Result::ok).filter(|file| file.file_name().to_string_lossy().starts_with("busbar-safety-")).count())
}

/// Go `seedScopedBackup`: two providers, so a provider-scoped download can be told apart from a full one.
fn seed_scoped_backup(state: &busbar_api::ApiState) {
    exec(state, r#"
        INSERT INTO providerConnections (id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt)
         VALUES ('conn-openai', 'openai', 'apikey', 'OpenAI', 'a@b.c', 1, 1, '{"apiKey":"***"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
        INSERT INTO providerConnections (id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt)
         VALUES ('conn-anthropic', 'anthropic', 'apikey', 'Anthropic', 'd@e.f', 1, 1, '{"apiKey":"***"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
        INSERT INTO providerNodes (id, type, name, data, createdAt, updatedAt)
         VALUES ('openai', 'custom', 'OpenAI node', '{"baseUrl":"https://api.openai.com/v1"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
        INSERT INTO combos (id, name, kind, models, createdAt, updatedAt)
         VALUES ('combo-1', 'fast', 'fallback', '["gpt"]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
        INSERT INTO apiKeys (id, key, name, machineId, isActive, createdAt)
         VALUES ('key-1', 'sk-cli-1', 'cli', 'm1', 1, '2026-01-01T00:00:00Z');
        INSERT INTO proxyPools (id, isActive, testStatus, data, createdAt, updatedAt)
         VALUES ('pool-1', 1, 'passed', '{"type":"http","proxyUrl":"http://127.0.0.1:8080"}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
    "#);
}

/// Go `g05FixturePayload`: the migration rehearsal corpus.
fn g05_fixture() -> Value {
    json!({
        "settings": {"providerOverrides": {"conn-big": {"headers": {"X-Oversize": "v".repeat(9000)}}}},
        "providerConnections": [
            {"id": "conn-1", "provider": "openai", "authType": "api-key", "name": "main", "isActive": true},
            {"id": "conn-big", "provider": "anthropic", "authType": "api-key", "name": "big", "isActive": true}
        ],
        "proxyPools": [{"id": "pool-1", "name": "primary", "isActive": true}],
        "apiKeys": [
            {"id": "k-open", "key": "sk-open-000000000000", "name": "open", "isActive": true, "access": {"restricted": false, "allow": []}},
            {"id": "k-empty", "key": "sk-empty-00000000000", "name": "empty", "isActive": true, "access": {"restricted": true, "allow": []}},
            {"id": "k-list", "key": "sk-list-000000000000", "name": "list", "isActive": true, "access": {"restricted": true, "allow": ["gpt-4o", "claude-3"]}},
            // malformed: no id, skipped by the import loop
            {"key": "sk-no-id-0000000000", "isActive": true},
            // malformed: wrong type for the access object, falls back to allowedModels
            {"id": "k-odd", "key": "sk-odd-0000000000000", "isActive": true, "access": "not-an-object", "allowedModels": ["legacy-model"]}
        ],
        "combos": [{"id": "combo-1", "name": "grants", "kind": "chat", "models": ["k-list:gpt-4o"]}],
        "modelAliases": {"fast": {"provider": "openai", "model": "gpt-4o-mini"}}
    })
}

// go: internal/handlers/dashboard/settings_test.go::TestHandleProxyTest_ValidatesTestURLAndHonorsContext
#[tokio::test]
async fn proxy_test_rejects_bad_urls_and_honors_request_deadline() {
    let (_file, mut state) = state();
    let directory = tempdir().unwrap();
    with_data_dir(&mut state, directory.path());
    for bad_url in ["file:///etc/passwd", "not-a-url", "ftp://example.com"] {
        let body = json!({"proxyUrl":"http://127.0.0.1:8080","testUrl":bad_url});
        let response = call(&state, "POST", "/api/settings/proxy-test", Some(&body.to_string())).await;
        assert_eq!(response.status.as_u16(), 400, "{bad_url}: {}", response.text());
        assert!(response.text().contains("Invalid test URL"), "{bad_url}: {}", response.text());
    }
    // The proxy accepts the connection and never answers; the request's own deadline must end the call.
    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = upstream.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = upstream.accept().await {
            held.push(stream);
        }
    });
    let body = json!({"proxyUrl":format!("http://{address}"),"testUrl":"http://example.com","timeoutMs":3000});
    let mut request = crate::support::request("POST", "/api/settings/proxy-test", Some(&body.to_string()));
    request.extensions_mut().insert(tokio::time::Instant::now() + std::time::Duration::from_millis(50));
    let started = std::time::Instant::now();
    let response = send(&state, Group::Dashboard, request).await;
    assert!(started.elapsed() < std::time::Duration::from_secs(1), "proxy test ignored the request deadline, took {:?}", started.elapsed());
    assert_eq!(response.status.as_u16(), 500, "{}", response.text());
    assert!(response.text().contains("context deadline exceeded"), "expected context deadline exceeded in body, got {}", response.text());
    server.abort();
}

// go: internal/handlers/dashboard/settings_database_scope_test.go::TestExportDatabase_ScopeByProvider
#[tokio::test]
async fn database_export_filters_connections_and_nodes_by_provider() {
    let (_file, state) = state();
    seed_scoped_backup(&state);
    let payload = export_db(&state, "?scope=providers&provider=openai").await;
    let connections = payload["providerConnections"].as_array().unwrap();
    assert_eq!(connections.len(), 1, "expected 1 exported connection, got {}", payload["providerConnections"]);
    assert_eq!(connections[0]["id"], "conn-openai");
    assert_eq!(payload["providerNodes"].as_array().unwrap().len(), 1, "expected 1 exported node, got {}", payload["providerNodes"]);
    assert_eq!(payload["scope"]["providers"], json!(["openai"]));
}

// go: internal/handlers/dashboard/settings_import_bool_bind_test.go::TestSettingsImportBindsIsActiveAsBool
#[tokio::test]
async fn database_import_restores_boolean_active_fields_and_integer_cutoff() {
    let (_file, state) = state();
    let payload = json!({
        "providerConnections":[
            {"id":"c11-off","provider":"openai","authType":"oauth","name":"off","isActive":false,"data":"{}"},
            {"id":"c11-on","provider":"openai","authType":"oauth","name":"on","isActive":true,"data":"{}"},
            {"id":"c11-default","provider":"openai","authType":"oauth","name":"default","data":"{}"}
        ],
        "proxyPools":[{"id":"c11-pool-off","isActive":false,"data":"{}"}],
        "apiKeys":[{"id":"c11-key-on","key":"sk-c11-key-abcdefghijklmnop","name":"key","isActive":true,"hardCutoff":false}]
    });
    let response = import_db(&state, &payload).await;
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());
    for (id, expected) in [("c11-off",0), ("c11-on",1), ("c11-default",1)] {
        assert_eq!(state.repo.get_provider_connection_by_id(id).unwrap().unwrap().is_active, expected, "connection {id}");
    }
    let pool_active: i64 = state.db.with(|conn| conn.query_row("SELECT isActive FROM proxyPools WHERE id='c11-pool-off'", [], |row| row.get(0)).map_err(|error| busbar_db::Error::Db(error.to_string()))).unwrap();
    assert_eq!(pool_active, 0);
    let (key_active, cutoff): (i64, i64) = state.db.with(|conn| conn.query_row("SELECT isActive, hardCutoff FROM apiKeys WHERE id='c11-key-on'", [], |row| Ok((row.get(0)?,row.get(1)?))).map_err(|error| busbar_db::Error::Db(error.to_string()))).unwrap();
    assert_eq!(key_active, 1);
    assert_eq!(cutoff, 0);
}

// go: internal/handlers/dashboard/settings_database_scope_validation_test.go::TestExportDatabase_RejectsInvalidScope
#[tokio::test]
async fn database_export_rejects_every_malformed_scope_query() {
    let (_file, state) = state();
    for query in ["scope=", "scope=providers,", "provider=%20", "scope=providers&provider=", "scope=providers&scope=typo", "provider=%zz"] {
        let response = db_request(&state, "GET", &format!("/api/settings/database?{query}"), None).await;
        assert_eq!(response.status.as_u16(), 400, "{query}: {}", response.text());
    }
}

// go: internal/handlers/dashboard/settings_backup_test.go::TestAutoBackupDefaultsOnKeepSeven
#[test]
fn settings_default_auto_backup_enabled_and_keep_seven() {
    let (_file, state) = state();
    let settings = busbar_db::settings::get_settings(&state.db).unwrap();
    assert!(settings.auto_backup_enabled);
    assert_eq!(settings.auto_backup_keep, 7);
}

// go: internal/handlers/dashboard/settings_backup_test.go::TestRunAutoBackupPassWritesOneDailySnapshotPerDay
#[tokio::test]
async fn auto_backup_pass_writes_one_daily_snapshot_and_is_idempotent() {
    let (_file, mut state) = state();
    let directory = tempdir().unwrap();
    with_data_dir(&mut state, directory.path());
    assert_eq!(busbar_api::system::auto_backup_pass(&state).await.unwrap(), 1);
    assert_eq!(busbar_api::system::auto_backup_pass(&state).await.unwrap(), 0);
    let files = std::fs::read_dir(directory.path().join("backups")).unwrap().map(Result::unwrap).collect::<Vec<_>>();
    assert_eq!(files.len(), 1);
}

// go: internal/handlers/dashboard/settings_backup_test.go::TestRunAutoBackupPassDisabledWritesNothing
#[tokio::test]
async fn disabled_auto_backup_has_no_daily_snapshot() {
    let (_file, mut state) = state();
    let directory = tempdir().unwrap();
    with_data_dir(&mut state, directory.path());
    state.repo.update_settings_raw(json!({"autoBackupEnabled":false,"autoBackupKeep":7}).as_object().unwrap()).unwrap();
    let settings = busbar_db::settings::get_settings(&state.db).unwrap();
    assert!(!settings.auto_backup_enabled);
    assert_eq!(busbar_api::system::auto_backup_pass(&state).await.unwrap(), 0);
    assert!(!directory.path().join("backups").exists());
}



// go: internal/handlers/dashboard/settings_backup_test.go::TestSnapshotParallelWrites
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_snapshot_writes_serialize_and_keep_the_newest_three() {
    use busbar_api::system::snapshot::{LOCK, is_complete, write_snapshot};
    let (_file, state) = state();
    let directory = tempdir().unwrap();
    let snapshots = directory.path().join("backups");
    let workers = (0..16).map(|_| {
        let (state, snapshots) = (state.clone(), snapshots.clone());
        tokio::spawn(async move {
            // Go `writeSnapshot`: export and publish happen under the snapshot lock.
            let _guard = LOCK.lock().await;
            let payload = busbar_api::system::export_payload(&state).await.unwrap();
            tokio::task::spawn_blocking(move || write_snapshot(&snapshots, "busbar-safety-", &payload, 3).unwrap()).await.unwrap()
        })
    }).collect::<Vec<_>>();
    let mut paths = Vec::new();
    for worker in workers { paths.push(worker.await.unwrap()); }
    paths.sort();
    let mut unique = paths.clone();
    unique.dedup();
    assert_eq!(unique.len(), 16, "duplicate snapshot paths: {paths:?}");
    let mut survivors = std::fs::read_dir(&snapshots).unwrap().map(|entry| entry.unwrap().path()).collect::<Vec<_>>();
    survivors.sort();
    assert_eq!(survivors, paths[13..], "survivors differ from the newest three");
    assert!(survivors.iter().all(|path| is_complete(path)));
}

// go: internal/handlers/dashboard/settings_backup_test.go::TestSnapshotDailyRecoversFromInterruptedWrite
#[tokio::test]
async fn daily_backup_pass_recovers_from_an_interrupted_snapshot_write() {
    let (_file, mut state) = state();
    let directory = tempdir().unwrap();
    with_data_dir(&mut state, directory.path());
    let backups = directory.path().join("backups");
    std::fs::create_dir_all(&backups).unwrap();
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.9f");
    let partial = backups.join(format!("busbar-daily-{stamp}.json"));
    std::fs::write(&partial, br#"{"settings":"#).unwrap();
    assert_eq!(busbar_api::system::auto_backup_pass(&state).await.unwrap(), 1);
    let files = std::fs::read_dir(&backups).unwrap().map(|entry| entry.unwrap().path()).filter(|path| path.file_name().unwrap().to_str().unwrap().starts_with("busbar-daily-")).collect::<Vec<_>>();
    assert_eq!(files.len(), 2, "want one completed snapshot alongside the interrupted one, got {files:?}");
    assert!(files.iter().any(|path| busbar_api::system::snapshot::is_complete(path)));
    assert_eq!(std::fs::read(&partial).unwrap(), br#"{"settings":"#, "interrupted snapshot overwritten");
    // Today now has a completed snapshot, so the next pass is a no-op.
    assert_eq!(busbar_api::system::auto_backup_pass(&state).await.unwrap(), 0);
}

// go: internal/handlers/dashboard/settings_test.go::TestHandleImportDatabase_LegacyZipArchive
#[tokio::test]
async fn database_import_accepts_legacy_zip_archive() {
    use std::io::Write as _;
    let (_file, state) = state();
    let payload = r#"{"settings":{"requireLogin":true},"providerConnections":[{"id":"c11-conn-zip","provider":"deepseek","authType":"apikey","isActive":true,"priority":1,"apiKey":"sk-c11-zip"}],"customModels":[]}"#;
    let archive = |name: &str, body: &[u8]| {
        let mut buffer = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(&mut buffer);
        writer.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        writer.write_all(body).unwrap();
        writer.finish().unwrap();
        buffer.into_inner()
    };
    let post = |bytes: Vec<u8>| {
        let request = axum::http::Request::builder()
            .method("POST")
            .uri("/api/settings/database")
            .header(busbar_auth::CLI_TOKEN_HEADER, "cli-secret")
            .header("content-type", "application/zip")
            .body(axum::body::Body::from(bytes))
            .unwrap();
        crate::support::send(&state, crate::support::Group::Dashboard, request)
    };
    let response = post(archive("busbar-backup.json", payload.as_bytes())).await;
    assert_eq!(response.status.as_u16(), 200, "import zip failed: {}", response.text());
    let data: String = state.db.with(|conn| conn.query_row("SELECT data FROM providerConnections WHERE id='c11-conn-zip'", [], |row| row.get(0)).map_err(|error| busbar_db::Error::Db(error.to_string()))).unwrap();
    assert!(data.contains("sk-c11-zip"), "expected restored connection with sk-c11-zip, got {data}");
    for (case, bytes, message) in [
        ("corrupt archive", b"PK\x03\x04 not a zip".to_vec(), "Invalid zip archive"),
        ("no json entry", archive("notes.txt", payload.as_bytes()), "No json file found inside zip archive"),
        ("bad json entry", archive("backup.JSON", b"[1]"), "Invalid database payload inside zip"),
    ] {
        let response = post(bytes).await;
        assert_eq!(response.status.as_u16(), 400, "{case}: {}", response.text());
        assert!(response.text().contains(message), "{case}: {}", response.text());
    }
}

// go: internal/handlers/dashboard/settings_database_scope_validation_test.go::TestImportDatabase_ForeignIDRollback
#[tokio::test]
async fn database_import_rolls_back_when_a_scoped_row_collides_with_a_foreign_id() {
    let (_file, mut state) = state();
    let directory = tempdir().unwrap();
    with_data_dir(&mut state, directory.path());
    let (own, other) = ("c11-own-provider", "c11-other-provider");
    for id in [own, other] {
        state.db.with(|conn| conn.execute("INSERT INTO providerConnections(id,provider,authType,name,data,createdAt,updatedAt) VALUES(?1,?1,'oauth','original','{}','2026-01-01','2026-01-01')", [id]).map(|_| ()).map_err(|error| busbar_db::Error::Db(error.to_string()))).unwrap();
    }
    let rows = [json!({"id":own,"provider":own,"name":"changed"}), json!({"id":other,"provider":own,"name":"collision"})];
    let mut payload = json!({"scope":{"sections":["providers"],"providers":[own]},"providerConnections":rows,"providerNodes":[]});
    let response = import_db(&state, &payload).await;
    assert_eq!(response.status.as_u16(), 400, "collision imported: {}", response.text());
    let original: i64 = state.db.with(|conn| conn.query_row("SELECT COUNT(*) FROM providerConnections WHERE id IN (?1,?2) AND provider=id AND name='original'", [own, other], |row| row.get(0)).map_err(|error| busbar_db::Error::Db(error.to_string()))).unwrap();
    assert_eq!(original, 2, "rollback retained {original}/2 original rows");
    payload["providerConnections"] = json!(rows[..1]);
    let response = import_db(&state, &payload).await;
    assert_eq!(response.status.as_u16(), 200, "valid replacement failed: {}", response.text());
    assert_eq!(state.repo.get_provider_connection_by_id(own).unwrap().unwrap().name.as_deref(), Some("changed"));
}

// go: internal/handlers/dashboard/settings_database_scope_validation_test.go::TestImportDatabase_SerializesSnapshotThroughCommit
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_holds_the_snapshot_lock_from_safety_snapshot_through_commit() {
    let (_file, mut state) = state();
    let directory = tempdir().unwrap();
    with_data_dir(&mut state, directory.path());
    let backups = directory.path().join("backups");
    let sleep = |millis| tokio::time::sleep(std::time::Duration::from_millis(millis));
    let guard = busbar_api::system::snapshot::LOCK.lock().await;
    let first = tokio::spawn({
        let state = state.clone();
        async move { import_db(&state, &json!({"providerConnections":[]})).await }
    });
    sleep(60).await;
    assert!(!first.is_finished(), "import ran while another writer held the snapshot lock");
    assert!(!backups.exists(), "import wrote its safety snapshot without the snapshot lock");
    drop(guard);
    let response = first.await.unwrap();
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());

    // A slow trigger keeps the restore transaction busy after the safety snapshot is on disk: the
    // snapshot lock must still be held there, until the commit.
    for index in 0..400 {
        state.repo.set_kv("c11-slow", &format!("row-{index}"), "{}").unwrap();
    }
    exec(&state, "CREATE TRIGGER c11_slow AFTER INSERT ON providerConnections BEGIN SELECT count(*) FROM kv a, kv b, kv c; END;");
    let slow = json!({"providerConnections":[{"id":"c11-slow","provider":"openai","authType":"apikey"}]});
    let snapshots = || std::fs::read_dir(&backups).map_or(0, |files| files.filter_map(Result::ok).filter(|file| file.file_name().to_string_lossy().ends_with(".json")).count());
    let before = snapshots();
    let second = tokio::spawn({
        let state = state.clone();
        async move { import_db(&state, &slow).await }
    });
    for _ in 0..200 {
        if snapshots() > before { break; }
        sleep(10).await;
    }
    assert!(snapshots() > before, "second import never wrote its safety snapshot");
    assert!(!second.is_finished(), "restore finished before the check; the trigger did not slow it");
    assert!(busbar_api::system::snapshot::LOCK.try_lock().is_err(), "snapshot lock was released before the restore committed");
    let response = second.await.unwrap();
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());
    assert_eq!(connection_ids(&state), ["c11-slow"]);
}

// go: internal/handlers/dashboard/settings_database_scope_validation_test.go::TestImportDatabase_RejectsInvalidScope
#[tokio::test]
async fn database_import_rejects_every_malformed_scope_shape_without_mutation() {
    let cases = [
        ("null", json!(null)),
        ("not an object", json!("apiKeys")),
        ("empty", json!({})),
        ("unknown field", json!({"sections":["providers"],"provider":["openai"]})),
        ("unknown section", json!({"sections":["connections"]})),
        ("mixed sections", json!({"sections":["providers","typo"]})),
        ("empty sections", json!({"sections":[]})),
        ("not a list", json!({"sections":"providers"})),
        ("null providers", json!({"sections":["providers"],"providers":null})),
        ("empty providers", json!({"sections":["providers"],"providers":[]})),
        ("blank provider", json!({"providers":[" "]})),
        ("mixed types", json!({"providers":["openai",123]})),
    ];
    for (name, scope) in cases {
        let (_file, mut state) = state();
        let directory = tempdir().unwrap();
        with_data_dir(&mut state, directory.path());
        seed_scoped_backup(&state);
        let before = export_db(&state, "").await;
        let response = import_db(&state, &json!({"scope":scope,"providerConnections":[]})).await;
        assert_eq!(response.status.as_u16(), 400, "{name}: {}", response.text());
        assert_eq!(before, export_db(&state, "").await, "{name}: invalid scope changed live data; remaining connections: {:?}", connection_ids(&state));
    }
}

// go: internal/handlers/dashboard/settings_database_scope_validation_test.go::TestDatabase_ProviderOnlyScope
#[tokio::test]
async fn provider_only_scope_download_restores_only_that_provider() {
    let (_file, mut state) = state();
    let directory = tempdir().unwrap();
    with_data_dir(&mut state, directory.path());
    seed_scoped_backup(&state);
    let want = export_db(&state, "?scope=providers&provider=openai").await;
    assert_eq!(export_db(&state, "?provider=openai").await, want, "provider-only export differs from a providers-section export");

    // Older provider-only downloads also carried unrelated sections. They must not roll back live
    // changes when importing the selected provider.
    let mut legacy = export_db(&state, "").await;
    legacy["scope"] = json!({"providers":["openai"]});
    legacy["providerConnections"] = want["providerConnections"].clone();
    exec(&state, "UPDATE combos SET name='live'; UPDATE providerConnections SET name='changed'");
    let response = import_db(&state, &legacy).await;
    assert_eq!(response.status.as_u16(), 200, "import failed: {}", response.text());
    let matched = count(&state, "SELECT (SELECT count(*) FROM combos WHERE name='live') + (SELECT count(*) FROM providerConnections WHERE (id='conn-openai' AND name='OpenAI') OR (id='conn-anthropic' AND name='changed'))");
    assert_eq!(matched, 3, "matched {matched}/3: wanted restored OpenAI, untouched Anthropic and live combo");
}

// go: internal/handlers/dashboard/settings_database_scope_validation_test.go::TestImportDatabase_RequiresSelectedPayloads
#[tokio::test]
async fn database_import_rejects_missing_null_and_wrong_typed_selected_payloads() {
    for (query, key) in [
        ("provider=openai", "providerConnections"), ("provider=openai", "providerNodes"),
        ("scope=providers", "providerConnections"), ("scope=apiKeys,combos", "apiKeys"),
        ("scope=combos", "combos"), ("scope=proxyPools", "proxyPools"),
        ("scope=settings", "settings"), ("scope=settings", "customModels"), ("scope=settings", "pricing"),
    ] {
        let (_file, mut state) = state();
        let directory = tempdir().unwrap();
        with_data_dir(&mut state, directory.path());
        seed_scoped_backup(&state);
        let before = export_db(&state, "").await;
        let mut payload = export_db(&state, &format!("?{query}")).await;
        if query == "provider=openai" {
            payload["scope"] = json!({"providers":["openai"]});
        }
        for kind in ["missing", "null", "wrong type"] {
            match kind {
                "missing" => { payload.as_object_mut().unwrap().remove(key); }
                "null" => payload[key] = Value::Null,
                _ => payload[key] = json!("wrong"),
            }
            let response = import_db(&state, &payload).await;
            assert_eq!(response.status.as_u16(), 400, "{query}/{key}/{kind}: status {}, remaining connections: {:?}; want 400 and no changes", response.status, connection_ids(&state));
            assert_eq!(before, export_db(&state, "").await, "{query}/{key}/{kind}: payload changed live data");
        }
    }
}

// go: internal/handlers/dashboard/settings_database_scope_validation_test.go::TestImportDatabase_RejectsInvalidScopedRowID
#[tokio::test]
async fn database_import_rejects_scoped_rows_without_nonblank_ids_before_snapshot() {
    for (section, key, id) in [
        ("apiKeys", "apiKeys", None), ("apiKeys", "apiKeys", Some(json!(123))), ("apiKeys", "apiKeys", Some(json!(" \t"))),
        ("providers", "providerConnections", None), ("providers", "providerNodes", None),
        ("combos", "combos", None), ("proxyPools", "proxyPools", None), ("settings", "customModels", None),
    ] {
        let (_file, mut state) = state();
        let directory = tempdir().unwrap();
        with_data_dir(&mut state, directory.path());
        seed_scoped_backup(&state);
        state.repo.set_kv("customModels", "test|demo|llm", r#"{"providerAlias":"test","id":"demo"}"#).unwrap();
        exec(&state, "INSERT INTO api_key_model_access(api_key_id, model, created_at) VALUES ('key-1', 'demo', '2026-01-01')");
        let before = export_db(&state, "").await;
        let mut payload = export_db(&state, &format!("?scope={section}")).await;
        let rows = payload[key].as_array_mut().unwrap();
        let row = rows.last_mut().unwrap().as_object_mut().unwrap();
        match id {
            None => { row.remove("id"); }
            Some(id) => { row.insert("id".into(), id); }
        }
        let response = import_db(&state, &payload).await;
        assert_eq!(response.status.as_u16(), 400, "{section}/{key}: status {}; want 400 before taking a safety snapshot", response.status);
        assert_eq!(safety_snapshots(directory.path()), 0, "{section}/{key}: wrote a safety snapshot");
        assert_eq!(before, export_db(&state, "").await, "{section}/{key}: invalid scoped row changed the database");
    }
}

// go: internal/handlers/dashboard/settings_database_scope_validation_test.go::TestImportDatabase_RejectsOutOfScopeProviders
#[tokio::test]
async fn database_import_rejects_out_of_scope_provider_rows_without_changes() {
    for (name, key, row) in [
        ("foreign connection", "providerConnections", json!({"id":"new","provider":"anthropic"})),
        ("foreign node", "providerNodes", json!({"id":"anthropic"})),
        ("foreign connection ID", "providerConnections", json!({"id":"conn-anthropic","provider":"openai"})),
        ("missing ID", "providerConnections", json!({"provider":"openai"})),
        ("malformed node", "providerNodes", json!("not a row")),
    ] {
        let (_file, mut state) = state();
        let directory = tempdir().unwrap();
        with_data_dir(&mut state, directory.path());
        seed_scoped_backup(&state);
        let before = export_db(&state, "").await;
        let mut payload = export_db(&state, "?scope=providers&provider=openai").await;
        payload[key].as_array_mut().unwrap().push(row);
        let response = import_db(&state, &payload).await;
        assert_eq!(response.status.as_u16(), 400, "{name}: status {}, want 400", response.status);
        assert_eq!(before, export_db(&state, "").await, "{name}: out-of-scope restore changed live data");
    }
}

// go: internal/handlers/dashboard/settings_database_scope_validation_test.go::TestImportDatabase_ExplicitEmptyScopeData
#[tokio::test]
async fn database_import_accepts_explicit_empty_scope_and_preserves_unselected_data_and_secrets() {
    let (_file, mut state) = state();
    let directory = tempdir().unwrap();
    with_data_dir(&mut state, directory.path());
    let providers = export_db(&state, "?provider=openai").await;
    let settings = export_db(&state, "?scope=settings").await;
    let keys = export_db(&state, "?scope=apiKeys").await;
    seed_scoped_backup(&state);
    let mut full_keys = export_db(&state, "?scope=apiKeys").await;
    full_keys["apiKeys"][0]["note"] = json!("synthetic");
    for payload in [&keys, &full_keys] {
        let response = import_db(&state, payload).await;
        assert_eq!(response.status.as_u16(), 200, "scoped API key round trip failed: {}", response.text());
        assert_eq!(*payload, export_db(&state, "?scope=apiKeys").await, "scoped API key round trip failed");
    }
    state.repo.update_settings_raw(json!({"password":"synthetic","theme":"dark"}).as_object().unwrap()).unwrap();
    for payload in [&providers, &settings] {
        let response = import_db(&state, payload).await;
        assert_eq!(response.status.as_u16(), 200, "empty export rejected: {}", response.text());
    }
    assert_eq!(connection_ids(&state), ["conn-anthropic"], "remaining connections; want only Anthropic");
    let live = state.repo.get_settings_raw().unwrap();
    assert!(live.get("password") == Some(&json!("synthetic")) && live.get("theme").is_none_or(Value::is_null), "empty settings restore should clear theme but preserve live password: {live:?}");
}

// go: internal/handlers/dashboard/settings_import_g05_test.go::TestG05ImportHonoursNodeAccessField
#[tokio::test]
async fn database_import_restores_node_access_restrictions() {
    let (_file, state) = state();
    let payload = json!({"apiKeys":[
        {"id":"c11-empty","key":"sk-c11-empty-abcdefghijklmnop","name":"empty","isActive":true,"access":{"restricted":true,"allow":[]}},
        {"id":"c11-list","key":"sk-c11-list-abcdefghijklmnop","name":"list","isActive":true,"access":{"restricted":true,"allow":["gpt-4o"]}},
        {"id":"c11-open","key":"sk-c11-open-abcdefghijklmnop","name":"open","isActive":true,"access":{"restricted":false,"allow":[]}}
    ]});
    let response = import_db(&state, &payload).await;
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());
    assert_eq!(state.repo.get_allowed_models("c11-empty").unwrap(), ["!*"]);
    assert_eq!(state.repo.get_allowed_models("c11-list").unwrap(), ["gpt-4o"]);
    assert!(state.repo.get_allowed_models("c11-open").unwrap().is_empty());
}

// go: internal/handlers/dashboard/settings_import_g05_test.go::TestG05ImportAcceptsAllowlist
#[tokio::test]
async fn database_import_stores_legacy_allowed_models() {
    let (_file, state) = state();
    let payload = json!({"apiKeys":[{"id":"c11-allowlist","key":"sk-c11-allowlist-abcdefghijklmnop","name":"legacy","isActive":true,"allowedModels":["gpt-4o"]}]});
    let response = import_db(&state, &payload).await;
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());
    assert_eq!(state.repo.get_allowed_models("c11-allowlist").unwrap(), ["gpt-4o"]);
}

// go: internal/handlers/dashboard/settings_import_g05_test.go::TestG05ImportDryRunWritesNothing
#[tokio::test]
async fn database_import_dry_run_reports_counts_without_mutation() {
    let (_file, mut state) = state();
    let directory = tempdir().unwrap();
    with_data_dir(&mut state, directory.path());
    exec(&state, "INSERT INTO apiKeys (id, key, name, machineId, isActive, createdAt) VALUES ('live-1','sk-live','live','m1',1,'2026-01-01T00:00:00Z')");
    let payload = json!({"apiKeys":[{"id":"key-1","key":"sk-cli-1","name":"cli","isActive":true,"access":{"restricted":true,"allow":["gpt-4o"]}}]});
    let response = db_request(&state, "POST", "/api/settings/database?dryRun=1", Some(&payload)).await;
    assert_eq!(response.status.as_u16(), 200, "dry run failed: {}", response.text());
    assert_eq!(count(&state, "SELECT COUNT(*) FROM apiKeys WHERE id = 'live-1'"), 1, "dry run deleted the live key");
    assert_eq!(count(&state, "SELECT COUNT(*) FROM apiKeys WHERE id = 'key-1'"), 0, "dry run wrote the imported key");
    assert_eq!(count(&state, "SELECT COUNT(*) FROM api_key_model_access"), 0, "dry run wrote access rows");
    let report = response.json();
    assert_eq!(report["dryRun"], true, "dry run response does not identify itself: {report}");
    assert!(report.get("apiKeys").is_some(), "dry run response carries no per-table counts: {report}");
    assert_eq!(report["apiKeys"], 1);
    assert_eq!(report["apiKeyAccess"]["restrictedList"], 1);
    assert!(!directory.path().join("backups").exists(), "dry run wrote a safety snapshot");
}

// go: internal/handlers/dashboard/settings_import_g05_test.go::TestG05ImportWarnsOnIncompatibleHeaderLimit
#[tokio::test]
async fn database_import_dry_run_warns_for_oversize_override_header() {
    let (_file, state) = state();
    let value = "v".repeat(busbar_db::settings::MAX_OVERRIDE_HEADER_VALUE_SIZE + 1);
    let payload = json!({"settings":{"providerOverrides":{"c11-connection":{"headers":{"X-C11-Big":value}}}}});
    let response = db_request(&state, "POST", "/api/settings/database?dryRun=1", Some(&payload)).await;
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());
    let report = response.json();
    let warning = &report["warnings"][0];
    assert_eq!(warning["code"], "incompatible_header_limit");
    assert_eq!(warning["connectionId"], "c11-connection");
    assert_eq!(warning["headerName"], "X-C11-Big");
    assert_eq!(warning["length"], value.len());
}

// go: internal/handlers/dashboard/settings_import_g05_test.go::TestG05ExportEmitsBothAccessShapes
#[tokio::test]
async fn database_export_emits_both_legacy_and_node_access_shapes() {
    let (_file, state) = state();
    for (id, models) in [
        ("c11-open", vec![]),
        ("c11-empty", vec!["!*".to_owned()]),
        ("c11-list", vec!["gpt-4o".to_owned()]),
    ] {
        state.repo.create_api_key(busbar_db::repo::CreateApiKeyParams { id: id.into(), key: format!("sk-{id}-abcdefghijklmnop"), name: Some(id.into()), machine_id: Some("c11-machine".into()), key_display: None, token_quota: 0, context_limit: 0 }).unwrap();
        if !models.is_empty() { state.repo.set_allowed_models(id, &models).unwrap(); }
    }
    let response = db_request(&state, "GET", "/api/settings/database", None).await;
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());
    let payload = response.json();
    for (id, restricted, expected_allow) in [("c11-open", false, json!([])), ("c11-empty", true, json!([])), ("c11-list", true, json!(["gpt-4o"]))] {
        let row = payload["apiKeys"].as_array().unwrap().iter().find(|row| row["id"] == id).unwrap();
        assert!(row.get("allowedModels").is_some(), "{id} missing legacy allowedModels");
        assert_eq!(row["access"]["restricted"], restricted, "{id}");
        assert_eq!(row["access"]["allow"], expected_allow, "{id}");
        assert!(row["allowedModels"].is_array(), "{id} legacy allowlist is not an array");
    }
}

// go: internal/handlers/dashboard/settings_g05_rehearsal_test.go::TestG05RehearsalFailureKeepsTargetUnchanged
#[tokio::test]
async fn database_import_rolls_back_after_restore_constraint_failure() {
    let (_file, state) = state();
    state.repo.create_api_key(busbar_db::repo::CreateApiKeyParams { id: "c11-live-key".into(), key: "sk-c11-live-key-abcdefghijklmnop".into(), name: Some("live".into()), machine_id: Some("c11-machine".into()), key_display: None, token_quota: 0, context_limit: 0 }).unwrap();
    let payload = json!({
        "apiKeys":[{"id":"c11-new-key","key":"sk-c11-new-key-abcdefghijklmnop","name":"new","isActive":true}],
        "providerConnections":[{"id":"c11-bad-connection","name":"missing provider"}]
    });
    let response = import_db(&state, &payload).await;
    assert_ne!(response.status.as_u16(), 200, "invalid provider connection unexpectedly imported");
    assert!(state.repo.get_api_key_by_id("c11-live-key").unwrap().is_some(), "failed import deleted live key");
    assert!(state.repo.get_api_key_by_id("c11-new-key").unwrap().is_none(), "failed import kept partial new key");
}


// go: internal/handlers/dashboard/settings_g05_rehearsal_test.go::TestG05RehearsalRoundTrip
#[tokio::test]
async fn database_import_g05_rehearsal_round_trip_is_dry_and_idempotent() {
    let (_file, mut state) = state();
    let directory = tempdir().unwrap();
    with_data_dir(&mut state, directory.path());
    let fixture = g05_fixture();
    let post = |dry_run: bool| db_request(&state, "POST", if dry_run { "/api/settings/database?dryRun=1" } else { "/api/settings/database" }, Some(&fixture));

    let dry = post(true).await;
    assert_eq!(dry.status.as_u16(), 200, "dry run failed: {}", dry.text());
    for (table, query) in [
        ("apiKeys", "SELECT COUNT(*) FROM apiKeys"),
        ("providerConnections", "SELECT COUNT(*) FROM providerConnections"),
        ("combos", "SELECT COUNT(*) FROM combos"),
        ("access", "SELECT COUNT(*) FROM api_key_model_access"),
    ] {
        let rows = count(&state, query);
        assert_eq!(rows, 0, "dry run wrote {rows} rows into {table}");
    }

    let applied = post(false).await;
    assert_eq!(applied.status.as_u16(), 200, "apply failed: {}", applied.text());
    let access = |key_id: &str| texts(&state, &format!("SELECT model FROM api_key_model_access WHERE api_key_id = '{key_id}' ORDER BY model"));
    assert_eq!(access("k-open"), Vec::<String>::new());
    assert_eq!(access("k-empty"), ["!*"]);
    assert_eq!(access("k-list"), ["claude-3", "gpt-4o"]);
    assert_eq!(access("k-odd"), ["legacy-model"]);
    assert_eq!(count(&state, "SELECT COUNT(*) FROM apiKeys"), 4, "the id-less row must be skipped, not inserted");

    // Apply again: the same corpus must converge on the same rows, not double them.
    let again = post(false).await;
    assert_eq!(again.status.as_u16(), 200, "second apply failed: {}", again.text());
    assert_eq!(count(&state, "SELECT COUNT(*) FROM apiKeys"), 4, "import is not idempotent");
    assert_eq!(count(&state, "SELECT COUNT(*) FROM api_key_model_access"), 4, "after re-apply access rows");
}


// go: internal/handlers/dashboard/settings_g05_rehearsal_test.go::TestG05RehearsalReportHasNoSecrets
#[tokio::test]
async fn database_import_dry_run_report_redacts_credentials_and_override_values() {
    let (_file, state) = state();
    let response = db_request(&state, "POST", "/api/settings/database?dryRun=1", Some(&g05_fixture())).await;
    assert_eq!(response.status.as_u16(), 200, "dry run failed: {}", response.text());
    let report = response.text();
    for secret in ["sk-open-000000000000", "sk-empty-00000000000", "sk-list-000000000000", &"v".repeat(9000)] {
        assert!(!report.contains(secret), "dry-run report contains a credential value ({} chars)", secret.len());
    }
    // The warning must still name what is wrong, or an operator cannot act on it.
    assert!(report.contains("incompatible_header_limit") && report.contains("X-Oversize"), "report dropped the over-limit header warning: {report}");
}
