use std::{future::Future, time::Duration};

/// Bounds response establishment only; caller must begin body consumption after completion.
// Not an `async fn`: that would hold `future` twice, as its argument and inside the scope.
pub(crate) fn until_headers<F, T>(
    timeout: Duration,
    future: F,
) -> tokio::time::Timeout<F>
where
    F: Future<Output = T>,
{
    tokio::time::timeout(timeout, future)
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
