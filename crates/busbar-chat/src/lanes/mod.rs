//! Pure provider-lane request shaping and routing helpers.

pub mod access;
pub mod acp;
pub mod antigravity;
pub mod antigravity_project;
pub mod body_shape;
pub mod cache;
pub mod catalog;
pub mod catalog_http;
pub mod catalog_sync;
pub mod claude;
pub mod claude_account;
pub mod claude_beta;
pub mod claude_error;
pub mod claude_tools;
pub mod claude_version;
pub mod codex;
pub mod codex_version;
pub mod codex_quota;
pub mod compat;
pub mod deprecation;
pub mod gemini;
pub mod gemini_continuation;
pub mod gemini_http;
pub mod guardrails;
pub mod lease;
pub(crate) mod refused_parameter;
pub mod response_cache;
pub(crate) mod thinking_signature;

#[cfg(test)]
mod tests {
    use super::{
        access, cache, claude, claude_version, codex_quota, gemini, lease,
    };
    use http::{HeaderMap, HeaderValue};
    use serde_json::Value;
    use std::time::Duration;

    #[test]
    fn claude_billing_and_beta_fingerprints_follow_request_content() {
        assert!(claude_version::compare_versions("2.10.0", "2.9.99").is_gt());
        assert!(claude_version::compare_versions("bad", "1.0.0").is_lt());

        let request = serde_json::json!({"model":"claude-opus-5-5","messages":[{"role":"user","content":"hello world"}]});
        assert!(claude::billing_text(&request, "2.1.337").contains("cc_version=2.1.337.576;"));
        let betas = claude::select_betas(
            "claude-opus-5-5",
            &request,
            claude::BetaOptions {
                oauth: true,
                first_party: true,
                client_beta: None,
                client: None,
            },
        );
        assert!(betas.contains("claude-code-20250219"));
        assert!(betas.contains("oauth-2025-04-20"));
        assert!(betas.contains("extended-cache-ttl-2025-04-11"));
    }

    #[test]
    fn compact_model_requires_marked_compaction_turn() {
        assert_eq!(claude::build_hash("hello world", "2.1.337"), "576");
        assert_eq!(claude::build_hash("", "2.1.337"), "089");
        assert_eq!(claude::xxhash64(b"", 0), 0xEF46DB3751D8E999);
        assert_eq!(claude::xxhash64(b"abc", 0), 0x44BC2CF5AD770999);
        let mut request = serde_json::json!({"model":"claude-opus-5-5","messages":[{"role":"user","content":"hi"}]});
        claude::cloak_request(&mut request, "token", "session", "conn", "2.1.337", None);
        assert!(
            request
                .pointer("/system/0/text")
                .and_then(Value::as_str)
                .is_some_and(|text| text.starts_with("x-anthropic-billing-header:"))
        );
        assert!(claude::sign_billing(&mut request));
        assert!(
            !request
                .pointer("/metadata/user_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .contains("cch")
        );

        assert_eq!(
            claude::derive_uuid("account"),
            claude::derive_uuid("account")
        );
        assert_ne!(
            claude::connection_identity("token", "conn-a").0,
            claude::connection_identity("token", "conn-b").0
        );
        assert_eq!(
            claude::compact_model("groq/model", "auto", "compaction"),
            Some("groq/model".into())
        );
        assert_eq!(
            claude::compact_model(" groq/model ", "REACTIVE", ""),
            Some("groq/model".into())
        );
        assert_eq!(claude::compact_model("groq/model", "auto", "tool"), None);
        assert_eq!(claude::compact_model("groq,other", "auto", ""), None);
        assert_eq!(claude::compact_model("[1m]", "auto", ""), None);
    }

    #[test]
    fn claude_version_precedence_and_user_agent_rewrite() {
        assert_eq!(
            claude_version::select_version(Some("1.2.3"), Some("9.9.9"), Some("8.8.8")),
            "1.2.3"
        );
        assert_eq!(
            claude_version::select_version(None, Some("2.1.999"), Some("9.9.9")),
            "2.1.999"
        );
        assert_eq!(
            claude_version::select_version(None, None, Some("2.1.1000")),
            "2.1.1000"
        );
        assert_eq!(
            claude_version::apply_user_agent_version("claude-cli/1.2.3 (external, cli)", "2.0.0"),
            "claude-cli/2.0.0 (external, cli)"
        );
    }

    #[test]
    fn gemini_list_and_conversion_responses_match_sdk_shape() {
        let entry = gemini::model_entry("google/gemini-2.5").unwrap();
        let encoded = serde_json::to_value(entry).unwrap();
        assert_eq!(encoded["name"], "models/google/gemini-2.5");
        assert_eq!(encoded["supportedGenerationMethods"][0], "generateContent");
        let response = busbar_translator::gemini::client::chat_response_to_gemini(
            &serde_json::json!({"choices":[{"message":{"content":"hello"},"finish_reason":"stop"}],"usage":{"prompt_tokens":2,"completion_tokens":1,"total_tokens":3}}),
            "google/gemini-2.5",
        );
        assert_eq!(
            response
                .pointer("/candidates/0/content/parts/0/text")
                .and_then(Value::as_str),
            Some("hello")
        );
        assert_eq!(
            response
                .pointer("/usageMetadata/totalTokenCount")
                .and_then(Value::as_u64),
            Some(3)
        );
    }

    #[test]
    fn gemini_path_action_accepts_canonical_model_shapes() {
        assert_eq!(
            gemini::path_action("/v1beta/models/deepseek/deepseek-chat:generateContent"),
            Some(("deepseek/deepseek-chat".into(), false))
        );
        let model = gemini::model_entry("openai/gpt-4o").expect("model entry");
        assert_eq!(model.name, "models/openai/gpt-4o");
        assert_eq!(
            model.supported_generation_methods,
            ["generateContent", "streamGenerateContent"]
        );

        assert_eq!(
            gemini::path_action("/models/gemini-2.5:generateContent"),
            Some(("gemini-2.5".into(), false))
        );
        assert_eq!(
            gemini::path_action("models/google/gemini-2.5:streamGenerateContent?alt=sse"),
            Some(("google/gemini-2.5".into(), true))
        );
        assert_eq!(gemini::path_action("models/gemini-2.5:countTokens"), None);
    }

    #[test]
    fn access_rules_use_both_names_and_deny_wins() {
        assert_eq!(access::candidates("gpt-5(high)", None), ["gpt-5"]);
        assert!(access::model_allowed(
            &["*claude*".into()],
            &["claude-sonnet".into(), "anthropic/claude-sonnet".into()]
        ));
        assert!(!access::model_allowed(
            &["*".into(), "!haiku".into()],
            &["claude-haiku".into()]
        ));
        assert!(access::model_allowed(
            &["-haiku".into()],
            &["openai/gpt-4o".into()]
        ));
        assert!(access::model_allowed(&[], &["openai/gpt-4o".into()]));
    }

    #[test]
    fn lease_scope_and_fencing_inputs_are_validated() {
        let metadata =
            serde_json::json!({"scopes":["lease:exclusive"],"allowedConnections":["conn-a"]});
        let (scoped, allowed) = lease::key_scope(Some(&metadata));
        assert!(scoped);
        assert!(lease::connection_allowed(&allowed, "conn-a"));
        assert!(!lease::connection_allowed(&allowed, "conn-b"));
        assert!(lease::valid_owner_id(&format!("vlo_{}", "a".repeat(43))));
        assert!(!lease::valid_owner_id("vlo_short"));
    }

    #[test]
    fn cache_controls_use_header_precedence() {
        let mut request = HeaderMap::new();
        request.insert(
            "x-portkey-cache-force-refresh",
            HeaderValue::from_static("true"),
        );
        request.insert("x-busbar-cache-ttl", HeaderValue::from_static("-1"));
        let control = cache::parse_cache_control(&request);
        assert!(control.force_refresh);
        assert_eq!(control.ttl, None);

        let mut headers = HeaderMap::new();
        headers.insert("x-busbar-cache", HeaderValue::from_static("bypass"));
        headers.insert("x-busbar-cache-ttl", HeaderValue::from_static("30"));
        headers.insert(
            "x-tfy-cache-config",
            HeaderValue::from_static(r#"{"ttl":60,"namespace":"vendor"}"#),
        );
        headers.insert(
            "x-busbar-cache-namespace",
            HeaderValue::from_static("gateway"),
        );
        let controls = cache::parse_cache_control(&headers);
        assert!(controls.bypass);
        assert_eq!(controls.ttl, Some(Duration::from_secs(30)));
        assert_eq!(controls.namespace.as_deref(), Some("gateway"));
    }

    #[test]
    fn cache_control_values_match_go_header_contract() {
        for (name, value, expected) in [
            ("x-busbar-cache", "no-cache", (true, false, false)),
            ("x-busbar-cache", "bypass", (true, false, false)),
            ("x-busbar-cache", "force-refresh", (false, true, false)),
            ("x-busbar-cache", "no-store", (false, false, true)),
            (
                "x-portkey-cache-force-refresh",
                " TRUE ",
                (false, true, false),
            ),
            ("x-busbar-cache", "unknown", (false, false, false)),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(name, HeaderValue::from_str(value).unwrap());
            let control = cache::parse_cache_control(&headers);
            assert_eq!(
                (control.bypass, control.force_refresh, control.no_store),
                expected,
                "{name}: {value}"
            );
        }
        let mut invalid = HeaderMap::new();
        invalid.insert("x-busbar-cache-ttl", HeaderValue::from_static("-1"));
        invalid.insert("x-tfy-cache-config", HeaderValue::from_static("not json"));
        let control = cache::parse_cache_control(&invalid);
        assert_eq!(control.ttl, None);
        assert_eq!(control.namespace, None);
    }
    #[test]
    fn codex_quota_reset_requires_usage_limit_marker() {
        let now = chrono::DateTime::from_timestamp(100, 0).unwrap();
        let reset = codex_quota::quota_reset_at(
            br#"{"error":{"type":"usage_limit_reached","resets_in_seconds":60}}"#,
            now,
        )
        .unwrap();
        assert_eq!(reset.timestamp(), 160);
        assert!(codex_quota::quota_reset_at(br#"{"error":{"type":"rate_limit"}}"#, now).is_none());
    }
}
