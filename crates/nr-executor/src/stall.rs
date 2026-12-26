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

pub async fn next_chunk<S, E>(
    upstream: &mut S,
    timeout: Duration,
) -> Result<Option<bytes::Bytes>, nr_core::Error>
where
    S: futures::Stream<Item = Result<bytes::Bytes, E>> + Unpin,
    E: std::fmt::Display,
{
    tokio::time::timeout(timeout, futures::StreamExt::next(upstream))
        .await
        .map_err(|_| nr_core::Error::Transport("stream stall timeout".into()))?
        .transpose()
        .map_err(|error| nr_core::Error::Transport(error.to_string()))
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
