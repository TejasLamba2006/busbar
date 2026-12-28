//! Ports of the executor-package Go tests `internal/proxy/executor/d*_test.go` .. `o*_test.go`.
//! Each test carries a `// go: <file>::<Test>` marker for `scripts/go_test_inventory.py`.

mod chat_lane;

use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::Value;

use super::{exec::exec, support::Mock};
use crate::{ExecRequest, ExecResponse};

/// A Chat Completions request against `mock` (private networking allowed), run through the
/// executor the registry picks for `provider`.
pub(super) async fn forward_chat(
    provider: &str,
    mock: &Mock,
    body: Value,
    stream: bool,
) -> busbar_core::Result<ExecResponse> {
    forward(provider, &mock.url, ProviderFormat::OpenAi, ClientFormat::Chat, body, stream).await
}

pub(super) async fn forward(
    provider: &str,
    url: &str,
    format: ProviderFormat,
    client: ClientFormat,
    body: Value,
    stream: bool,
) -> busbar_core::Result<ExecResponse> {
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("m")
        .to_owned();
    let request: ExecRequest = exec(provider, &model, url, format, client, body, stream);
    crate::registry::executor_for(provider).execute(request).await
}
