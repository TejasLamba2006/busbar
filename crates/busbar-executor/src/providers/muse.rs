use async_trait::async_trait;
use busbar_core::{ClientFormat, Result};
use busbar_providers::registry::ProviderFormat;
use serde_json::Value;

use crate::{ExecRequest, ExecResponse, Executor, OpenAiExecutor};

pub struct MuseExecutor;

const MUSE_OUTPUT_FLOOR: u64 = 512;

/// The wire model id. The `(level)` suffix and the reasoning dialect are the chat layer's
/// thinking pass; the executor only drops the provider prefix and a `:tag`.
fn muse_clean_model(model: &str) -> String {
    let model = model.split_once('/').map_or(model, |(_, model)| model);
    let model = model.split_once(':').map_or(model, |(name, _)| name);
    model.split_once('(').map_or(model, |(name, _)| name).to_owned()
}

fn muse_model(body: &Value, fallback: &str) -> String {
    let model = body
        .as_object()
        .and_then(|object| object.iter().find(|(key, _)| key.eq_ignore_ascii_case("model")))
        .and_then(|(_, model)| model.as_str())
        .unwrap_or(fallback);
    muse_clean_model(model)
}

#[async_trait]
impl Executor for MuseExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        let model = muse_model(&req.body, &req.model);
        let model_for_floor = model.clone();
        let base = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or(&req.upstream.url)
            .trim_end_matches('/');
        let base = base
            .strip_suffix("/chat/completions")
            .or_else(|| base.strip_suffix("/responses"))
            .unwrap_or(base);
        normalize_spark_output_budget(&mut req.body, &model);
        let responses_lane = req.client_format == ClientFormat::Responses
            || busbar_providers::models::get_model_formats("muse", &model).is_none_or(|formats| {
                !formats.supports_format(busbar_providers::models::WireFormat::OpenAi)
                    && formats.target_format == busbar_providers::models::WireFormat::OpenAiResponses
            });
        if req.auth_type == "oauth" {
            req.upstream
                .headers
                .push(("x-api-version".into(), "1.0.0".into()));
        }
        let fold = responses_lane && !req.stream;
        let client_format = req.client_format;
        let fold_timeout = crate::executors::provider_stall_timeout(&req);
        let own_tools = busbar_translator::shared::sanitize::own_schema_tools(&req.body);
        if responses_lane {
            req.upstream.url = format!("{base}/responses");
            req.upstream.format = ProviderFormat::OpenAiResponses;
            if req.client_format != ClientFormat::Responses {
                req.body = crate::client_wire::responses_body(&req)?;
            }
            req.body["model"] = Value::String(model);
            if fold {
                // Go consumes the Responses lane frame by frame: a non-streaming caller asks
                // for the event stream and gets it re-aggregated on the way out.
                req.client_format = ClientFormat::Responses;
                req.stream = true;
                req.body["stream"] = Value::Bool(true);
            }
        } else {
            req.upstream.url = format!("{base}/chat/completions");
            req.body["model"] = Value::String(model);
        }
        normalize_spark_output_budget(&mut req.body, &model_for_floor);
        let mut response = OpenAiExecutor.execute(req).await?;
        if fold && (200..300).contains(&response.status) {
            return crate::providers::codex::fold_nonstream_response(
                response,
                client_format,
                &own_tools,
                fold_timeout,
            )
            .await;
        }
        if (response.status == 402 || response.status == 403)
            && let crate::ExecBody::Buffered(body) = &response.body
            && let Ok(value) = serde_json::from_slice::<Value>(body)
        {
            let message = value
                .pointer("/error/message")
                .or_else(|| value.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if [
                "insufficient",
                "balance",
                "credit",
                "quota",
                "exhaust",
                "limit",
                "余额",
                "积分",
                "额度",
                "不足",
                "用完",
                "上限",
            ]
            .iter()
            .any(|word| message.to_ascii_lowercase().contains(word))
            {
                response.status = 429;
            }
        }
        Ok(response)
    }
}

fn normalize_spark_output_budget(body: &mut Value, model: &str) {
    if !model.to_ascii_lowercase().contains("muse-spark") {
        return;
    }
    let Some(object) = body.as_object_mut() else {
        return;
    };
    for key in ["max_tokens", "max_output_tokens", "max_completion_tokens"] {
        let below_floor = object
            .get(key)
            .and_then(Value::as_f64)
            .is_some_and(|value| {
                value.is_finite() && value >= 0.0 && value < MUSE_OUTPUT_FLOOR as f64
            });
        if below_floor {
            object.insert(key.into(), Value::from(MUSE_OUTPUT_FLOOR));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // go: internal/proxy/executor/musespark_min_output_test.go::TestClampMuseSparkOutputBudgetRaisesOnlyTinyCallerBudgets
    #[test]
    fn spark_budget_floor_matches_go_cases() {
        let cases = [
            ("muse-spark-1.3-contributor-free", "max_tokens", 64, 512),
            ("muse-spark-1.3", "max_output_tokens", 511, 512),
            ("muse-spark-1.3", "max_tokens", 512, 512),
            ("muse-spark-1.3", "max_tokens", 128000, 128000),
        ];
        for (model, key, budget, expected) in cases {
            let mut body = json!({key: budget});
            normalize_spark_output_budget(&mut body, model);
            assert_eq!(body[key], expected, "model={model}, key={key}");
        }
        let mut absent = json!({"input":"hi"});
        normalize_spark_output_budget(&mut absent, "muse-spark-1.3");
        assert_eq!(absent, json!({"input":"hi"}));
        let mut string_budget = json!({"max_tokens":"64"});
        normalize_spark_output_budget(&mut string_budget, "muse-spark-1.3");
        assert_eq!(string_budget["max_tokens"], "64");
        let mut sibling = json!({"max_tokens":64});
        normalize_spark_output_budget(&mut sibling, "grok-4.6");
        assert_eq!(sibling["max_tokens"], 64);
    }

    #[test]
    fn spark_budget_floor_only_raises_numeric_budgets() {
        let mut body = json!({"max_tokens": 64, "max_output_tokens": "64", "max_completion_tokens": 1024});
        normalize_spark_output_budget(&mut body, "muse-spark-1.3");
        assert_eq!(body["max_tokens"], 512);
        assert_eq!(body["max_output_tokens"], "64");
        assert_eq!(body["max_completion_tokens"], 1024);
    }

    // go: internal/proxy/executor/muse_test.go::TestMuseModel_LenientAboutClientBodies
    #[test]
    fn reads_client_model_keys_case_insensitively_and_strips_prefix() {
        for (input, expected) in [
            (r#"{"model":"muse/muse-spark-1.3"}"#, "muse-spark-1.3"),
            (r#"{"Model":"muse/muse-spark-1.3"}"#, "muse-spark-1.3"),
            (r#"{"MODEL":"muse/muse-spark-1.3"}"#, "muse-spark-1.3"),
            (r#"{"model":"muse/a","model":"muse/muse-spark-1.3"}"#, "muse-spark-1.3"),
            (r#"{"stream":true}"#, ""),
            (r#""muse/muse-spark-1.3""#, ""),
        ] {
            let body: Value = serde_json::from_str(input).unwrap_or(Value::Null);
            let got = muse_model(&body, "");
            assert_eq!(got, expected, "body={input}");
        }
    }
}
