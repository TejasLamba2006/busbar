use std::{future::Future, time::Duration};

/// Bounds response establishment only; caller must begin body consumption after completion.
pub(crate) async fn until_headers<F, T>(
    timeout: Duration,
    future: F,
) -> Result<T, tokio::time::error::Elapsed>
where
    F: Future<Output = T>,
{
    tokio::time::timeout(timeout, future).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn times_out_before_headers() {
        let result = until_headers(Duration::from_millis(1), std::future::pending::<()>()).await;
        assert!(result.is_err());
    }
}
