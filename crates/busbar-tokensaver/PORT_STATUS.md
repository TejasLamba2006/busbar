# Token saver port status

## Ported

- 51 Go `internal/tokensaver/*_test.go` files counted; Rust includes parity behavior tests across RTK, compact, prompts, injection, REA and Caveman. Embedded filter JSON golden cases run via crate tests.
- `caveman.go`: prompt language/level, Auto-Clarity detection, filler and request-lead input compression, preserve keywords, and user text-block processing.
- RTK/filter logic, compaction, standard/custom/preset prompt operations, injection scan, REA settings and Gemini/Gemini CLI/Kiro/Claude/OpenAI protocol handling.
- Headroom pure logic: structure validation, tool safety guard, URL/install-list/dashboard helpers, JSON-RPC payload envelopes, phantom shrink analysis, and bounded prefix cache behind `HeadroomMemory`.

## Not ported

- `internal/headroom/client.go`, `client_builtin.go`, `client_tooloutput.go`: transport/projection/commit orchestration; external work stays behind `ExternalHeadroomEngine`, structure validation is ported.
- `internal/headroom/process.go`: host daemon/process/PID lifecycle remains behind `HeadroomProcessManager`.
- `internal/headroom/detect.go`: shell executable/Python discovery, installed-package probe and HTTP health probe; pure URL classification, pip JSON parsing, extras matching, constants and dashboard URL rewriting are ported.
- `internal/headroom/gateway_tools.go` and `gateway_tools_test.go`: DB-backed gateway handlers need `busbar-db::Repo`; ISO-8601 date normalization is ported.
- `internal/headroom/builtin.go`: integrated request/session replay and engine result orchestration.
- `internal/headroom/mcp.go`: HTTP route/body processing and dispatch; pure JSON-RPC envelope validation and text result shaping are ported.

## Verification

- `cargo test -p busbar-tokensaver --lib`: 49 passed.
- `cargo clippy -p busbar-tokensaver --lib --message-format=short -- -D warnings`: passed for `busbar-tokensaver`.
- Other workspace crate checks can fail independently from this slice due to concurrent edits; no workspace-wide check claimed.
