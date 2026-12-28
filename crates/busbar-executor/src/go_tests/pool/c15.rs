//! Batch of ported Go tests: `internal/proxy/sse_test.go` (StreamWriter), `stream_writer_test.go` and
//! the two `ssrf_proxy_allowlist_test.go` tests about the proxy allowlist bound and the proxy-name
//! resolution cache. Nothing is ported: Go's `StreamWriter`/`WriteChunk` are helpers no production
//! code calls, and this port dials a configured proxy without a dial-time allowlist or a resolution
//! cache (`pool.rs`), so there is no Rust counterpart to check.
