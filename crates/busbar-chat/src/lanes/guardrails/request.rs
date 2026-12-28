//! What one chat request carries into its attempts: the resolved outbound policy, the compiled
//! response schema and the operator's hooks (Go puts these on the request context).

use std::fmt;
use std::sync::Arc;

use bytes::Bytes;
use busbar_core::ClientFormat;
use busbar_db::settings::SettingsData;
use busbar_executor::{ExecBody, ExecResponse};
use busbar_policy::guardrails::{
    Direction, HookRejection, HookStage, MaskAllow, Policy, RequestTaps, ResponseSchema,
    StreamFormat, Target,
};
use serde_json::Value;

use super::hooks::{HttpHooks, stage_for};
use super::stream::{Guarded, Released};
use super::{audit, blocked_body, refusal_response};
use crate::ChatState;

/// Why a served answer was withheld.
pub enum Refusal {
    /// The outbound policy blocked the reply.
    Blocked,
    /// A hook stage answered, or a blocking hook failed.
    Hook(HookRejection),
}

impl Refusal {
    /// The terminal answer for the walk and the usage log.
    pub fn into_response(self) -> ExecResponse {
        match self {
            Self::Blocked => refusal_response(451, blocked_body().into_bytes()),
            Self::Hook(rejection) => refusal_response(rejection.status, rejection.body),
        }
    }
}

#[derive(Clone, Default)]
pub struct RequestGuardrails {
    /// Present only when a policy or a response schema applies: a request without either carries
    /// nothing and its replies are never buffered or copied on its account.
    taps: Option<Arc<RequestTaps>>,
    hooks: Option<Arc<HookStage>>,
}

impl fmt::Debug for RequestGuardrails {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestGuardrails")
            .field("taps", &self.taps.is_some())
            .field("hooks", &self.hooks.is_some())
            .finish()
    }
}

impl RequestGuardrails {
    /// Resolve the request's guardrail state once, for every attempt.
    ///
    /// `schema_source` is the client's own body, passed only when it carries a `response_format`:
    /// the schema is compiled from what the caller asked for, whatever later stages do to the body.
    /// `masked` are the values the inbound tap masked, which a reply may echo back.
    pub fn resolve(
        state: &ChatState,
        settings: Option<&SettingsData>,
        api_key_id: &str,
        model: &str,
        request_id: &str,
        schema_source: Option<&[u8]>,
        masked: Option<MaskAllow>,
    ) -> Self {
        let target = Target {
            provider: String::new(),
            model: model.to_owned(),
            api_key_id: api_key_id.to_owned(),
        };
        let engine = state.guardrail_policies.engine_for(&target);
        let schema = schema_source.and_then(ResponseSchema::compile_from_body);
        let taps = (engine.is_some() || schema.is_some()).then(|| {
            let enabled = settings.is_none_or(SettingsData::guardrails_enabled);
            let sink = audit::sink(state, Direction::Outbound, request_id);
            let schema = schema.map(|mut schema| {
                schema.audit = Some(sink.clone());
                schema
            });
            let mut taps = RequestTaps::new()
                .with_switch(Some(Arc::new(move || enabled)))
                .with_policy(engine.map(|engine| Policy {
                    engine,
                    audit: Some(sink),
                    target,
                    mask_allow: masked,
                }));
            if let Some(source) = schema_source
                && schema.is_some()
            {
                taps = taps.with_json_fence(source);
            }
            Arc::new(taps.with_response_schema(schema))
        });
        Self {
            taps,
            hooks: stage_for(settings, request_id, api_key_id).map(Arc::new),
        }
    }

    /// The pre-call hook stage, run for each attempt on the body about to be dialed.
    pub async fn pre_call(
        &self,
        state: &ChatState,
        model: &str,
        body: &mut Value,
    ) -> Result<(), Refusal> {
        let Some(stage) = self.hooks.as_deref().filter(|stage| !stage.pre.is_empty()) else {
            return Ok(());
        };
        let mut stage = stage.clone();
        stage.model = model.to_owned();
        let sent = serde_json::to_vec(body).unwrap_or_default();
        let answered = stage
            .run_pre(&HttpHooks(state.http_pool.clone()), sent.clone())
            .await
            .map_err(Refusal::Hook)?;
        if answered != sent
            && let Ok(rewritten) = serde_json::from_slice(&answered)
        {
            *body = rewritten;
        }
        Ok(())
    }

    /// The reply side for one served attempt: the outbound policy and schema, then (buffered
    /// replies only, as in Go) the post-call hooks. A stream is wrapped, not buffered.
    pub async fn filter(
        &self,
        state: &ChatState,
        client_format: ClientFormat,
        model: &str,
        mut response: ExecResponse,
    ) -> Result<ExecResponse, Refusal> {
        match response.body {
            ExecBody::Buffered(body) => {
                let mut body = body;
                if let Some(taps) = &self.taps {
                    body = Bytes::from(taps.apply_buffered(&body).map_err(|_| Refusal::Blocked)?);
                }
                if let Some(stage) = self.hooks.as_deref().filter(|stage| !stage.post.is_empty()) {
                    let mut stage = stage.clone();
                    stage.model = model.to_owned();
                    body = stage
                        .run_post(&HttpHooks(state.http_pool.clone()), body.to_vec())
                        .await
                        .map_err(Refusal::Hook)?
                        .into();
                }
                response.body = ExecBody::Buffered(body);
            }
            ExecBody::Stream(stream) => {
                let released = Released::default();
                let format = match client_format {
                    ClientFormat::Claude => StreamFormat::Claude,
                    ClientFormat::Responses => StreamFormat::Responses,
                    ClientFormat::Chat => StreamFormat::OpenAi,
                };
                let tap = self
                    .taps
                    .as_ref()
                    .and_then(|taps| taps.apply_outbound(released.clone(), format));
                response.body = ExecBody::Stream(match tap {
                    Some(tap) => Box::pin(Guarded::new(stream, tap, released)),
                    None => stream,
                });
            }
        }
        Ok(response)
    }
}
