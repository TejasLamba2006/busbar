# Combo parity checklist

Go reference: `/home/tejaslamba/Desktop/Source-Codes/Tools/9router-go-ref`.
Tests in Rust named by original Go test function in snake_case where ported.

| Go source group | Rust owner | State |
|---|---|---|
| `internal/combos/smart/*` | `src/combo/smart.rs`, `src/combo/smart_tests.rs` | Parser, `decode_rules`, glob/keyword/regex matching, validation, preview and the Go plan loop (manual-removal memory, cap, alternate spellings) ported; all 17 Go `smart_test.go` tests ported. HTTP/storage integration lives in busbar-api/busbar-db |
| `internal/quota/burn.go` | `src/quota.rs`, `src/quota_tests.rs` | Burn estimator with per-instance `min_sample_age`, process-wide `observe`/`rates_for`/`reset`; all 12 Go `burn_test.go` tests ported |
| `expiry_first.go`, `combo_window.go` | `src/quota.rs`, `src/combo/dispatch.rs` | Expiry scoring + DB-backed discovery; pace/smart windows read `providerNodes` limits minus node spend exactly like Go `comboWindowsFor`; `expiry_first_test`/`combo_window*_test` ported. Per-model quota feed fidelity incomplete |
| `combo_strategy.go`, `combo_sticky.go`, `combo_order_strategies.go` | `src/combo/strategy.rs`, `src/combo/strategy_tests.rs` | Go `advanceWeightedRotation`/initial-space rotation (`order_with_seats`), `resolve_combo_weights` (settings then combo row), cascade via pricing catalogue, LKGP head tracking, `combo_budget` (withheld combo degrades to first member); `combo_weighted`, `combo_order_strategies`, `combo_roundrobin_initial_space`, `combo_cascade`, `combo_budget` tests ported. Round-robin, sticky/weighted rotation, actual-success pin, LKGP, least-used, random, strict-random, TTL pruning and per-conversation identity present; `state_snapshot`/DB strategy persistence not implemented (Go rotation state is process-local) |
| `combo_fallback*.go`, `combo_capability.go`, `combo_availability.go` | `src/combo/dispatch.rs`, `src/combo/errors.rs`, `src/combo/fallback_combos.rs`, `src/combo/capability.rs` | Single-model attempts, status trigger classification, recursive combo fallback, capability helpers and budgets present; connection availability filters, cooldown classification/locks, committed-stream guards, custom prompt, quota reset headers and per-account attempt loop remain absent |
| `combo_cascade.go` | `src/combo/cascade.rs` | Stable blended input/output price ordering with unknowns last; no direct pricing parity test for upstream catalogue cases |
| `capacity_adapter*.go` | `src/combo/capacity.rs`, `src/combo/capability.rs`, `src/combo/capability_tests.rs` | Legacy/modern pool parsing, capability reorder, key allowlist helper and defaults present; settings defaults/adapter request path are not connected to service |
| `combo_intent.go` | `src/combo/intent.rs` | Vocabulary parsing, prompt payload and fail-open label narrowing helpers present; classifier invocation and service wiring absent |
| `combo_timeout.go` | `src/combo/strategy.rs`, `src/combo/dispatch.rs` | Per-member timeout now covers streams and pre-header stalls (benching the member), last member spared, grace bench, Go content detector (thinking/signature/redacted frames); parent cancellation does not bench. `combo_timeout_test.go` ported. Exact last-error/retry-after contracts absent |
| `combo_fusion*.go` | `src/combo/fusion.rs`, `src/combo/fusion_tests.rs` | Fan-out, quorum/grace/hard deadline, panel tool-history flattening, judge, JSON/SSE response handling present; cancellation of remaining futures, single-answer fallback dispatch and full Go helper-test parity are incomplete |
| `combo_hedge.go` | `src/combo/hedge.rs`, `src/combo/dispatch.rs` | Delayed streaming two-model race. Commits on first client-visible content (role-only preambles held, `sse_content::has_sse_content` = Go `HasSSEContent`); only the winner's response is ever returned and the loser future is dropped (upstream request cancelled), so the Go byte gate is structural and no loser byte can escape. A failing arm no longer ends the race while the other can still answer. All 9 `combo_hedge_test.go` scenarios ported; hedge timeout is a 504 |

| `combopresets/*` | `src/combo/presets.rs` | Derived Cursor/Claude presets with existing-name flags and name validation; all 5 Go tests ported (busbar-api `combos_presets.rs` still holds its own copy; migrate it to `busbar_chat::combo::presets::build`) |
| `detection/*` | `src/detection.rs` | Loop detector + tool-call extraction ported with all 8 Go tests; not yet wired into usage detail (`usage.go`/`usage_detail.go` loopWarning) |
| `usagetracker/*` | `busbar-policy/src/usagetracker.rs`, `src/tracker.rs`, `src/quota_parsers.rs` | requested/combo pairing, byAccount names, 20-row de-duplicated stream payload, error-provider TTL, history ring seeding, Codex/GLM/Zed/Groq quota parsers; all 18 Go tests in the three files ported. Breaker snapshot hook not ported |
| `combo_capability.go` detection | `src/combo/capability.rs` | `DetectRequiredCapabilities` ported (trailing user turn, Responses input, Gemini contents, attachments, mime inference) |

## Verification

- `cargo check -p busbar-chat` passed before the most recent parity-test additions.
- `cargo test -p busbar-chat combo:: -- --nocapture` last stopped before `busbar-chat` tests: concurrent compile error in `crates/busbar-executor/src/recovery.rs:1` (`[append tests only]`). Earlier targeted strategy, dispatch and conversation tests passed; smart tests exposed failures that were edited, but full rerun was blocked by this dependency error.
- Exact 1:1 Go test parity is not complete. No Go tests were run. Outstanding high-level work remains as listed above.

## Wave 6 (ChatComboRest) additions

| Go source | Rust owner | State |
|---|---|---|
| `fallback_protocol.go` body-shape helpers, `shouldSanitizeOpenAITools`, `sanitizeOutboundToolSchemas` | `src/lanes/body_shape.rs`, `src/attempt.rs` | Probes, Claude->Chat conversion for non-Claude seats and tool-schema strips ported and applied on the live dial (strip runs for non-Claude wires; Gemini OpenAI wire also runs `sanitize_openai_tools`). `busbar-translator` `normalize_tool_schemas` corrected to Go (chat shape keeps `uniqueItems`) |
| `key_context_limit.go`, `capacity_adapter_history.go`, `tool_pairing.go` | `src/context_limit.rs`, `src/combo/history.rs` | Per-key ceiling applied once in `handle_chat` (400 on an unfittable request). Capacity-adapter per-member history trim not wired (`strip_history_for_context` exists, no caller on the member path) |
| `tokenmaxxing.go` | `src/tokenmaxxing.rs` | Scoring, ordering, 60s cache, wired as the `tokenmaxxing` strategy |
| `wildcard.go` | `src/resolution.rs` | `provider/*` and `*` combo members as the last resolution step; allowlist candidates now include the resolved `provider/model` for every request |
| `connections_proxy.go` | `src/egress.rs`, `src/service.rs` | Pool / legacy proxy / strict refusal / relay decision per attempt; strict or unusable egress answers 502 `proxy_error`, never direct. Open: pool rotation cooldowns and per-turn refused-proxy walk (`nextProxyURL`), and executor-owned lanes that build their own URL do not honour a relay (needs an `busbar-executor` transport hook) |
| `resilience_admit.go` | `src/resilience_admit.rs`, `src/service.rs` | Breaker + account semaphore around every dial, 503 `provider temporarily unavailable` on refusal. `ChatState::new` resets the process-wide breaker registry |
| `codex_quota.go` cache | `src/codex_quota_block.rs` | In-memory block/clear/exhausted cache; `RefreshCodexQuota` (wham feed) not ported |
| combo custom prompt | `src/service.rs` | Combo `customPrompt` injected before members and replaces the global system prompt; `ModelTarget.combo_name` added (combo-keyed settings now resolve by the combo's name, not its first member) |
