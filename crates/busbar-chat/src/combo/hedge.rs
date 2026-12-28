use crate::attempt::{AttemptRequest, ModelAttempt};
use busbar_core::{Error, Result};
use busbar_executor::{ExecBody, ExecResponse};
use serde_json::Value;
use std::time::Duration;

pub const HEDGE_DELAY: Duration = Duration::from_secs(15);
pub const HEDGE_DRAIN: Duration = Duration::from_secs(5);

/// The delayed hedge runs only for streaming, with a next member, when the
/// hedge window fits inside the member's first-response budget.
pub fn hedge_arms(
    streaming: bool,
    next_member_exists: bool,
    budget: Duration,
    delay: Duration,
) -> bool {
    streaming && next_member_exists && !budget.is_zero() && delay < budget
}

#[allow(clippy::too_many_arguments)]
pub async fn race_first_bytes(
    attempt: &dyn ModelAttempt,
    first_model: &str,
    second_model: &str,
    body: Value,
    stream: bool,
    client_format: busbar_core::ClientFormat,
    delay: Duration,
    budget: Duration,
) -> Result<(String, ExecResponse)> {
    let first = next_output(
        attempt,
        first_model,
        body.clone(),
        stream,
        client_format,
        budget,
    );
    tokio::pin!(first);
    tokio::select! {
        result = &mut first => {
            match result {
                Ok(response) => Ok((first_model.to_owned(), response)),
                // An in-band error is the member's verdict: the next member is never tried.
                Err(first_error) if crate::combo::dispatch::is_inband_error(&first_error) => Err(first_error),
                Err(first_error) => match next_output(attempt, second_model, body, stream, client_format, budget).await {
                    Ok(response) => Ok((second_model.to_owned(), response)),
                    Err(_) => Err(first_error),
                },
            }
        }
        _ = tokio::time::sleep(delay) => {
            // The hedge starts beside the still-running primary. Whichever
            // commits a first byte wins and the other future is dropped, which
            // cancels its upstream request; only the winner's response is ever
            // returned, so no loser byte can reach the client. A failure of one
            // arm never ends the race while the other can still answer.
            let second = next_output(attempt, second_model, body, stream, client_format, budget);
            tokio::pin!(second);
            tokio::select! {
                result = &mut first => match result {
                    Ok(response) => Ok((first_model.to_owned(), response)),
                    Err(first_error) if crate::combo::dispatch::is_inband_error(&first_error) => Err(first_error),
                    Err(first_error) => match second.await {
                        Ok(response) => Ok((second_model.to_owned(), response)),
                        Err(_) => Err(first_error),
                    },
                },
                result = &mut second => match result {
                    Ok(response) => Ok((second_model.to_owned(), response)),
                    Err(_) => first.await.map(|response| (first_model.to_owned(), response)),
                },
            }
        }
    }
}

async fn next_output(
    attempt: &dyn ModelAttempt,
    model: &str,
    body: Value,
    stream_requested: bool,
    client_format: busbar_core::ClientFormat,
    budget: Duration,
) -> Result<ExecResponse> {
    tokio::time::timeout(
        budget,
        next_output_until_first_bytes(attempt, model, body, stream_requested, client_format),
    )
    .await
    .map_err(|_| Error::Upstream {
        status: 504,
        body: format!("hedged model response timeout: {model}"),
    })?
}

async fn next_output_until_first_bytes(
    attempt: &dyn ModelAttempt,
    model: &str,
    body: Value,
    stream_requested: bool,
    client_format: busbar_core::ClientFormat,
) -> Result<ExecResponse> {
    let response = attempt
        .attempt(AttemptRequest {
            model: model.to_owned(),
            body,
            stream: stream_requested,
            client_format,
        })
        .await?;
    if !(200..300).contains(&response.status) {
        let status = response.status;
        let detail = match response.body {
            ExecBody::Buffered(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            ExecBody::Stream(_) => "upstream stream error".into(),
        };
        return Err(Error::Upstream {
            status,
            body: detail,
        });
    }
    if !stream_requested {
        return Ok(response);
    }
    // A raced member commits on its first client-visible output; role-only
    // preambles are held back, exactly like the content peeker in front of it.
    crate::combo::dispatch::wait_for_first_content(response).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arms_only_for_streaming_next_member_with_budget_headroom() {
        let delay = HEDGE_DELAY;
        assert!(!hedge_arms(false, true, Duration::from_secs(20), delay));
        assert!(!hedge_arms(true, false, Duration::from_secs(20), delay));
        assert!(!hedge_arms(true, true, Duration::from_secs(15), delay));
        assert!(hedge_arms(true, true, Duration::from_secs(16), delay));
    }
}

#[cfg(test)]
#[path = "hedge_tests.rs"]
pub(crate) mod go_tests;
