//! Go dashboard handler tests (`internal/handlers/dashboard/*_test.go`), ported 1:1.

pub(crate) use crate::admin::test_support::{call, test_state};
use serde_json::{Value, json};

mod providers_client;
mod usage_providers;

/// Go `repo.CreateProviderConnection(ctx, id, provider, authType, name, key)`.
pub(crate) fn seed_conn(
    state: &crate::ApiState,
    id: &str,
    provider: &str,
    auth_type: &str,
    name: &str,
    key: &str,
) {
    let data = json!({"apiKey": key})
        .as_object()
        .cloned()
        .unwrap_or_default();
    state
        .repo
        .create_provider_connection(id, provider, auth_type, name, None, &data)
        .unwrap();
}

pub(crate) fn set_data(state: &crate::ApiState, id: &str, data: &Value) {
    state
        .repo
        .update_connection_data_context(id, &data.to_string())
        .unwrap();
}

/// Go `repo.RawDB().Exec(sql)`.
pub(crate) fn exec_sql(state: &crate::ApiState, sql: &str) {
    state
        .db
        .with(|conn| {
            conn.execute_batch(sql)
                .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            Ok(())
        })
        .unwrap();
}
