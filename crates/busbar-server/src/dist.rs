//! The embedded dashboard bundle as an HTTP file server (Go `web.Handler`).
//!
//! The assets are served pre-compressed: `web/scripts/precompress.ts` writes a `.br` and a `.gz`
//! sibling next to every compressible file at build time, and the best variant the client's
//! `Accept-Encoding` allows is served with the matching `Content-Encoding`. Anything that is not
//! a file and has no extension is a client-side route and answers with the entry document.

use std::borrow::Cow;

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

/// Looks one dist-relative file up (`assets/app.js`, `index.html`, `assets/app.js.br`).
pub(crate) type Lookup<'a> = &'a dyn Fn(&str) -> Option<Cow<'static, [u8]>>;

pub(crate) fn serve(lookup: Lookup, request_path: &str, headers: &HeaderMap) -> Response {
    let name = request_path.strip_prefix('/').unwrap_or(request_path);
    let name = if name.is_empty() { "index.html" } else { name };
    // The filesystem-backed debug embed would follow `..` out of the bundle.
    let lookup = |name: &str| {
        if name.split('/').any(|part| part == "..") {
            None
        } else {
            lookup(name)
        }
    };

    if let Some(data) = lookup(name) {
        let mut response = Response::new(Body::empty());
        apply_asset_headers(response.headers_mut(), name);
        return serve_file(response, &lookup, headers, name, data);
    }

    let base = name.rsplit('/').next().unwrap_or(name);
    // A path with an extension that is not in the bundle is a missing asset: the entry document
    // would hand the browser HTML for a script it asked to execute.
    if base.contains('.') && !name.ends_with(".html") {
        // Some provider artwork is SVG-only; the frontend requests `.png`.
        if let Some(stem) = name.strip_prefix("providers/").and_then(|rest| rest.strip_suffix(".png")) {
            let svg = format!("providers/{stem}.svg");
            if let Some(data) = lookup(&svg) {
                let mut response = Response::new(Body::empty());
                response
                    .headers_mut()
                    .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/svg+xml"));
                return serve_file(response, &lookup, headers, &svg, data);
            }
        }
        return StatusCode::NOT_FOUND.into_response();
    }

    let Some(index) = lookup("index.html") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut response = Response::new(Body::empty());
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    serve_file(response, &lookup, headers, "index.html", index)
}

/// The cache policy and content type of one asset. The entry document names the content-hashed
/// bundle, so it must not be cached; the hashed assets change name with their content.
fn apply_asset_headers(headers: &mut HeaderMap, name: &str) {
    let set = |headers: &mut HeaderMap, key, value: &'static str| {
        headers.insert(key, HeaderValue::from_static(value));
    };
    if name == "index.html" {
        set(headers, header::CACHE_CONTROL, "no-cache");
    } else if name.starts_with("assets/") {
        set(headers, header::CACHE_CONTROL, "public, max-age=31536000, immutable");
    } else if name == "sw.js" {
        set(headers, header::CACHE_CONTROL, "no-cache, no-store, must-revalidate");
        set(headers, header::CONTENT_TYPE, "application/javascript; charset=utf-8");
        headers.insert("service-worker-allowed", HeaderValue::from_static("/"));
    } else if name == "manifest.webmanifest" {
        set(headers, header::CONTENT_TYPE, "application/manifest+json");
    }
}

/// Serves `name` (whose bytes are `original`) in the best variant the client accepts. A variant
/// that does not exist falls back to the original.
fn serve_file(
    mut response: Response,
    lookup: &dyn Fn(&str) -> Option<Cow<'static, [u8]>>,
    headers: &HeaderMap,
    name: &str,
    original: Cow<'static, [u8]>,
) -> Response {
    // The body depends on Accept-Encoding even when no variant is served, so a shared cache must
    // key on it for every path, not only the compressed one.
    response
        .headers_mut()
        .insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    let accept = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if let Some((encoding, suffix)) = negotiate_encoding(accept)
        && let Some(variant) = lookup(&format!("{name}{suffix}"))
    {
        return serve_variant(response, headers, name, variant, Some(encoding));
    }
    serve_variant(response, headers, name, original, None)
}

/// Writes one file. A range is resolved against the bytes on the wire: for a compressed variant
/// that is a range of the compressed body, and `Content-Range` carries the variant's length.
fn serve_variant(
    mut response: Response,
    headers: &HeaderMap,
    content_name: &str,
    data: Cow<'static, [u8]>,
    encoding: Option<&'static str>,
) -> Response {
    let out = response.headers_mut();
    if let Some(encoding) = encoding {
        out.insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
    }
    if !out.contains_key(header::CONTENT_TYPE)
        && let Ok(value) = HeaderValue::from_str(&content_type_for(content_name))
    {
        out.insert(header::CONTENT_TYPE, value);
    }
    let size = data.len();
    let (status, body) = match headers.get(header::RANGE).map(|value| value.to_str().map(parse_range(size))) {
        None | Some(Ok(Range::Ignore)) => (StatusCode::OK, data),
        Some(Ok(Range::Bytes(start, end))) => {
            out.insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes {start}-{end}/{size}")).expect("ascii"),
            );
            let slice = match data {
                Cow::Borrowed(bytes) => Cow::Borrowed(&bytes[start..=end]),
                Cow::Owned(bytes) => Cow::Owned(bytes[start..=end].to_vec()),
            };
            (StatusCode::PARTIAL_CONTENT, slice)
        }
        Some(Ok(Range::Unsatisfiable) | Err(_)) => {
            out.remove(header::CONTENT_ENCODING);
            out.insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{size}")).expect("ascii"),
            );
            *response.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
            return response;
        }
    };
    out.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
    *response.body_mut() = Body::from(body.into_owned());
    *response.status_mut() = status;
    response
}

enum Range {
    /// No usable single range: the whole file answers.
    Ignore,
    Bytes(usize, usize),
    Unsatisfiable,
}

/// A single `bytes=a-b`, `a-` or `-n` range. Several ranges are ignored (the whole file answers,
/// which RFC 9110 allows); Go would send a multipart body. shortcut: multipart/byteranges, when a
/// client of the dashboard bundle asks for it.
fn parse_range(size: usize) -> impl Fn(&str) -> Range {
    move |value| {
        let Some(spec) = value.strip_prefix("bytes=") else {
            return Range::Unsatisfiable;
        };
        if spec.contains(',') {
            return Range::Ignore;
        }
        let Some((first, last)) = spec.trim().split_once('-') else {
            return Range::Unsatisfiable;
        };
        let (first, last) = (first.trim(), last.trim());
        let bounds = if first.is_empty() {
            // The final `n` bytes.
            match last.parse::<usize>() {
                Ok(0) | Err(_) => return Range::Unsatisfiable,
                Ok(n) => (size.saturating_sub(n), size.saturating_sub(1)),
            }
        } else {
            let Ok(start) = first.parse::<usize>() else {
                return Range::Unsatisfiable;
            };
            let end = if last.is_empty() {
                usize::MAX
            } else {
                match last.parse::<usize>() {
                    Ok(end) if end >= start => end,
                    _ => return Range::Unsatisfiable,
                }
            };
            (start, end.min(size.saturating_sub(1)))
        };
        if size == 0 || bounds.0 >= size {
            Range::Unsatisfiable
        } else {
            Range::Bytes(bounds.0, bounds.1)
        }
    }
}

/// The types the dashboard ships are pinned, so the same binary serves the same `Content-Type`
/// on every host; anything else falls back to the extension lookup.
fn content_type_for(name: &str) -> Cow<'static, str> {
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    Cow::Borrowed(match ext {
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "json" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/vnd.microsoft.icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "txt" => "text/plain; charset=utf-8",
        _ => {
            return Cow::Owned(
                mime_guess::from_path(name).first_or_octet_stream().to_string(),
            );
        }
    })
}

/// The `(Content-Encoding, file suffix)` of the variant to serve. Only an explicit `br` or `gzip`
/// counts (a wildcard does not); `q=0` refuses one; on equal quality brotli wins over gzip, which
/// matters because Chrome sends `gzip, deflate, br` without quality values.
fn negotiate_encoding(header: &str) -> Option<(&'static str, &'static str)> {
    let mut best: Option<(f64, usize, &'static str, &'static str)> = None;
    for part in header.split(',') {
        let mut fields = part.trim().split(';');
        let name = fields.next().unwrap_or_default().trim().to_ascii_lowercase();
        let (rank, encoding, suffix) = match name.as_str() {
            "br" => (0, "br", ".br"),
            "gzip" => (1, "gzip", ".gz"),
            _ => continue,
        };
        let mut quality = 1.0;
        for field in fields {
            let field = field.trim();
            if field.len() >= 2
                && field[..2].eq_ignore_ascii_case("q=")
                && let Ok(parsed) = field[2..].trim().parse::<f64>()
            {
                quality = parsed;
            }
        }
        if quality <= 0.0 {
            continue;
        }
        if best.is_none_or(|(q, r, ..)| quality > q || (quality == q && rank < r)) {
            best = Some((quality, rank, encoding, suffix));
        }
    }
    best.map(|(_, _, encoding, suffix)| (encoding, suffix))
}

#[cfg(test)]
mod tests {
    use std::{fs, io::Read, path::PathBuf};

    use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};

    use crate::pages::static_asset;

    fn dist() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/dist")
    }

    /// The dist-relative path of the built JavaScript bundle.
    fn asset_path() -> String {
        let mut names: Vec<String> = fs::read_dir(dist().join("assets"))
            .expect("web/dist/assets unavailable")
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.ends_with(".js"))
            .collect();
        names.sort();
        format!("assets/{}", names.first().expect("no .js asset in web/dist/assets"))
    }

    struct Reply {
        status: StatusCode,
        headers: HeaderMap,
        body: Vec<u8>,
    }

    impl Reply {
        fn header(&self, name: &str) -> &str {
            self.headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or("")
        }
    }

    async fn get(path: &str, request_headers: &[(&'static str, &str)]) -> Reply {
        let mut headers = HeaderMap::new();
        for (name, value) in request_headers {
            if !value.is_empty() {
                headers.insert(*name, HeaderValue::from_str(value).unwrap());
            }
        }
        let response = static_asset(path.parse::<Uri>().unwrap(), headers).await;
        let (parts, body) = response.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap().to_vec();
        Reply { status: parts.status, headers: parts.headers, body }
    }

    fn encoding_of(header: &str, path: &str) -> String {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(get(path, &[("accept-encoding", header)])).header("content-encoding").to_owned()
    }

    // go: web/embed_test.go::TestHandler_PWAAssets
    #[tokio::test]
    async fn serves_the_pwa_assets_with_their_content_types() {
        for (path, key, part) in [
            ("/manifest.webmanifest", "content-type", "application/manifest+json"),
            ("/manifest.json", "content-type", "application/json"),
            ("/sw.js", "content-type", "javascript"),
            ("/sw.js", "service-worker-allowed", "/"),
            ("/icons/icon-192.png", "content-type", "image/png"),
            ("/icons/icon-512.png", "content-type", "image/png"),
            ("/providers/kenari.png", "content-type", "image/png"),
            ("/providers/runcrate.png", "content-type", "image/png"),
            ("/providers/atmorouter.png", "content-type", "image/svg+xml"),
            ("/providers/codewhale.png", "content-type", "image/svg+xml"),
            ("/providers/hcnsec.png", "content-type", "image/svg+xml"),
            ("/providers/keenable.png", "content-type", "image/svg+xml"),
            ("/providers/smelt.png", "content-type", "image/svg+xml"),
            ("/combos", "content-type", "text/html"),
        ] {
            let reply = get(path, &[]).await;
            assert_eq!(reply.status, StatusCode::OK, "{path}");
            assert!(reply.header(key).contains(part), "{path}: {key} = {:?}, want {part:?}", reply.header(key));
        }
        assert_eq!(get("/sw.js", &[]).await.header("cache-control"), "no-cache, no-store, must-revalidate");
    }

    // go: web/embed_test.go::TestHandlerCacheHeaders
    #[tokio::test]
    async fn the_entry_document_is_never_cached_and_hashed_assets_are_immutable() {
        for path in ["/", "/dashboard/usage"] {
            assert_eq!(get(path, &[]).await.header("cache-control"), "no-cache", "{path}");
        }
        let reply = get(&format!("/{}", asset_path()), &[]).await;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(reply.header("cache-control").contains("immutable"), "{:?}", reply.header("cache-control"));
    }

    // go: web/embed_compression_test.go::TestHandlerServesCompressedAssets
    #[tokio::test]
    async fn serves_the_best_variant_and_decodes_to_the_original() {
        let js = asset_path();
        let original = fs::read(dist().join(&js)).unwrap();
        let url = format!("/{js}");

        let reply = get(&url, &[("accept-encoding", "gzip, deflate, br")]).await;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.header("content-encoding"), "br", "brotli is preferred on a tie");
        assert!(reply.header("vary").contains("Accept-Encoding"));
        assert!(!reply.header("content-length").is_empty(), "the compressed body has a known size");
        assert!(reply.body.len() < original.len(), "no compression happened");

        let reply = get(&url, &[("accept-encoding", "gzip")]).await;
        assert_eq!(reply.header("content-encoding"), "gzip");
        let mut plain = Vec::new();
        flate2::read::GzDecoder::new(reply.body.as_slice()).read_to_end(&mut plain).expect("body is gzip-decodable");
        assert_eq!(plain, original, "decoded body differs from the original");

        let reply = get(&url, &[("accept-encoding", "identity")]).await;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.header("content-encoding"), "");
        assert!(!reply.body.is_empty());
        assert!(!(reply.body.len() > 2 && reply.body[..2] == [0x1f, 0x8b]), "gzip served without Content-Encoding");
        assert_eq!(reply.body, original);
    }

    // go: web/embed_compression_test.go::TestHandlerPrefersBrotliOnATie
    #[test]
    fn prefers_brotli_on_a_tie() {
        let url = format!("/{}", asset_path());
        for header in ["gzip, deflate, br", "br, gzip", "gzip;q=1.0, br;q=1.0"] {
            assert_eq!(encoding_of(header, &url), "br", "Accept-Encoding {header:?}");
        }
    }

    // go: web/embed_compression_test.go::TestHandlerHonoursExplicitQuality
    #[test]
    fn honours_explicit_quality() {
        let url = format!("/{}", asset_path());
        for (header, want) in [
            ("gzip", "gzip"),
            ("br", "br"),
            ("br;q=1.0, gzip;q=0.5", "br"),
            ("gzip;q=1.0, br;q=0.5", "gzip"),
            ("gzip;q=0, br", "br"),
        ] {
            assert_eq!(encoding_of(header, &url), want, "Accept-Encoding {header:?}");
        }
    }

    // go: web/embed_compression_test.go::TestHandlerServesEntryDocumentCompressed
    #[tokio::test]
    async fn serves_the_entry_document_compressed() {
        let reply = get("/", &[("accept-encoding", "gzip, deflate, br")]).await;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.header("content-encoding"), "br");
        assert!(reply.header("content-type").starts_with("text/html"), "{:?}", reply.header("content-type"));
    }

    // go: web/embed_compression_test.go::TestHandlerCompressesSPAFallback
    #[tokio::test]
    async fn compresses_the_spa_fallback() {
        let reply = get("/dashboard/usage", &[("accept-encoding", "gzip, deflate, br")]).await;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.header("content-encoding"), "br");
        assert_eq!(reply.header("cache-control"), "no-cache");
        assert!(reply.header("content-type").starts_with("text/html"), "{:?}", reply.header("content-type"));
    }

    // go: web/embed_compression_test.go::TestHandlerMissingAssetIsNotFound
    #[tokio::test]
    async fn a_missing_asset_is_not_found() {
        assert_eq!(get("/assets/does-not-exist.js", &[]).await.status, StatusCode::NOT_FOUND);
    }

    // go: web/embed_compression_test.go::TestCompressedVariantsExistForTheBundle
    #[test]
    fn compressed_variants_exist_for_the_bundle() {
        let js = asset_path();
        for ext in [".br", ".gz"] {
            let variant = dist().join(format!("{js}{ext}"));
            let size = fs::metadata(&variant)
                .unwrap_or_else(|_| panic!("{} is missing: the bundle would be served uncompressed (build with `bun run build`)", variant.display()))
                .len();
            assert!(size > 0, "{} is empty", variant.display());
        }
    }

    // go: web/embed_compression_test.go::TestVaryIsSetOnEveryNegotiatedResponse
    #[tokio::test]
    async fn vary_is_set_on_every_negotiated_response() {
        let url = format!("/{}", asset_path());
        for accept in ["", "identity", "gzip", "br", "gzip, deflate, br"] {
            let reply = get(&url, &[("accept-encoding", accept)]).await;
            assert_eq!(reply.status, StatusCode::OK, "{accept:?}");
            assert!(reply.header("vary").contains("Accept-Encoding"), "{accept:?}: Vary = {:?}", reply.header("vary"));
        }
    }

    // go: web/embed_compression_test.go::TestHandlerAnswersRangeRequests
    #[tokio::test]
    async fn answers_range_requests_against_the_bytes_on_the_wire() {
        let url = format!("/{}", asset_path());

        let reply = get(&url, &[("range", "bytes=0-99")]).await;
        assert_eq!(reply.status, StatusCode::PARTIAL_CONTENT);
        assert!(!reply.header("content-range").is_empty(), "Content-Range is missing");
        assert_eq!(reply.body.len(), 100);
        assert_eq!(reply.header("content-length"), "100");

        let reply = get(&url, &[("range", "bytes=999999999-")]).await;
        assert_eq!(reply.status, StatusCode::RANGE_NOT_SATISFIABLE);

        let reply = get(&url, &[("accept-encoding", "br"), ("range", "bytes=0-99")]).await;
        assert_eq!(reply.status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(reply.header("content-encoding"), "br");
        assert_eq!(reply.body.len(), 100);
        let variant = fs::metadata(dist().join(format!("{}.br", asset_path()))).unwrap().len();
        assert!(
            reply.header("content-range").ends_with(&format!("/{variant}")),
            "Content-Range {:?} must carry the variant's length {variant}",
            reply.header("content-range")
        );
    }
}
