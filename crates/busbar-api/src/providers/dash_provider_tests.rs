//! Go dashboard provider tests that need the probe-stub transport (`internal/handlers/dashboard`).

use serde_json::Map;

use super::{
    tests::test_state, validate_probe::stub::with_probe_stub,
    vendor_validate::validate_provider_key,
};

// go: internal/handlers/dashboard/usage_commandcode_test.go::TestValidateCommandCodeKey_WhoamiProbe
#[tokio::test]
async fn validate_command_code_key_whoami_probe() {
    let (_file, state) = test_state();
    let guard = with_probe_stub(|_, call| {
        // The old generic probe dialed /alpha/generate; the dedicated probe must not.
        assert!(
            call.url.contains("/alpha/whoami"),
            "unexpected probe path {}",
            call.url
        );
        if call.header("Authorization") == "Bearer good-key" {
            Ok((200, br#"{"org":{}}"#.to_vec()))
        } else {
            Ok((401, Vec::new()))
        }
    });
    let cfg = busbar_providers::registry::get("commandcode").expect("commandcode preset");
    let client = reqwest::Client::new();
    let good =
        validate_provider_key(&state, &client, "commandcode", cfg, "good-key", &Map::new()).await;
    assert!(good.valid && good.supported, "valid key rejected: {good:?}");
    let bad =
        validate_provider_key(&state, &client, "commandcode", cfg, "bad-key", &Map::new()).await;
    assert!(!bad.valid, "{bad:?}");
    assert_eq!(bad.message, "Invalid API key");
    assert_eq!(guard.calls().len(), 2);
}

mod nodes {
    use axum::http::StatusCode;
    use serde_json::{Value, json};

    use crate::{
        ApiState,
        admin::test_support::{call, test_state},
        providers::{
            node_id::{
                MAX_DERIVED_PREFIX_LENGTH, NODE_ID_PREFIXES, compose_provider_node_id,
                fill_blank_prefix, provider_node_prefix_conflict,
            },
            node_validate::test_override,
        },
    };

    async fn post_node(state: &ApiState, body: &str) -> (StatusCode, Value) {
        call(state, "POST", "/api/provider-nodes", Some(body)).await
    }

    async fn put_node(state: &ApiState, id: &str, body: &str) -> (StatusCode, Value) {
        call(
            state,
            "PUT",
            &format!("/api/provider-nodes/{id}"),
            Some(body),
        )
        .await
    }

    fn create_node(state: &ApiState, id: &str, node_type: &str, name: &str, data: &str) {
        let data = serde_json::from_str::<Value>(data).unwrap();
        state
            .repo
            .create_provider_node(id, Some(node_type), Some(name), data.as_object().unwrap())
            .unwrap();
    }

    fn stored_prefix(state: &ApiState, id: &str) -> String {
        let node = state
            .repo
            .get_provider_node_by_id(id)
            .unwrap()
            .unwrap_or_else(|| panic!("node {id} missing"));
        node.data["prefix"].as_str().unwrap_or_default().to_owned()
    }

    fn node_count(state: &ApiState) -> usize {
        state.repo.get_provider_nodes().unwrap().len()
    }

    // go: internal/handlers/dashboard/provider_nodes_prefix_test.go::TestHandleCreateProviderNode_RejectsPrefixTakenByRegistryAlias
    #[tokio::test]
    async fn create_rejects_prefix_taken_by_registry_alias() {
        for prefix in ["gh", "cbai", "oc", "cl"] {
            let (_f, state) = test_state();
            let body = format!(
                r#"{{"name":"Squatter","prefix":"{prefix}","urlSuffix":"squat","baseUrl":"https://squat.example/v1"}}"#
            );
            let (status, out) = post_node(&state, &body).await;
            assert_eq!(status, StatusCode::CONFLICT, "{prefix}: {out}");
            assert!(out.to_string().contains("PREFIX_CONFLICT"), "{out}");
            assert_eq!(
                node_count(&state),
                0,
                "the refusal must not leave a half-written row behind"
            );
        }
    }

    // go: internal/handlers/dashboard/provider_nodes_prefix_test.go::TestHandleCreateProviderNode_RejectsPrefixTakenByRegistryID
    #[tokio::test]
    async fn create_rejects_prefix_taken_by_registry_id() {
        let (_f, state) = test_state();
        let (status, out) = post_node(&state, r#"{"name":"Squatter","prefix":"openrouter","urlSuffix":"squat","baseUrl":"https://squat.example/v1"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT, "{out}");
    }

    // go: internal/handlers/dashboard/provider_nodes_prefix_test.go::TestHandleCreateProviderNode_RejectsPrefixTakenByAnotherNode
    #[tokio::test]
    async fn create_rejects_prefix_taken_by_another_node() {
        let (_f, state) = test_state();
        let (status, out) = post_node(&state, r#"{"name":"First","prefix":"acme","urlSuffix":"acme-1","baseUrl":"https://one.example/v1"}"#).await;
        assert_eq!(status, StatusCode::CREATED, "first node: {out}");
        let (status, out) = post_node(&state, r#"{"name":"Second","prefix":"acme","urlSuffix":"acme-2","baseUrl":"https://two.example/v1"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT, "second node: {out}");
        assert!(
            out.to_string().contains("First"),
            "the refusal must name the owner: {out}"
        );
    }

    // go: internal/handlers/dashboard/provider_nodes_prefix_test.go::TestHandleCreateProviderNode_PrefixMatchIsCaseInsensitive
    #[tokio::test]
    async fn create_prefix_match_is_case_insensitive() {
        let (_f, state) = test_state();
        let (status, out) = post_node(&state, r#"{"name":"First","prefix":"Acme","urlSuffix":"acme-1","baseUrl":"https://one.example/v1"}"#).await;
        assert_eq!(status, StatusCode::CREATED, "{out}");
        let (status, out) = post_node(&state, r#"{"name":"Second","prefix":"ACME","urlSuffix":"acme-2","baseUrl":"https://two.example/v1"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT, "{out}");
    }

    // go: internal/handlers/dashboard/provider_nodes_prefix_test.go::TestHandleCreateProviderNode_FreePrefixAccepted
    #[tokio::test]
    async fn create_free_prefix_accepted() {
        let (_f, state) = test_state();
        let (status, out) = post_node(&state, r#"{"name":"ACME GW","prefix":"acme-gw","urlSuffix":"acme-gw","baseUrl":"https://acme.example/v1"}"#).await;
        assert_eq!(status, StatusCode::CREATED, "{out}");
    }

    // go: internal/handlers/dashboard/provider_nodes_prefix_test.go::TestHandleUpdateProviderNode_OwnPrefixNotAConflict
    #[tokio::test]
    async fn update_own_prefix_not_a_conflict() {
        let (_f, state) = test_state();
        let (status, out) = post_node(&state, r#"{"name":"ACME","prefix":"acme","urlSuffix":"acme-1","baseUrl":"https://one.example/v1"}"#).await;
        assert_eq!(status, StatusCode::CREATED, "{out}");
        let (status, out) = put_node(&state, "openai-compatible-chat-acme-1", r#"{"name":"ACME","prefix":"acme","apiType":"chat","baseUrl":"https://one.example/v2"}"#).await;
        assert_eq!(status, StatusCode::OK, "{out}");
    }

    #[tokio::test]
    async fn a_node_older_than_the_provider_that_took_its_prefix_stays_editable() {
        let (_f, state) = test_state();
        let id = "openai-compatible-chat-old";
        create_node(&state, id, "openai-compatible", "Mine", r#"{"prefix":"fp","apiType":"chat","baseUrl":"https://one.example/v1"}"#);
        let (status, out) = put_node(&state, id, r#"{"name":"Mine","prefix":"fp","apiType":"chat","baseUrl":"https://two.example/v1"}"#).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        let (status, out) = put_node(&state, id, r#"{"name":"Mine","prefix":"freepi","apiType":"chat","baseUrl":"https://two.example/v1"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT, "{out}");
        let (status, out) = post_node(&state, r#"{"name":"New","prefix":"FP","baseUrl":"https://one.example/v1"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT, "{out}");
    }

    // go: internal/handlers/dashboard/provider_nodes_prefix_test.go::TestHandleUpdateProviderNode_RejectsPrefixTakenByAnotherNode
    #[tokio::test]
    async fn update_rejects_prefix_taken_by_another_node() {
        let (_f, state) = test_state();
        assert_eq!(post_node(&state, r#"{"name":"First","prefix":"acme","urlSuffix":"acme-1","baseUrl":"https://one.example/v1"}"#).await.0, StatusCode::CREATED);
        assert_eq!(post_node(&state, r#"{"name":"Second","prefix":"other","urlSuffix":"other-1","baseUrl":"https://two.example/v1"}"#).await.0, StatusCode::CREATED);
        let (status, out) = put_node(
            &state,
            "openai-compatible-chat-other-1",
            r#"{"name":"Second","prefix":"acme","baseUrl":"https://two.example/v1"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{out}");
    }

    // go: internal/handlers/dashboard/provider_nodes_prefix_test.go::TestProviderNodePrefixConflict_OwnerTable
    #[tokio::test]
    async fn provider_node_prefix_conflict_owner_table() {
        let (_f, state) = test_state();
        assert_eq!(
            provider_node_prefix_conflict(&state, "brand-new", ""),
            "",
            "free prefix"
        );
        assert!(provider_node_prefix_conflict(&state, "gh", "").contains("provider alias"));
        assert!(provider_node_prefix_conflict(&state, "openrouter", "").contains("provider"));
        assert_eq!(
            provider_node_prefix_conflict(&state, "  ", ""),
            "",
            "empty prefix is not a conflict"
        );
        assert!(
            !provider_node_prefix_conflict(&state, "GH", "").is_empty(),
            "case-insensitive against the registry"
        );
        assert_eq!(post_node(&state, r#"{"name":"ACME","prefix":"acme","urlSuffix":"acme-1","baseUrl":"https://one.example/v1"}"#).await.0, StatusCode::CREATED);
        assert!(
            provider_node_prefix_conflict(&state, "acme", "").contains("ACME"),
            "a node becomes an owner once it exists"
        );
        assert_eq!(
            provider_node_prefix_conflict(&state, "acme", "openai-compatible-chat-acme-1"),
            "",
            "and stops being one when it is the node being edited"
        );
    }

    // go: internal/handlers/dashboard/provider_nodes_optional_prefix_test.go::TestHandleCreateProviderNode_BlankPrefixFilledFromURLSuffix
    #[tokio::test]
    async fn create_blank_prefix_filled_from_url_suffix() {
        for (body, want_code, want_prefix, node_id) in [
            (
                r#"{"name":"No Prefix OA","prefix":"","urlSuffix":"np-oa","baseUrl":"https://oa.example/v1"}"#,
                StatusCode::CREATED,
                "np-oa",
                "openai-compatible-chat-np-oa",
            ),
            (
                r#"{"name":"No Prefix AC","prefix":"","type":"anthropic-compatible","urlSuffix":"np-ac","baseUrl":"https://ac.example/v1"}"#,
                StatusCode::CREATED,
                "np-ac",
                "anthropic-compatible-np-ac",
            ),
            (
                r#"{"name":"No Prefix EM","prefix":"","type":"custom-embedding","urlSuffix":"np-em","baseUrl":"https://em.example/v1"}"#,
                StatusCode::BAD_REQUEST,
                "",
                "",
            ),
        ] {
            let (_f, state) = test_state();
            let (status, out) = post_node(&state, body).await;
            assert_eq!(status, want_code, "{body}: {out}");
            if want_code != StatusCode::CREATED {
                assert!(out.to_string().contains("prefix is required"), "{out}");
                continue;
            }
            assert_eq!(stored_prefix(&state, node_id), want_prefix);
            assert_eq!(
                out["node"]["prefix"], want_prefix,
                "the response must carry the value the row holds"
            );
        }
    }

    // go: internal/handlers/dashboard/provider_nodes_optional_prefix_test.go::TestHandleCreateProviderNode_GeneratedSuffixYieldsShortToken
    #[tokio::test]
    async fn create_generated_suffix_yields_short_token() {
        let (_f, state) = test_state();
        let (status, out) = post_node(
            &state,
            r#"{"name":"Token Node","prefix":"","baseUrl":"https://tok.example/v1"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{out}");
        let id = out["node"]["id"].as_str().unwrap().to_owned();
        let prefix = stored_prefix(&state, &id);
        assert!(
            !prefix.is_empty(),
            "stored prefix is blank, want a generated token"
        );
        assert!(
            prefix.len() <= MAX_DERIVED_PREFIX_LENGTH,
            "derived prefix {prefix:?} too long"
        );
        assert_ne!(prefix, id, "prefix is the node id, want a short token");
        assert!(
            prefix.len() >= 8,
            "prefix {prefix:?} should be the full 8-char token"
        );
    }

    // go: internal/handlers/dashboard/provider_nodes_optional_prefix_test.go::TestFillBlankPrefix_SkipsSuffixThatWouldShadow
    #[tokio::test]
    async fn fill_blank_prefix_skips_suffix_that_would_shadow() {
        let long = "a".repeat(65);
        for (suffix, seed_prefix, want_suffix) in [
            ("prod", "", true),
            ("gh", "", false),
            ("openrouter", "", false),
            ("taken", "taken", false),
            (long.as_str(), "", false),
        ] {
            let (_f, state) = test_state();
            if !seed_prefix.is_empty() {
                create_node(
                    &state,
                    "openai-compatible-chat-other",
                    "openai-compatible",
                    "Other",
                    &format!(
                        r#"{{"prefix":"{seed_prefix}","apiType":"chat","baseUrl":"https://other.example/v1"}}"#
                    ),
                );
            }
            let got = fill_blank_prefix(&state, "", suffix, "");
            assert!(
                !got.is_empty(),
                "{suffix}: fillBlankPrefix returned blank, want a token fallback"
            );
            assert!(got.len() <= MAX_DERIVED_PREFIX_LENGTH, "{got}");
            assert_eq!(got == suffix, want_suffix, "{suffix}: got {got}");
        }
    }

    // go: internal/handlers/dashboard/provider_nodes_optional_prefix_test.go::TestFillBlankPrefix_TypedPrefixIsNeverRewritten
    #[tokio::test]
    async fn fill_blank_prefix_typed_prefix_is_never_rewritten() {
        let (_f, state) = test_state();
        for typed in ["acme", "gh", &"x".repeat(65)] {
            assert_eq!(fill_blank_prefix(&state, typed, "prod", ""), typed);
        }
    }

    // go: internal/handlers/dashboard/provider_nodes_optional_prefix_test.go::TestGetProviderNodeByPrefix_BlankNeverMatches
    #[tokio::test]
    async fn get_provider_node_by_prefix_blank_never_matches() {
        let (_f, state) = test_state();
        create_node(
            &state,
            "openai-compatible-chat-np-oa",
            "openai-compatible",
            "No Prefix OA",
            r#"{"prefix":"","apiType":"chat","baseUrl":"https://oa.example/v1"}"#,
        );
        assert!(
            state
                .repo
                .get_provider_node_by_prefix("")
                .unwrap()
                .is_none(),
            "no match for a blank prefix"
        );
        assert!(
            state
                .repo
                .get_provider_node_by_id("openai-compatible-chat-np-oa")
                .unwrap()
                .is_some(),
            "still reachable by its own id"
        );
    }

    // go: internal/handlers/dashboard/provider_nodes_optional_prefix_test.go::TestHandleUpdateProviderNode_BlankPrefixRefilled
    #[tokio::test]
    async fn update_blank_prefix_refilled() {
        let (_f, state) = test_state();
        assert_eq!(post_node(&state, r#"{"name":"ACME","prefix":"acme","urlSuffix":"acme-1","baseUrl":"https://one.example/v1"}"#).await.0, StatusCode::CREATED);
        let (status, out) = put_node(
            &state,
            "openai-compatible-chat-acme-1",
            r#"{"name":"ACME","prefix":"","apiType":"chat","baseUrl":"https://one.example/v2"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{out}");
        let prefix = stored_prefix(&state, "openai-compatible-chat-acme-1");
        // The suffix was "acme-1", so that is what the cleared prefix becomes.
        assert_eq!(prefix, "acme-1");
        assert!(prefix.len() <= MAX_DERIVED_PREFIX_LENGTH);
    }

    // go: internal/handlers/dashboard/provider_nodes_suffix_test.go::TestHandleCreateProviderNode_CustomSuffixReplacesUUID
    #[tokio::test]
    async fn create_custom_suffix_replaces_uuid() {
        for (body, want_id, want_suffix) in [
            (
                r#"{"name":"B.AI","prefix":"acme","urlSuffix":"acme","apiType":"chat","baseUrl":"https://api.b-ai.example/v1"}"#,
                "openai-compatible-chat-acme",
                "acme",
            ),
            (
                r#"{"name":"B.AI","prefix":"acme","urlSuffix":"acme","apiType":"responses","baseUrl":"https://api.b-ai.example/v1"}"#,
                "openai-compatible-responses-acme",
                "acme",
            ),
            (
                r#"{"name":"AC","prefix":"acme","urlSuffix":"ac-prod","type":"anthropic-compatible","baseUrl":"https://ac.example/v1"}"#,
                "anthropic-compatible-ac-prod",
                "ac-prod",
            ),
            (
                r#"{"name":"Voyage","prefix":"voy","urlSuffix":"voy","type":"custom-embedding","baseUrl":"https://voyage.example/v1"}"#,
                "custom-embedding-voy",
                "voy",
            ),
            (
                r#"{"name":"N","prefix":"n","urlSuffix":"prod_v2.1"}"#,
                "openai-compatible-chat-prod_v2.1",
                "prod_v2.1",
            ),
            (
                r#"{"name":"N","prefix":"n","urlSuffix":"  acme  "}"#,
                "openai-compatible-chat-acme",
                "acme",
            ),
        ] {
            let (_f, state) = test_state();
            let (status, out) = post_node(&state, body).await;
            assert_eq!(status, StatusCode::CREATED, "{body}: {out}");
            assert_eq!(out["node"]["id"], want_id);
            assert_eq!(out["node"]["urlSuffix"], want_suffix);
            assert_eq!(
                out["node"]["urlSuffixGenerated"], false,
                "a suffix the caller chose is not generated"
            );
            assert!(
                state
                    .repo
                    .get_provider_node_by_id(want_id)
                    .unwrap()
                    .is_some(),
                "node {want_id} not persisted"
            );
        }
    }

    // go: internal/handlers/dashboard/provider_nodes_suffix_test.go::TestHandleCreateProviderNode_EmptySuffixStaysGenerated
    #[tokio::test]
    async fn create_empty_suffix_stays_generated() {
        let (_f, state) = test_state();
        let (status, out) = post_node(
            &state,
            r#"{"name":"N","prefix":"n","baseUrl":"https://a.example/v1"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{out}");
        let id = out["node"]["id"].as_str().unwrap();
        let tail = id
            .strip_prefix("openai-compatible-chat-")
            .expect("the openai-compatible-chat- literal");
        assert_eq!(out["node"]["urlSuffixGenerated"], true);
        assert!(
            out["node"].get("urlSuffix").is_none(),
            "urlSuffix must be empty for a generated id: {out}"
        );
        assert!(
            uuid::Uuid::parse_str(tail).is_ok(),
            "id tail {tail} is not a uuid"
        );
    }

    // go: internal/handlers/dashboard/provider_nodes_suffix_test.go::TestHandleGetProviderNodes_ReportsURLSuffix
    #[tokio::test]
    async fn get_provider_nodes_reports_url_suffix() {
        let (_f, state) = test_state();
        create_node(
            &state,
            "openai-compatible-chat-bai",
            "openai-compatible",
            "B.AI",
            r#"{"prefix":"acme","apiType":"chat","baseUrl":"https://api.b-ai.example/v1"}"#,
        );
        let generated = "openai-compatible-chat-2eb28394-dbf3-4c93-8477-2690aeea7041";
        create_node(
            &state,
            generated,
            "openai-compatible",
            "Generated",
            r#"{"prefix":"gen","apiType":"chat","baseUrl":"https://gen.example/v1"}"#,
        );
        let (status, out) = call(&state, "GET", "/api/provider-nodes", None).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        let nodes = out["nodes"].as_array().expect("nodes");
        let find = |id: &str| {
            nodes
                .iter()
                .find(|n| n["id"] == id)
                .unwrap_or_else(|| panic!("{id} missing"))
        };
        let named = find("openai-compatible-chat-bai");
        assert_eq!(
            (
                named["urlSuffix"].as_str(),
                named["urlSuffixGenerated"].as_bool()
            ),
            (Some("bai"), Some(false))
        );
        assert_eq!(find(generated)["urlSuffixGenerated"], true);
    }

    // go: internal/handlers/dashboard/provider_nodes_suffix_test.go::TestHandleCreateProviderNode_RejectsUnusableSuffix
    #[tokio::test]
    async fn create_rejects_unusable_suffix() {
        for (suffix, want) in [
            ("team/nara", "may only contain"),
            ("my node", "may only contain"),
            (".hidden", "may only contain"),
            ("-node", "may only contain"),
            ("openai-compatible", "must not start with"),
            ("anthropic-compatible-x", "must not start with"),
            ("custom-embedding", "must not start with"),
        ] {
            let (_f, state) = test_state();
            let body = json!({"name": "N", "prefix": "n", "baseUrl": "https://a.example/v1", "urlSuffix": suffix}).to_string();
            let (status, out) = post_node(&state, &body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "suffix {suffix:?}: {out}");
            assert!(
                out.to_string().contains(want),
                "suffix {suffix:?}: message {out} should mention {want:?}"
            );
            assert_eq!(
                node_count(&state),
                0,
                "a refused suffix must persist nothing"
            );
        }
    }

    // go: internal/handlers/dashboard/provider_nodes_suffix_test.go::TestHandleCreateProviderNode_SuffixCollisionIsConflict
    #[tokio::test]
    async fn create_suffix_collision_is_conflict() {
        let (_f, state) = test_state();
        assert_eq!(post_node(&state, r#"{"name":"First","prefix":"acme","urlSuffix":"acme","baseUrl":"https://one.example/v1"}"#).await.0, StatusCode::CREATED);
        let (status, out) = post_node(&state, r#"{"name":"Second","prefix":"acme2","urlSuffix":"acme","baseUrl":"https://two.example/v1"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT, "{out}");
        assert!(
            out.to_string().contains("PROVIDER_NODE_ID_CONFLICT"),
            "conflict body {out} should carry the typed code"
        );
    }

    fn kv_value(state: &ApiState, scope: &str, key: &str) -> Option<String> {
        use rusqlite::OptionalExtension;
        state
            .db
            .with(|conn| {
                conn.query_row(
                    "SELECT value FROM kv WHERE scope = ? AND key = ?",
                    [scope, key],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(|error| busbar_core::Error::Db(error.to_string()))
            })
            .unwrap()
    }

    // go: internal/handlers/dashboard/provider_nodes_suffix_test.go::TestHandleUpdateProviderNode_RenameCarriesEverything
    #[tokio::test]
    async fn update_rename_carries_everything() {
        let (_f, state) = test_state();
        let (old_id, new_id) = (
            "openai-compatible-chat-bai-old",
            "openai-compatible-chat-acme",
        );
        create_node(
            &state,
            old_id,
            "openai-compatible",
            "B.AI",
            r#"{"prefix":"acme","apiType":"chat","baseUrl":"https://api.b-ai.example/v1"}"#,
        );
        let settings = json!({"providerStrategies": {old_id: {"proxyPoolId": "pool-1", "proxyRotateStrategy": "none"}, "deepseek": {"proxyPoolId": "pool-2"}}, "providerOverrides": {old_id: {"headers": {"x-team": "bai"}}}});
        super::super::super::dash_tests::exec_sql(
            &state,
            &format!(
                "INSERT INTO providerConnections (id, provider, authType, name, priority, isActive, data, createdAt, updatedAt) VALUES ('conn-1', '{old_id}', 'apikey', 'Key', 1, 1, '{{\"apiKey\":\"sk-x\"}}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                 INSERT INTO kv (scope, key, value) VALUES ('customModels', '{old_id}|glm-5.3|llm', '{{\"providerAlias\":\"{old_id}\",\"id\":\"glm-5.3\",\"type\":\"llm\"}}'), ('disabledModels', '{old_id}', '[\"glm-4.7\"]'), ('modelAliases', 'fast-bai', '\"{old_id}/glm-5.3\"'), ('pricing', 'deepseek', '{{\"input\":1}}');
                 INSERT INTO combos (id, name, kind, models, createdAt, updatedAt) VALUES ('combo-bai', 'combo-bai', 'fallback', '[\"{old_id}/glm-5.3\"]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
                 INSERT INTO usageHistory (timestamp, provider, model, connectionId, status) VALUES ('2026-01-01T00:00:00Z', '{old_id}', 'glm-5.3', 'conn-1', 'success');
                 INSERT INTO requestDetails (id, timestamp, provider, model, connectionId, status, data) VALUES ('rd-1', '2026-01-01T00:00:00Z', '{old_id}', 'glm-5.3', 'conn-1', 'success', '{{}}');
                 INSERT OR REPLACE INTO settings (id, data) VALUES (1, '{}');",
                settings.to_string().replace('\'', "''")
            ),
        );
        let (status, out) = put_node(&state, old_id, r#"{"name":"B.AI","prefix":"acme","apiType":"chat","baseUrl":"https://api.b-ai.example/v1","urlSuffix":"acme"}"#).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert_eq!(
            (
                out["node"]["id"].as_str(),
                out["node"]["urlSuffix"].as_str()
            ),
            (Some(new_id), Some("acme"))
        );
        assert!(
            state
                .repo
                .get_provider_node_by_id(old_id)
                .unwrap()
                .is_none(),
            "the old provider id must no longer resolve"
        );
        let provider = state
            .repo
            .get_provider_connection_by_id("conn-1")
            .unwrap()
            .unwrap()
            .provider;
        assert_eq!(provider, new_id);
        assert!(
            kv_value(&state, "customModels", &format!("{new_id}|glm-5.3|llm"))
                .is_some_and(|v| v.contains(&format!("\"providerAlias\":\"{new_id}\"")))
        );
        assert!(kv_value(&state, "customModels", &format!("{old_id}|glm-5.3|llm")).is_none());
        assert_eq!(
            kv_value(&state, "disabledModels", new_id).as_deref(),
            Some(r#"["glm-4.7"]"#)
        );
        assert!(kv_value(&state, "disabledModels", old_id).is_none());
        assert!(
            kv_value(&state, "modelAliases", "fast-bai")
                .is_some_and(|v| v.contains(&format!("\"{new_id}/glm-5.3\"")))
        );
        let combos = state.repo.get_combos().unwrap();
        let combo = combos.iter().find(|c| c.id == "combo-bai").expect("combo");
        let models = serde_json::to_string(&combo.models).unwrap();
        assert!(
            models.contains(&format!("{new_id}/glm-5.3")) && !models.contains(old_id),
            "combo members = {models}"
        );
        let settings = state.repo.get_settings_raw().unwrap();
        let strategies = settings["providerStrategies"]
            .as_object()
            .expect("strategies");
        assert!(
            !strategies.contains_key(old_id),
            "providerStrategies still keys the retired id"
        );
        assert_eq!(strategies[new_id]["proxyPoolId"], "pool-1");
        assert!(
            strategies.contains_key("deepseek"),
            "an unrelated provider binding was dropped"
        );
        assert!(
            settings["providerOverrides"]
                .as_object()
                .expect("overrides")
                .contains_key(new_id)
        );
    }

    // go: internal/handlers/dashboard/provider_nodes_suffix_test.go::TestHandleUpdateProviderNode_OmittedSuffixKeepsID
    #[tokio::test]
    async fn update_omitted_suffix_keeps_id() {
        let (_f, state) = test_state();
        let id = "openai-compatible-chat-2eb28394-dbf3-4c93-8477-2690aeea7041";
        create_node(
            &state,
            id,
            "openai-compatible",
            "Generated",
            r#"{"prefix":"gen","apiType":"chat","baseUrl":"https://gen.example/v1"}"#,
        );
        let (status, out) = put_node(&state, id, r#"{"name":"Renamed","prefix":"gen","apiType":"chat","baseUrl":"https://gen2.example/v1"}"#).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert_eq!(out["node"]["id"], id, "the id must stay unchanged");
        assert_eq!(
            out["node"]["urlSuffixGenerated"], true,
            "a uuid tail must still be reported as generated"
        );
    }

    // go: internal/handlers/dashboard/provider_nodes_suffix_test.go::TestHandleUpdateProviderNode_RenameCollisionIsConflict
    #[tokio::test]
    async fn update_rename_collision_is_conflict() {
        let (_f, state) = test_state();
        for (id, prefix) in [
            ("openai-compatible-chat-bai", "one"),
            ("openai-compatible-chat-two", "two"),
        ] {
            create_node(
                &state,
                id,
                "openai-compatible",
                id,
                &format!(
                    r#"{{"prefix":"{prefix}","apiType":"chat","baseUrl":"https://{prefix}.example/v1"}}"#
                ),
            );
        }
        let (status, out) = put_node(&state, "openai-compatible-chat-two", r#"{"name":"Two","prefix":"two","apiType":"chat","baseUrl":"https://two.example/v1","urlSuffix":"bai"}"#).await;
        assert_eq!(status, StatusCode::CONFLICT, "{out}");
        for id in ["openai-compatible-chat-bai", "openai-compatible-chat-two"] {
            assert!(
                state.repo.get_provider_node_by_id(id).unwrap().is_some(),
                "node {id} must survive a refused rename"
            );
        }
    }

    // go: internal/handlers/dashboard/provider_nodes_suffix_test.go::TestComposeProviderNodeID_KeepsReaderLiterals
    #[test]
    fn compose_provider_node_id_keeps_reader_literals() {
        for (node_type, api_type, suffix, want) in [
            ("openai-compatible", "chat", "x", "openai-compatible-chat-x"),
            (
                "openai-compatible",
                "responses",
                "x",
                "openai-compatible-responses-x",
            ),
            ("anthropic-compatible", "", "x", "anthropic-compatible-x"),
            (
                "anthropic-compatible",
                "responses",
                "x",
                "anthropic-compatible-x",
            ),
            ("custom-embedding", "", "x", "custom-embedding-x"),
            (
                "openai-compatible",
                "bogus",
                "x",
                "openai-compatible-chat-x",
            ),
            ("", "", "x", "openai-compatible-chat-x"),
        ] {
            assert_eq!(
                compose_provider_node_id(node_type, api_type, suffix),
                want,
                "{node_type}/{api_type}"
            );
        }
    }

    // go: internal/handlers/dashboard/provider_node_wire_parity_test.go::TestNodeIDPrefixesCoverEveryWireContract
    #[test]
    fn node_id_prefixes_cover_every_wire_contract() {
        let mut prefixes = NODE_ID_PREFIXES.to_vec();
        prefixes.sort_unstable();
        let mut declared: Vec<&str> = busbar_chat::lanes::compat::NODE_WIRES
            .iter()
            .map(|wire| wire.node_type)
            .collect();
        declared.sort_unstable();
        assert_eq!(
            prefixes, declared,
            "a custom node type must be declared in both, wire contract included"
        );
    }

    async fn create_status(base_url: &str) -> StatusCode {
        let (_f, state) = test_state();
        let body = json!({"name": "N", "prefix": "n", "apiType": "chat", "type": "openai-compatible", "baseUrl": base_url}).to_string();
        post_node(&state, &body).await.0
    }

    // go: internal/handlers/dashboard/provider_nodes_ssrf_create_test.go::TestHandleCreateProviderNode_RejectsInternalBaseURL
    #[tokio::test]
    async fn create_rejects_internal_base_url() {
        test_override::set(Some(true));
        for (name, base_url, want) in [
            (
                "cloud metadata",
                "http://169.254.169.254/latest/meta-data/",
                StatusCode::BAD_REQUEST,
            ),
            (
                "alibaba metadata",
                "http://100.100.100.200/latest/meta-data/",
                StatusCode::BAD_REQUEST,
            ),
            (
                "gcp metadata name",
                "http://metadata.google.internal/v1",
                StatusCode::BAD_REQUEST,
            ),
            (
                "decimal metadata",
                "http://2852039166/latest/meta-data/",
                StatusCode::BAD_REQUEST,
            ),
            ("not a url", "not-a-url", StatusCode::BAD_REQUEST),
            (
                "rfc1918 accepted",
                "http://192.168.1.50/v1",
                StatusCode::CREATED,
            ),
            (
                "loopback accepted",
                "http://127.0.0.1:11434/v1",
                StatusCode::CREATED,
            ),
            (
                "public accepted",
                "https://api.example.com/v1",
                StatusCode::CREATED,
            ),
        ] {
            assert_eq!(
                create_status(base_url).await,
                want,
                "{name}: baseUrl {base_url:?}"
            );
        }
        test_override::set(None);
    }

    // go: internal/handlers/dashboard/provider_nodes_ssrf_create_test.go::TestHandleCreateProviderNode_StrictModeRejectsInternalBaseURL
    #[tokio::test]
    async fn create_strict_mode_rejects_internal_base_url() {
        test_override::set(Some(false));
        for base_url in ["http://192.168.1.50/v1", "http://127.0.0.1:11434/v1"] {
            assert_eq!(
                create_status(base_url).await,
                StatusCode::BAD_REQUEST,
                "strict mode: baseUrl {base_url:?}"
            );
        }
        test_override::set(None);
    }

    // go: internal/handlers/dashboard/provider_node_availability_test.go::TestHandleCheckProviderNodeAvailability
    #[tokio::test]
    async fn check_provider_node_availability() {
        let (_f, state) = test_state();
        assert_eq!(post_node(&state, r#"{"name":"Acme Node","prefix":"acme","urlSuffix":"acme","baseUrl":"https://acme.example/v1"}"#).await.0, StatusCode::CREATED);
        // (body, prefix status, suffix status, prefix reason, suffix reason, suffix providerId)
        for (body, want_prefix, want_suffix, reason_p, reason_s, prov_id) in [
            (
                r#"{"prefix":"fresh-ns","urlSuffix":"fresh-sfx"}"#,
                "available",
                "available",
                "",
                "",
                "openai-compatible-chat-fresh-sfx",
            ),
            (
                r#"{"prefix":"gh","urlSuffix":"fresh-sfx"}"#,
                "taken",
                "available",
                "Already used by provider alias \"gh\".",
                "",
                "",
            ),
            (
                r#"{"prefix":"openai","urlSuffix":"fresh-sfx"}"#,
                "taken",
                "",
                "Already used by provider \"openai\".",
                "",
                "",
            ),
            (
                r#"{"prefix":"ACME","urlSuffix":"fresh-sfx"}"#,
                "taken",
                "",
                "Already used by provider node \"Acme Node\".",
                "",
                "",
            ),
            (
                r#"{"prefix":"fresh-ns","urlSuffix":"acme"}"#,
                "available",
                "taken",
                "",
                "This provider id is already in use.",
                "openai-compatible-chat-acme",
            ),
            (
                r#"{"prefix":"fresh-ns","urlSuffix":"-bad"}"#,
                "available",
                "invalid",
                "",
                "",
                "",
            ),
            (
                r#"{"prefix":"","urlSuffix":"fresh-sfx"}"#,
                "automatic",
                "available",
                "",
                "",
                "",
            ),
            (
                r#"{"prefix":"","urlSuffix":"fresh-sfx","type":"custom-embedding"}"#,
                "invalid",
                "available",
                "Prefix is required for custom embedding providers.",
                "",
                "",
            ),
            (
                r#"{"prefix":"fresh-ns","urlSuffix":""}"#,
                "available",
                "random",
                "",
                "",
                "",
            ),
        ] {
            let (status, out) = call(
                &state,
                "POST",
                "/api/provider-nodes/availability",
                Some(body),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}: {out}");
            assert_eq!(out["prefix"]["status"], want_prefix, "{body}: {out}");
            if !want_suffix.is_empty() {
                assert_eq!(out["urlSuffix"]["status"], want_suffix, "{body}: {out}");
            }
            if !reason_p.is_empty() {
                assert_eq!(out["prefix"]["reason"], reason_p, "{body}");
            }
            if !reason_s.is_empty() {
                assert_eq!(out["urlSuffix"]["reason"], reason_s, "{body}");
            }
            if !prov_id.is_empty() {
                assert_eq!(out["urlSuffix"]["providerId"], prov_id, "{body}");
            }
        }
    }

    // go: internal/handlers/dashboard/provider_node_availability_test.go::TestAvailabilityRouteIsRegisteredInProductionRouter
    #[tokio::test]
    async fn availability_route_is_registered() {
        // The Go test pins a path constant; here the dashboard router itself must answer the path the client calls.
        let (_f, state) = test_state();
        let (status, _) = call(
            &state,
            "POST",
            "/api/provider-nodes/availability",
            Some(r#"{"prefix":"x"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    // go: internal/handlers/dashboard/provider_nodes_update_test.go::TestHandleUpdateProviderNode_Validation
    #[tokio::test]
    async fn update_validation() {
        let (_f, state) = test_state();
        create_node(
            &state,
            "openai-compatible-chat-abc",
            "openai-compatible",
            "Old",
            r#"{"prefix":"acme","apiType":"chat","baseUrl":"https://a.example.com/v1"}"#,
        );
        let id = "openai-compatible-chat-abc";
        let (status, out) = put_node(
            &state,
            id,
            r#"{"prefix":"acme","apiType":"chat","baseUrl":"https://a.example.com/v1"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "missing name: {out}");
        let (status, out) = put_node(&state, id, r#"{"name":"N","prefix":"acme","apiType":"bogus","baseUrl":"https://a.example.com/v1"}"#).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "invalid apiType: {out}");
        let (status, out) = put_node(
            &state,
            "openai-compatible-chat-missing",
            r#"{"name":"N","prefix":"acme","apiType":"chat","baseUrl":"https://a.example.com/v1"}"#,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "unknown node: {out}");
    }

    // go: internal/handlers/dashboard/provider_nodes_update_test.go::TestHandleUpdateProviderNode_SavesAndSyncsConnections
    #[tokio::test]
    async fn update_saves_and_syncs_connections() {
        let (_f, state) = test_state();
        let id = "openai-compatible-chat-abc";
        create_node(
            &state,
            id,
            "openai-compatible",
            "Old",
            r#"{"prefix":"acme","apiType":"chat","baseUrl":"https://a.example.com/v1"}"#,
        );
        super::super::super::dash_tests::exec_sql(
            &state,
            r#"INSERT INTO providerConnections (id, provider, authType, name, priority, isActive, data, createdAt, updatedAt) VALUES
               ('conn-1', 'openai-compatible-chat-abc', 'apikey', 'K', 1, 1, '{"apiKey":"sk-x","providerSpecificData":{"prefix":"acme","apiType":"chat","baseUrl":"https://a.example.com/v1","nodeName":"Old"}}', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')"#,
        );
        let (status, out) = put_node(&state, id, r#"{"name":"New","prefix":"oc2","apiType":"responses","baseUrl":"https://b.example.com/v1"}"#).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        let node = &out["node"];
        assert_eq!(
            (
                node["name"].as_str(),
                node["prefix"].as_str(),
                node["apiType"].as_str(),
                node["baseUrl"].as_str()
            ),
            (
                Some("New"),
                Some("oc2"),
                Some("responses"),
                Some("https://b.example.com/v1")
            )
        );
        let conn = state
            .repo
            .get_provider_connection_by_id("conn-1")
            .unwrap()
            .unwrap();
        let data: Value = serde_json::from_str(&conn.data).unwrap();
        let psd = &data["providerSpecificData"];
        assert_eq!(
            (
                psd["prefix"].as_str(),
                psd["apiType"].as_str(),
                psd["baseUrl"].as_str(),
                psd["nodeName"].as_str()
            ),
            (
                Some("oc2"),
                Some("responses"),
                Some("https://b.example.com/v1"),
                Some("New")
            ),
            "connection not synced: {psd}"
        );
    }

    // go: internal/handlers/dashboard/provider_nodes_update_test.go::TestHandleUpdateProviderNode_AnthropicStripsMessages
    #[tokio::test]
    async fn update_anthropic_strips_messages() {
        let (_f, state) = test_state();
        create_node(
            &state,
            "anthropic-compatible-abc",
            "anthropic-compatible",
            "AC",
            r#"{"prefix":"ac","baseUrl":"https://ac.example.com/v1"}"#,
        );
        // apiType is ignored for anthropic nodes; /messages suffix is stripped.
        let (status, out) = put_node(&state, "anthropic-compatible-abc", r#"{"name":"AC2","prefix":"ac","apiType":"responses","baseUrl":"https://ac.example.com/v1/messages"}"#).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert_eq!(
            out["node"]["baseUrl"], "https://ac.example.com/v1",
            "expected sanitized baseUrl"
        );
    }
}

mod limits {
    use std::{sync::Arc, time::Duration};

    use axum::http::StatusCode;
    use busbar_auth::middleware::ratelimit::{Limits, RateLimiter};
    use serde_json::{Value, json};

    use crate::{
        ApiState,
        admin::test_support::{call, test_state},
        dash_tests::exec_sql,
    };

    fn seed_limit_node(state: &ApiState, id: &str) {
        let data =
            json!({"prefix": "nara", "apiType": "chat", "baseUrl": "https://api.example/v1"});
        state
            .repo
            .create_provider_node(
                id,
                Some("openai-compatible"),
                Some("Nara AI"),
                data.as_object().unwrap(),
            )
            .unwrap();
    }

    async fn put_limits(state: &ApiState, id: &str, body: &str) -> (StatusCode, Value) {
        call(
            state,
            "PUT",
            &format!("/api/provider-nodes/{id}/limits"),
            Some(body),
        )
        .await
    }

    fn seed_node_spend(state: &ApiState, node_id: &str, tokens: i64) {
        exec_sql(
            state,
            &format!(
                "INSERT INTO usageHistory (timestamp, provider, model, connectionId, promptTokens, completionTokens, status) VALUES ('{}', '{node_id}', 'glm-5.3', 'conn-1', {tokens}, 0, 'success')",
                chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ),
        );
    }

    // go: internal/handlers/dashboard/provider_node_limits_test.go::TestUpdateProviderNodeLimits_MergesPartialEditsAndRefusesNegatives
    #[tokio::test]
    async fn update_merges_partial_edits_and_refuses_negatives() {
        let (_f, state) = test_state();
        seed_limit_node(&state, "node-nara");
        let (status, out) = put_limits(&state, "node-nara", r#"{"rpm":60,"tpm":10000,"concurrency":2,"tokenQuota":5000,"queueTimeoutMs":1500,"upstreamTimeoutMs":30000,"contractExpiresAt":"2027-01-31"}"#).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        let stored = state.repo.get_provider_limits("node-nara").unwrap();
        assert_eq!(
            (
                stored.rpm,
                stored.tpm,
                stored.concurrency,
                stored.token_quota,
                stored.queue_timeout_ms,
                stored.upstream_timeout_ms
            ),
            (60, 10000, 2, 5000, 1500, 30000),
            "the whole policy saved"
        );
        // A date input sends "2027-01-31"; storing it verbatim would read as "not expired".
        assert_eq!(stored.contract_expires_at, "2027-01-31T00:00:00Z");

        assert_eq!(
            put_limits(&state, "node-nara", r#"{"tpm":9000}"#).await.0,
            StatusCode::OK
        );
        let stored = state.repo.get_provider_limits("node-nara").unwrap();
        assert_eq!(
            (
                stored.tpm,
                stored.rpm,
                stored.concurrency,
                stored.token_quota,
                stored.queue_timeout_ms,
                stored.upstream_timeout_ms
            ),
            (9000, 60, 2, 5000, 1500, 30000),
            "only tpm changed"
        );
        assert_eq!(stored.contract_expires_at, "2027-01-31T00:00:00Z");

        assert_eq!(
            put_limits(&state, "node-nara", r#"{"concurrency":0}"#)
                .await
                .0,
            StatusCode::OK
        );
        let stored = state.repo.get_provider_limits("node-nara").unwrap();
        assert_eq!(
            (stored.concurrency, stored.rpm),
            (0, 60),
            "concurrency cleared and rpm kept"
        );

        assert_eq!(
            put_limits(&state, "node-nara", r#"{"rpm":-5}"#).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            state.repo.get_provider_limits("node-nara").unwrap().rpm,
            60,
            "a refused write leaves the stored value untouched"
        );

        assert_eq!(
            put_limits(&state, "node-nara", r#"{"contractExpiresAt":"yesterday"}"#)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            state
                .repo
                .get_provider_limits("node-nara")
                .unwrap()
                .contract_expires_at,
            "2027-01-31T00:00:00Z"
        );

        assert_eq!(
            put_limits(&state, "node-nara", r#"{"rpm":"#).await.0,
            StatusCode::BAD_REQUEST,
            "malformed JSON"
        );
    }

    // go: internal/handlers/dashboard/provider_node_limits_test.go::TestUpdateProviderNodeLimits_UnknownNodeIs404
    #[tokio::test]
    async fn update_unknown_node_is_404() {
        let (_f, state) = test_state();
        assert_eq!(
            put_limits(&state, "node-missing", r#"{"rpm":1}"#).await.0,
            StatusCode::NOT_FOUND
        );
        let (status, _) = call(
            &state,
            "POST",
            "/api/provider-nodes/node-missing/quota/reset",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    // go: internal/handlers/dashboard/provider_node_limits_test.go::TestResetProviderNodeQuota_ClearsSpendAndKeepsTheBudget
    #[tokio::test]
    async fn reset_quota_clears_spend_and_keeps_the_budget() {
        let (_f, state) = test_state();
        seed_limit_node(&state, "node-nara");
        let limits = busbar_db::repo::ProviderLimits {
            token_quota: 1000,
            ..Default::default()
        };
        state
            .repo
            .set_provider_limits("node-nara", &limits)
            .unwrap();
        seed_node_spend(&state, "node-nara", 4000);
        assert_eq!(state.repo.provider_token_usage("node-nara").unwrap(), 4000);

        let (status, out) = call(
            &state,
            "POST",
            "/api/provider-nodes/node-nara/quota/reset",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert_eq!(out["status"], "ok");
        assert!(
            out["quotaResetId"].as_i64().unwrap_or(0) > 0,
            "the recorded mark: {out}"
        );
        assert_eq!(out["limits"]["usedTokens"], 0);
        assert_eq!(
            out["limits"]["tokenQuota"], 1000,
            "a reset must not clear the budget"
        );
        assert_eq!(
            state.repo.provider_token_usage("node-nara").unwrap(),
            0,
            "the mark did not move"
        );
        let rows: i64 = state
            .db
            .with(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM usageHistory WHERE provider = 'node-nara'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| busbar_core::Error::Db(e.to_string()))
            })
            .unwrap();
        assert!(rows > 0, "a reset records a mark, it does not prune");
    }

    // go: internal/handlers/dashboard/provider_node_limits_test.go::TestGetProviderNodes_ReportsLimitsSpendAndLiveUsage
    #[tokio::test]
    async fn get_provider_nodes_reports_limits_spend_and_live_usage() {
        let (_f, state) = test_state();
        seed_limit_node(&state, "node-live");
        let limits = busbar_db::repo::ProviderLimits {
            rpm: 10,
            concurrency: 2,
            token_quota: 1000,
            ..Default::default()
        };
        state
            .repo
            .set_provider_limits("node-live", &limits)
            .unwrap();
        seed_node_spend(&state, "node-live", 250);
        crate::providers::set_provider_limiter(RateLimiter::new(Duration::from_secs(60)));
        let limiter: Arc<RateLimiter> = crate::providers::provider_limiter()
            .expect("limiter")
            .clone();
        // One request in flight, so the live figures are non-zero.
        let slot = limiter
            .acquire_provider(
                "node-live",
                &Limits {
                    rpm: 10,
                    concurrency: 2,
                    ..Limits::default()
                },
                0,
            )
            .await;
        let _slot = slot.expect("admitted").expect("a tracked slot");

        let (status, out) = call(&state, "GET", "/api/provider-nodes", None).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        let row = out["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == "node-live")
            .expect("node-live in the list");
        let l = &row["limits"];
        assert_eq!(
            (
                l["rpm"].as_i64(),
                l["concurrency"].as_i64(),
                l["tokenQuota"].as_i64()
            ),
            (Some(10), Some(2), Some(1000))
        );
        assert_eq!(l["usedTokens"], 250);
        assert_eq!(l["rpmUsedWindow"], 1, "the list must read the live limiter");
        assert_eq!(l["activeConcurrency"], 1);
        assert_eq!(l["expired"], false);
    }

    // go: internal/handlers/dashboard/provider_node_budget_test.go::TestUpdateProviderNodeLimits_CostBudgetRoundTrip
    #[tokio::test]
    async fn cost_budget_round_trip() {
        let (_f, state) = test_state();
        seed_limit_node(&state, "node-nara");
        exec_sql(
            &state,
            &format!(
                "INSERT INTO usageHistory (timestamp, provider, model, connectionId, apiKey, endpoint, promptTokens, completionTokens, cost, status, tokens) VALUES ('{}', 'node-nara', 'glm-5.3', 'conn-1', 'sk-test', '/v1/chat/completions', 10, 5, 0.9, 'success', '{{}}')",
                chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ),
        );
        let (status, out) = put_limits(&state, "node-nara", r#"{"costLimitMicros":5000000,"costPeriod":"daily","costAlertPct":10,"costHardCutoff":true}"#).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        let v = &out["limits"];
        assert_eq!(
            (
                v["costLimitMicros"].as_i64(),
                v["costPeriod"].as_str(),
                v["costAlertPct"].as_i64(),
                v["costHardCutoff"].as_bool()
            ),
            (Some(5_000_000), Some("daily"), Some(10), Some(true))
        );
        assert_eq!(
            v["budgetStatus"], "approaching",
            "spend {} of 5000000 at 10%",
            v["budgetSpendMicros"]
        );
        assert_eq!(v["budgetSpendMicros"], 900_000);
        assert!(
            !v["budgetResetAt"].as_str().unwrap_or_default().is_empty(),
            "the operator must see when the window rolls"
        );

        let (status, list) = call(&state, "GET", "/api/provider-nodes", None).await;
        assert_eq!(status, StatusCode::OK);
        let node = list["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == "node-nara")
            .expect("node-nara");
        assert_eq!(
            (
                node["limits"]["costLimitMicros"].as_i64(),
                node["limits"]["budgetStatus"].as_str()
            ),
            (Some(5_000_000), Some("approaching"))
        );
        let stored = state.repo.get_provider_limits("node-nara").unwrap();
        assert_eq!(
            (
                stored.cost_limit_micros,
                stored.cost_period.as_str(),
                stored.cost_hard_cutoff
            ),
            (5_000_000, "daily", true)
        );
    }

    // go: internal/handlers/dashboard/provider_node_budget_test.go::TestUpdateProviderNodeLimits_CostBudgetMergeAndValidation
    #[tokio::test]
    async fn cost_budget_merge_and_validation() {
        let (_f, state) = test_state();
        seed_limit_node(&state, "node-nara");
        assert_eq!(
            put_limits(
                &state,
                "node-nara",
                r#"{"costLimitMicros":2500000,"costPeriod":"weekly"}"#
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            put_limits(&state, "node-nara", r#"{"costAlertPct":75}"#)
                .await
                .0,
            StatusCode::OK
        );
        let stored = state.repo.get_provider_limits("node-nara").unwrap();
        assert_eq!(
            (
                stored.cost_limit_micros,
                stored.cost_period.as_str(),
                stored.cost_alert_pct
            ),
            (2_500_000, "weekly", 75),
            "the earlier ceiling kept"
        );
        assert_eq!(
            put_limits(
                &state,
                "node-nara",
                r#"{"costLimitMicros":0,"costPeriod":"","costAlertPct":0}"#
            )
            .await
            .0,
            StatusCode::OK
        );
        let stored = state.repo.get_provider_limits("node-nara").unwrap();
        assert_eq!(
            (stored.cost_limit_micros, stored.cost_period.as_str()),
            (0, ""),
            "an unarmed budget"
        );
        for (name, body, want) in [
            (
                "negative ceiling",
                r#"{"costLimitMicros":-1}"#,
                "costLimitMicros",
            ),
            ("unknown period", r#"{"costPeriod":"yearly"}"#, "costPeriod"),
            ("alert over 100", r#"{"costAlertPct":150}"#, "costAlertPct"),
        ] {
            let (status, out) = put_limits(&state, "node-nara", body).await;
            assert!(
                status == StatusCode::BAD_REQUEST && out.to_string().contains(want),
                "{name}: PUT = {status} {out}, want 400 naming {want}"
            );
        }
    }

    // go: internal/handlers/dashboard/provider_node_budget_test.go::TestUpdateProviderNodeLimits_UnarmedBudgetHasNoBudgetState
    #[tokio::test]
    async fn unarmed_budget_has_no_budget_state() {
        let (_f, state) = test_state();
        seed_limit_node(&state, "node-nara");
        let (status, out) = put_limits(&state, "node-nara", r#"{"rpm":60}"#).await;
        assert_eq!(status, StatusCode::OK, "{out}");
        assert!(
            out["limits"].get("budgetStatus").is_none(),
            "unarmed node budgetStatus must be absent: {out}"
        );
    }
}
