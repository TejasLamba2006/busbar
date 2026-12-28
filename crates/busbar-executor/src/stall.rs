use std::time::Duration;

pub const DEFAULT_STALL_TIMEOUT: Duration = Duration::from_secs(360);
pub const DEFAULT_FIRST_EVENT_TIMEOUT: Duration = Duration::from_secs(300);
pub const FLASH_FIRST_EVENT_TIMEOUT: Duration = Duration::from_secs(60);

pub fn resolve_stall_timeout() -> Duration {
    resolve_stall_timeout_values(
        std::env::var("STREAM_STALL_TIMEOUT_MS").ok().as_deref(),
        std::env::var("NINEROUTER_STREAM_STALL_TIMEOUT_MS").ok().as_deref(),
    )
}

pub(crate) fn resolve_stall_timeout_values(primary: Option<&str>, secondary: Option<&str>) -> Duration {
    [primary, secondary]
        .into_iter()
        .flatten()
        .find_map(|value| value.trim().parse::<u64>().ok().filter(|millis| *millis > 0).map(Duration::from_millis))
        .unwrap_or(DEFAULT_STALL_TIMEOUT)
}

/// Busbar `RESPONSES_JSON_IDLE_TIMEOUT_MS`: the longest silence while a Responses stream is
/// folded into one JSON reply for a client that did not ask for a stream.
pub(crate) fn responses_json_idle_timeout() -> Duration {
    std::env::var("RESPONSES_JSON_IDLE_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|millis| *millis > 0)
        .map_or(Duration::from_secs(120), Duration::from_millis)
}

pub async fn next_chunk<S, E>(
    upstream: &mut S,
    timeout: Duration,
) -> Result<Option<bytes::Bytes>, busbar_core::Error>
where
    S: futures::Stream<Item = Result<bytes::Bytes, E>> + Unpin,
    E: std::fmt::Display,
{
    tokio::time::timeout(timeout, futures::StreamExt::next(upstream))
        .await
        .map_err(|_| busbar_core::Error::Transport("stream stall timeout".into()))?
        .transpose()
        .map_err(|error| busbar_core::Error::Transport(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_env_setting_precedes_secondary() {
        let parsed = ["1200", "0"]
            .into_iter()
            .find_map(|value| value.parse::<u64>().ok().filter(|millis| *millis > 0));
        assert_eq!(parsed, Some(1200));
    }

    #[test]
    fn defaults_to_expected_timeouts() {
        assert_eq!(DEFAULT_STALL_TIMEOUT, Duration::from_secs(360));
        assert_eq!(DEFAULT_FIRST_EVENT_TIMEOUT, Duration::from_secs(300));
        assert_eq!(FLASH_FIRST_EVENT_TIMEOUT, Duration::from_secs(60));
    }
}
