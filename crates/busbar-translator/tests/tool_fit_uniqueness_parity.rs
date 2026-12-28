use std::collections::HashSet;

use busbar_translator::shared::{
    fingerprint::restore_tool_names_in_payload,
    tool_fit::{MAX_TOOL_NAME_LENGTH, fit_names_in_map},
};
use serde_json::{Value, json};

#[test]
fn test_tool_fit_existing_uniqueness_and_restore() {
    let shared = "mcp__enterprise_cloud_cluster_management__execute_critical_operation_step_";
    let originals = [
        format!("{shared}provision_primary_database_node"),
        format!("{shared}provision_secondary_replica_node"),
        format!("{shared}provision_tertiary_witness_node"),
        format!("{shared}provision_quaternary_backup_node"),
    ];
    let short = "read_system_metrics";
    let boundary = "exactly_sixty_four_characters_long_tool_name_abcdefghijklmnopqrs";
    assert_eq!(boundary.len(), MAX_TOOL_NAME_LENGTH);
    let mut request = json!({
        "tools": originals.iter().enumerate().map(|(i,name)| json!({"type":"function","function":{"name":name,"description":format!("node {i}")}})).chain([json!({"type":"function","function":{"name":short}}),json!({"type":"function","function":{"name":boundary}})]).collect::<Vec<_>>(),
        "messages":[
            {"role":"assistant","tool_calls":[{"id":"call_a","type":"function","function":{"name":originals[0]}},{"id":"call_b","type":"function","function":{"name":originals[1]}}]},
            {"role":"tool","name":originals[0],"tool_call_id":"call_a","content":"ok"},
            {"role":"tool","name":short,"tool_call_id":"call_s","content":"metrics"}
        ],
        "tool_choice":{"type":"function","function":{"name":originals[2]}}
    });
    let aliases = fit_names_in_map(request.as_object_mut().unwrap(), "openai");
    assert_eq!(aliases.len(), originals.len());
    assert!(!aliases.contains_key(short));
    assert!(!aliases.contains_key(boundary));
    let unique: HashSet<_> = aliases.keys().collect();
    assert_eq!(unique.len(), aliases.len());
    assert!(
        aliases
            .keys()
            .all(|name| name.len() <= MAX_TOOL_NAME_LENGTH)
    );
    let mut short_request = json!({"tools":[{"type":"function","function":{"name":"tool_one"}},{"type":"function","function":{"name":"tool_two"}}]});
    assert!(fit_names_in_map(short_request.as_object_mut().unwrap(), "deepseek").is_empty());
    for original in &originals {
        assert!(aliases.values().any(|name| name == original));
    }
    for (index, original) in originals.iter().enumerate() {
        let mapped = &request["tools"][index]["function"]["name"];
        assert_eq!(aliases[mapped.as_str().unwrap()], *original);
    }
    assert_eq!(
        request["messages"][0]["tool_calls"][0]["function"]["name"],
        request["messages"][1]["name"]
    );
    assert_eq!(
        request["messages"][0]["tool_calls"][1]["function"]["name"],
        aliases
            .iter()
            .find(|(_, name)| name.as_str() == originals[1])
            .unwrap()
            .0
            .as_str()
    );
    assert_eq!(request["messages"][2]["name"], short);
    assert_eq!(
        aliases[request["tool_choice"]["function"]["name"].as_str().unwrap()],
        originals[2]
    );

    for (alias, original) in &aliases {
        let payload = serde_json::to_vec(
            &json!({"choices":[{"message":{"tool_calls":[{"function":{"name":alias}}]}}]}),
        )
        .unwrap();
        let restored: Value =
            serde_json::from_slice(&restore_tool_names_in_payload(&payload, &aliases)).unwrap();
        assert_eq!(
            restored.pointer("/choices/0/message/tool_calls/0/function/name"),
            Some(&json!(original))
        );
    }
    let mut short_request = json!({"tools":[{"type":"function","function":{"name":"tool_one"}},{"type":"function","function":{"name":"tool_two"}}]});
    assert!(fit_names_in_map(short_request.as_object_mut().unwrap(), "deepseek").is_empty());
}
