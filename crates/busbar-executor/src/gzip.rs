use bytes::Bytes;
use flate2::read::GzDecoder;
use futures::{Stream, StreamExt};
use std::io::{Read, Write};

/// Go `UnwrapIdentityGzip`'s gate: the request pinned `identity` and the upstream answered gzip anyway.
pub(crate) fn answers_gzip_despite_identity(
    request_headers: &http::HeaderMap,
    response_headers: &http::HeaderMap,
) -> bool {
    request_headers
        .get(http::header::ACCEPT_ENCODING)
        .is_some_and(|value| value == "identity")
        && response_headers
            .get(http::header::CONTENT_ENCODING)
            .is_some_and(|value| value == "gzip")
}

/// Streaming form of [`unwrap_identity_gzip`]: an event stream must reach the client frame by frame,
/// so each chunk is inflated as it arrives. The caller drops `Content-Encoding` from the headers.
pub(crate) fn gunzip_stream(
    mut upstream: impl Stream<Item = Result<Bytes, String>> + Send + Unpin + 'static,
) -> impl Stream<Item = Result<Bytes, String>> + Send + 'static {
    async_stream::try_stream! {
        let mut decoder = flate2::write::GzDecoder::new(Vec::new());
        while let Some(chunk) = upstream.next().await {
            decoder.write_all(&chunk?).map_err(|error| format!("gzip response: {error}"))?;
            let inflated = std::mem::take(decoder.get_mut());
            if !inflated.is_empty() {
                yield Bytes::from(inflated);
            }
        }
        decoder.try_finish().map_err(|error| format!("gzip response: {error}"))?;
        let tail = std::mem::take(decoder.get_mut());
        if !tail.is_empty() {
            yield Bytes::from(tail);
        }
    }
}

pub(crate) fn unwrap_identity_gzip(
    request_headers: &http::HeaderMap,
    response_headers: &mut http::HeaderMap,
    body: Bytes,
) -> Bytes {
    if !answers_gzip_despite_identity(request_headers, response_headers) {
        return body;
    }
    let mut decoder = GzDecoder::new(body.as_ref());
    let mut decoded = Vec::new();
    if decoder.read_to_end(&mut decoded).is_err() {
        return body;
    }
    response_headers.remove(http::header::CONTENT_ENCODING);
    response_headers.remove(http::header::CONTENT_LENGTH);
    Bytes::from(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;

    #[test]
    fn decompresses_only_identity_requests_and_preserves_bad_gzip() {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(b"hello").unwrap();
        let compressed = Bytes::from(encoder.finish().unwrap());
        let mut request = http::HeaderMap::new();
        request.insert(http::header::ACCEPT_ENCODING, "identity".parse().unwrap());
        let mut response = http::HeaderMap::new();
        response.insert(http::header::CONTENT_ENCODING, "gzip".parse().unwrap());
        assert_eq!(
            unwrap_identity_gzip(&request, &mut response, compressed.clone()),
            "hello"
        );
        assert!(!response.contains_key(http::header::CONTENT_ENCODING));
        response.insert(http::header::CONTENT_ENCODING, "gzip".parse().unwrap());
        assert_eq!(
            unwrap_identity_gzip(&request, &mut response, Bytes::from_static(b"bad")),
            "bad"
        );
        assert!(response.contains_key(http::header::CONTENT_ENCODING));
    }
}
