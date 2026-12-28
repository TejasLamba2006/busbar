//! How a committed stream ends when the upstream failed after the response head went out.

use futures::StreamExt;
use busbar_core::Error;
use busbar_executor::ByteStream;

/// Go's handlers cannot change a committed 200: an upstream failure that arrives after the
/// executor wrote its own error frame ends the body there. The error stays visible to every layer
/// that wraps the stream before this one (usage capture, failover bookkeeping); the client sees
/// the frame and a clean end instead of an aborted connection. Transport and stall errors still
/// abort the body.
pub(crate) fn end_on_upstream_error(stream: ByteStream) -> ByteStream {
    Box::pin(stream.take_while(|item| {
        futures::future::ready(!matches!(item, Err(Error::Upstream { .. })))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use futures::stream;

    #[tokio::test]
    async fn an_upstream_failure_after_the_error_frame_ends_the_body_cleanly() {
        let source: ByteStream = Box::pin(stream::iter(vec![
            Ok(Bytes::from_static(b"data: {\"error\":{}}\n\n")),
            Err(Error::Upstream {
                status: 502,
                body: "bad".into(),
            }),
            Ok(Bytes::from_static(b"never")),
        ]));
        let items: Vec<_> = end_on_upstream_error(source).collect().await;
        assert_eq!(items.len(), 1);
        assert!(items[0].is_ok());
    }

    #[tokio::test]
    async fn a_transport_failure_still_aborts_the_body() {
        let source: ByteStream = Box::pin(stream::iter(vec![
            Ok(Bytes::from_static(b"data: x\n\n")),
            Err(Error::Transport("reset".into())),
        ]));
        let items: Vec<_> = end_on_upstream_error(source).collect().await;
        assert!(items[1].is_err());
    }
}
