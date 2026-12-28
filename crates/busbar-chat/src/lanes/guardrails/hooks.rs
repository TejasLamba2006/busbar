//! Operator HTTP hooks (Go `handlers/chat/hooks.go` and the transport half of
//! `guardrails/hooks.go`): the settings name the URLs, this module dials them.

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use busbar_db::settings::SettingsData;
use busbar_executor::HttpPool;
use busbar_policy::guardrails::{HookCaller, HookConfig, HookReply, HookStage};

/// Posts hook payloads through the shared pool, whose clients refuse private targets the way
/// the rest of the gateway's outbound calls do.
pub(super) struct HttpHooks(pub(super) Arc<HttpPool>);

impl HookCaller for HttpHooks {
    fn call<'a>(
        &'a self,
        hook: &'a HookConfig,
        payload: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = HookReply> + Send + 'a>> {
        Box::pin(async move {
            let bound = Duration::from_millis(hook.effective_timeout_ms());
            let exchange = async {
                let client = self
                    .0
                    .client(None, "rustls", &hook.url, false)
                    .await
                    .map_err(|error| error.to_string())?;
                let response = client
                    .post(&hook.url)
                    .header("content-type", "application/json")
                    .body(payload.to_vec())
                    .send()
                    .await
                    .map_err(|error| error.without_url().to_string())?;
                let status = response.status().as_u16();
                let body = response
                    .bytes()
                    .await
                    .map_err(|error| error.without_url().to_string())?;
                if body.len() > busbar_policy::constants::MAX_UPSTREAM_BODY_BYTES {
                    return Err("hook response too large".to_owned());
                }
                Ok((status, body.to_vec()))
            };
            tokio::time::timeout(bound, exchange)
                .await
                .unwrap_or_else(|_| Err(format!("timed out after {}ms", bound.as_millis())))
        })
    }
}

/// The request's hook lists from its settings row; `None` when no hook is configured, the
/// default, which makes no network call.
pub(super) fn stage_for(
    settings: Option<&SettingsData>,
    request_id: &str,
    api_key_id: &str,
) -> Option<HookStage> {
    let settings = settings
        .filter(|s| !s.pre_call_hooks.is_empty() || !s.post_call_hooks.is_empty())?;
    let convert = |hooks: &[busbar_db::settings::HookConfig]| {
        hooks
            .iter()
            .map(|hook| HookConfig {
                url: hook.url.clone(),
                timeout_ms: hook.timeout_ms,
                blocking: hook.blocking,
            })
            .collect()
    };
    Some(HookStage {
        pre: convert(&settings.pre_call_hooks),
        post: convert(&settings.post_call_hooks),
        model: String::new(),
        request_id: request_id.to_owned(),
        api_key_id: api_key_id.to_owned(),
    })
}
