use super::super::test_support::test_state;

// go: internal/handlers/dashboard/apikeys_limits_test.go::TestCreateApiKeyAtomicityOnFailure
#[tokio::test]
async fn api2_create_api_key_rolls_back_when_policy_update_fails() {
    let (_file, state) = test_state();
    state.db.with(|conn| {
        conn.execute_batch("CREATE TRIGGER reject_api_key_quota BEFORE UPDATE OF tokenQuota ON apiKeys BEGIN SELECT RAISE(ABORT, 'quota update rejected'); END;")
            .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
        Ok(())
    }).unwrap();

    let result = state.repo.create_api_key(busbar_db::repo::CreateApiKeyParams {
        id: "atomic-fail-id".into(),
        key: "sk-atomic-fail-key-0000000000000000".into(),
        name: Some("Atomic Fail Key".into()),
        machine_id: None,
        key_display: None,
        token_quota: 500_000,
        context_limit: 64_000,
    });
    assert!(result.is_err());
    assert!(
        state
            .repo
            .get_api_key_by_id("atomic-fail-id")
            .unwrap()
            .is_none()
    );
}
