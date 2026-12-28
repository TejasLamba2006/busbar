use serde_json::Value;

use super::{DEFAULT_PROFILE_ARN_BUILDER, DEFAULT_PROFILE_ARN_SOCIAL};
use crate::ExecRequest;

pub(super) fn clean_model(model: &str) -> String {
    let model = model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .trim_end_matches("-thinking")
        .trim_end_matches("-agentic");
    model
        .split_once('(')
        .map_or(model, |(head, _)| head)
        .to_owned()
}

pub(super) fn normalize_model(model: &str) -> String {
    let lower = model.to_ascii_lowercase();
    let suffix_start = lower.len().saturating_sub(8);
    let id = if lower.len() >= 9
        && lower.as_bytes()[suffix_start - 1] == b'-'
        && lower.as_bytes()[suffix_start..]
            .iter()
            .all(u8::is_ascii_digit)
    {
        &lower[..suffix_start - 1]
    } else {
        &lower
    };
    if id.contains("sonnet") {
        if id.contains("5.5") || id.contains("5-5") {
            "claude-sonnet-5.5".into()
        } else if id.contains("4.6") || id.contains("4-6") {
            "claude-sonnet-4.6".into()
        } else if id.contains("sonnet-5") || id.contains("sonnet.5") {
            "claude-sonnet-5".into()
        } else if id.contains("4.5") || id.contains("4-5") {
            "claude-sonnet-4.5".into()
        } else if id.contains("sonnet-4") || id.contains("sonnet.4") {
            "claude-sonnet-4".into()
        } else {
            "claude-sonnet-4.5".into()
        }
    } else if id.contains("fable") {
        "claude-fable-5".into()
    } else if id.contains("opus") {
        if id.contains("5.5") || id.contains("5-5") {
            "claude-opus-5.5".into()
        } else if id.contains("opus-5") || id.contains("opus.5") || id.contains("opus 5") {
            "claude-opus-5".into()
        } else if id.contains("4.8") || id.contains("4-8") {
            "claude-opus-4.8".into()
        } else if id.contains("4.7") || id.contains("4-7") {
            "claude-opus-4.7".into()
        } else if id.contains("4.5") || id.contains("4-5") {
            "claude-opus-4.5".into()
        } else {
            "claude-opus-4.6".into()
        }
    } else if id.contains("haiku") {
        if id.contains("5.5") || id.contains("5-5") {
            "claude-haiku-5.5".into()
        } else {
            "claude-haiku-4.5".into()
        }
    } else if id == "auto" {
        "auto".into()
    } else if id.contains("deepseek") {
        "deepseek-3.2".into()
    } else if id.contains("glm") {
        "glm-5".into()
    } else if id.contains("minimax") {
        if id.contains("2.5") || id.contains("2-5") {
            "minimax-m2.5".into()
        } else {
            "minimax-m2.1".into()
        }
    } else if id.contains("qwen") {
        "qwen3-coder-next".into()
    } else if id.contains("kimi") {
        "kimi-k3".into()
    } else if id.contains("gpt") {
        if id.contains("terra") {
            "gpt-5.6-terra".into()
        } else if id.contains("luna") {
            "gpt-5.6-luna".into()
        } else if id.contains("sol") || id.contains("5.6") || id.contains("5-6") {
            "gpt-5.6-sol".into()
        } else {
            model.into()
        }
    } else {
        model.into()
    }
}

pub(crate) fn profile_arn(req: &ExecRequest) -> String {
    let arn = req
        .conn_data
        .get("profileArn")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let method = req
        .conn_data
        .get("authMethod")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !arn.is_empty() && !matches!(method, "api_key" | "idc" | "external_idp") {
        return arn.to_owned();
    }
    if matches!(method, "api_key" | "idc" | "external_idp") {
        return String::new();
    }
    if matches!(method, "google" | "github") {
        DEFAULT_PROFILE_ARN_SOCIAL.into()
    } else {
        DEFAULT_PROFILE_ARN_BUILDER.into()
    }
}

pub(crate) fn clean_body(body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    object.remove("systemPrompt");
    object.remove("agentMode");
    let Some(state) = object
        .get_mut("conversationState")
        .and_then(Value::as_object_mut)
    else {
        normalize_user_turn(body);
        return;
    };
    state.remove("agentContinuationId");
    state.remove("agentTaskType");
    if let Some(history) = state.get_mut("history").and_then(Value::as_array_mut) {
        for turn in history {
            normalize_user_turn(turn);
        }
    }
    if let Some(current) = state.get_mut("currentMessage") {
        normalize_user_turn(current);
    }
}

fn normalize_user_turn(turn: &mut Value) {
    let Some(user) = turn
        .get_mut("userInputMessage")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    if user
        .get("content")
        .and_then(Value::as_str)
        .is_some_and(|content| !content.trim().is_empty())
    {
        return;
    }
    let has_results = user
        .get("userInputMessageContext")
        .and_then(|context| context.get("toolResults"))
        .and_then(Value::as_array)
        .is_some_and(|results| !results.is_empty());
    user.insert(
        "content".into(),
        Value::String(
            if has_results {
                "Tool results provided."
            } else {
                "continue"
            }
            .into(),
        ),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // go: internal/proxy/executor/kiro_normalize_test.go::TestNormalizeKiroUpstreamModelId
    // go: internal/proxy/executor/kiro_profile_arn_test.go::TestKiroUpstreamBody_BuilderIDWithoutArnGetsDefaultProfile
    fn model_aliases_and_account_bound_profile_policy() {
        assert_eq!(
            normalize_model("claude-sonnet-4-5-20250929"),
            "claude-sonnet-4.5"
        );
        assert_eq!(
            normalize_model("claude-opus-4-5-20251101"),
            "claude-opus-4.5"
        );
        assert_eq!(
            normalize_model("claude-haiku-4-5-20251001"),
            "claude-haiku-4.5"
        );
        assert_eq!(
            normalize_model("claude-opus-4-8-20251002"),
            "claude-opus-4.8"
        );
        assert_eq!(
            normalize_model("claude-sonnet-4-6-20250101"),
            "claude-sonnet-4.6"
        );
        assert_eq!(normalize_model("MiniMax-M2.5"), "minimax-m2.5");
        assert_eq!(
            normalize_model("claude-opus-4-8-20251002"),
            "claude-opus-4.8"
        );
        assert_eq!(
            normalize_model("claude-sonnet-4-6-20250101"),
            "claude-sonnet-4.6"
        );
        let req = ExecRequest {
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            provider: "kiro".into(),
            model: "m".into(),
            upstream: crate::Upstream {
                url: String::new(),
                format: busbar_providers::registry::ProviderFormat::OpenAi,
                auth_header: None,
                auth_scheme: busbar_providers::registry::AuthScheme::Bearer,
                headers: vec![],
            },
            credential: String::new(),
            body: Value::Null,
            stream: false,
            client_format: busbar_core::ClientFormat::Chat,
            connection_id: String::new(),
            auth_type: String::new(),
            api_key_id: String::new(),
            session_id: String::new(),
            conn_data: Default::default(),
            proxy_url: None,
            started: std::time::Instant::now(),
        };
        assert_eq!(profile_arn(&req), DEFAULT_PROFILE_ARN_BUILDER);
        let mut req = req;
        req.conn_data.insert("authMethod".into(), Value::String("idc".into()));
        assert!(profile_arn(&req).is_empty());
        req.conn_data.insert("authMethod".into(), Value::String("builder-id".into()));
        req.conn_data.insert("profileArn".into(), Value::String("arn:explicit".into()));
        assert_eq!(profile_arn(&req), "arn:explicit");
        req.conn_data.remove("profileArn");
        req.conn_data.insert("authMethod".into(), Value::String("google".into()));
        assert_eq!(profile_arn(&req), DEFAULT_PROFILE_ARN_SOCIAL);
        req.conn_data.insert("authMethod".into(), Value::String("api_key".into()));
        assert!(profile_arn(&req).is_empty());
    }
}
