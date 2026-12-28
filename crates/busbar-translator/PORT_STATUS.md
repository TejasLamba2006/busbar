# Translator port inventory (owned slice)

Continuation remains incomplete; this file records outstanding work, not a completion claim. Scope inventory: 43 in-scope Go production files, 92 test files, 647 `Test*` functions.

## Work done in this continuation

- Expanded Claude request conversion for system/header handling, cache marker preservation/capping, strict tool flags, stop choices, thinking budgets, images/documents, call/result conversion and missing-response repair.
- Added standalone Claude request sanitation, final user-turn repair, tool ID rewriting, signature validation, cache marker cap/tool-type defaults/identity filtering/structured-output bridge, explicit TTL/size-bounded thinking store.
- Ported shared helper modules for client format metadata, media content stripping, OpenCode fingerprint conceal/restore, HTTP-injected image prefetch, tool argument buffering/name storage, Gemini safety settings, DeepSeek/Claude MCP dedupe, schema cleanup, tool fitting and tool argument sanitation. Existing response/stream converters, DSML/JSON repair, store and cache-write semantics still have gaps.

## Not ported or still incomplete

No Go source or test file is fully ported. Outstanding production files include `cache_write.go` (partial reader only), `claude_blocks.go`, `claude_structured.go` (partial), `claude_trailing_turn.go` (partial), `client_format.go`, `content_strip.go`, `fingerprint.go`, `fingerprint_conceal.go`, `image_prefetch.go`, `image_prefetch_parallel.go`, `jailbreak_ctx.go`, `openai_filter.go` (partial), `openai_filter_messages.go` (partial), `request.go` (partial), `request_cache_control.go` (partial), `request_identity.go` (partial), `request_message.go` (partial), `request_sanitize.go` (partial), `request_system_turns.go`, `request_toolcalls.go`, `response_blocks.go`, `response_content.go`, `response_message.go` (partial), `response_stream.go` (partial), `response_usage.go`, `thought_signature_store.go`, `tool_arg_buffer.go`, `tool_dedupe.go` (partial), `tool_fit_converse.go`, `tool_fit_traverse.go` (partial), `tool_name_store.go`, `tool_schema.go` (partial), `toolcall_finish.go`, `types.go`, and `usage.go`.

`claude_signature.go` and `claude_thinking_store.go` have partial Rust implementations, not complete parity. Go `schema.go` is outstanding; existing shared schema cleaner is Gemini-specific. Go test corpus remains unported; no fixtures copied.

## Claude request-direction slice status

Rust Claude request, block, cache-control, middle-system-turn and trailing-turn helpers are implemented in `src/claude/`. In-scope production Go files with full parity still outstanding: request.go (typed number validation, full tool message conversion parity), request_cache_control.go (body normalization and marker anchoring parity), request_identity.go (byte-preserving and absent-type behaviors), request_message.go (all content-block/tool result mappings), request_sanitize.go (full native passthrough and tool call sanitation), request_system_turns.go (edge cases and provider-aware sanitizer), request_toolcalls.go (argumentless/inline edits), claude_blocks.go (cache-marking/error detector), claude_structured.go (full OpenAI response_format decoding), claude_trailing_turn.go (whitespace/tail identity), claude_signature.go (full normalized base64/protobuf envelopes), claude_thinking_store.go (signature scope, replay/recovery/SSE paths).

Fixtures under `tests/data/claude/` are Go test-case inventories only; remaining Go test functions are not behavior-ported unless asserted by Rust tests. No fixture corpus required in the named Go tests so far.

## Tests and verification

`cargo check -p busbar-translator` passes. `cargo test -p busbar-translator shared:: -- --nocapture` passes (45 shared tests). Full crate tests: 142 passed, 8 failed across sibling Claude/Gemini code; two failures in my shared tests were corrected, remaining out-of-scope failures are listed in the handoff. The 92 Go test files (647 test functions) are not fully ported.

