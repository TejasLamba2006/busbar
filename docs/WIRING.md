# Executor wiring: Go to Rust

Source of truth: `9router-go-ref/internal/proxy/executor/init.go` (`RegisterAll`) and `internal/handlers/chat/custom_json.go` (`executorFor`). Rust selection: `crates/busbar-executor/src/registry.rs::executor_for`, called from `busbar-chat/src/attempt.rs` (`ExecutorAttempt::attempt`) on every chat request.

`registry::tests::every_registry_provider_has_an_executor` fails when any provider id in the Rust provider registry would resolve to the `Unported` (501) stub, so a `yes` below cannot silently regress.

## Provider ids

| provider id | Go executor | Rust executor | wired |
|---|---|---|---|
| `openai` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `anthropic` | `ForwardOpenAI` | `OpenAiExecutor (format None special case)` | yes: `executor_for` returns it for this id |
| `tokenharbor` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `dahl` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `bai` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `atria` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `agnes` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `deepseek` | `ForwardOpenAI` | `DeepseekExecutor` | yes: `executor_for` returns it for this id |
| `sumopod` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `totu-ai` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `nodecode` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `atlara` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `orcarouter` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `helbi` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `deeprelay` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `groq` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `nvidia` | `ForwardNvidia` | `NvidiaExecutor` | yes: `executor_for` returns it for this id |
| `openrouter` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `cerebras` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `together` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `fireworks` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `opencode` | `ForwardOpencode` | `OpenCodeExecutor` | yes: `executor_for` returns it for this id |
| `gemini` | `ForwardOpenAI` | `GeminiExecutor (registry kind Gemini)` | yes: `executor_for` returns it for this id |
| `github` | `ForwardGithub` | `GitHubExecutor` | yes: `executor_for` returns it for this id |
| `mistral` | `ForwardMistral` | `MistralExecutor` | yes: `executor_for` returns it for this id |
| `perplexity` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `xai` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `cohere` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `ollama` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `siliconflow` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `cloudflare-ai` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `blackbox` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `featherless` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `hyperbolic` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `kilocode` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `nanobanana` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `opencode-go` | `ForwardOpencodeGo` | `OpenCodeExecutor` | yes: `executor_for` returns it for this id |
| `opencode-zen` | `ForwardOpencodeZen` | `OpenCodeExecutor` | yes: `executor_for` returns it for this id |
| `vercel-ai-gateway` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `volcengine-ark` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `xiaomi-mimo` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `xiaomi-tokenplan` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `chutes` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `cline` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `alicode` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `alicode-intl` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `byteplus` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `codebuddy-cn` | `ForwardCodebuddyCNWithTelemetry` | `CodeBuddyExecutor` | yes: `executor_for` returns it for this id |
| `codebuddy-intl` | `ForwardCodebuddyCN` | `CodeBuddyExecutor` | yes: `executor_for` returns it for this id |
| `workbuddy` | `ForwardWorkBuddy` | `WorkBuddyExecutor` | yes: `executor_for` returns it for this id |
| `gitlab` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `glm-cn` | `ForwardZai` | `GlmCnExecutor` | yes: `executor_for` returns it for this id |
| `glm` | `ForwardZai` | `ZaiExecutor` | yes: `executor_for` returns it for this id |
| `zcode` | `ForwardZcode` | `ZcodeExecutor` | yes: `executor_for` returns it for this id |
| `nebius` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `minimax` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `kimi` | `ForwardKimi` | `KimiExecutor` | yes: `executor_for` returns it for this id |
| `clinepass` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `ollama-local` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `minimax-cn` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `muse` | `ForwardMuse` | `MuseExecutor` | yes: `executor_for` returns it for this id |
| `kimi-coding` | `ForwardKimi` | `KimiExecutor` | yes: `executor_for` returns it for this id |
| `claude` | `ForwardOpenAI` | `ClaudeExecutor/OpenAiExecutor by registry format` | yes: `executor_for` returns it for this id |
| `perplexity-agent` | `ForwardCodex` | `PerplexityAgentExecutor` | yes: `executor_for` returns it for this id |
| `codex` | `ForwardCodex` | `CodexExecutor` | yes: `executor_for` returns it for this id |
| `chatgpt` | `ForwardChatGptPlan` | `ChatGptExecutor` | yes: `executor_for` returns it for this id |
| `grok-cli` | `ForwardGrokCLI` | `GrokCliExecutor` | yes: `executor_for` returns it for this id |
| `iflow` | `ForwardIflow` | `IFlowExecutor` | yes: `executor_for` returns it for this id |
| `kimchi` | `ForwardKimchi` | `KimchiExecutor` | yes: `executor_for` returns it for this id |
| `kiro` | `ForwardKiro` | `KiroExecutor` | yes: `executor_for` returns it for this id |
| `deepseek-web` | `ForwardDeepSeekWeb` | `DeepseekWebExecutor` | yes: `executor_for` returns it for this id |
| `gemini-web` | `ForwardGeminiWeb` | `GeminiWebExecutor` | yes: `executor_for` returns it for this id |
| `grok-web` | `ForwardGrokWeb` | `GrokWebExecutor` | yes: `executor_for` returns it for this id |
| `bedrock` | `ForwardBedrock` | `BedrockExecutor` | yes: `executor_for` returns it for this id |
| `bedrock-xai` | `ForwardBedrock` | `BedrockExecutor` | yes: `executor_for` returns it for this id |
| `azure` | `ForwardAzure` | `AzureExecutor` | yes: `executor_for` returns it for this id |
| `commandcode` | `ForwardCommandcode` | `CommandCodeExecutor` | yes: `executor_for` returns it for this id |
| `commandcode-go` | `ForwardCommandCodeGo` | `CommandCodeExecutor` | yes: `executor_for` returns it for this id |
| `commandcode-goat` | `ForwardCommandcodeGoat` | `CommandCodeExecutor` | yes: `executor_for` returns it for this id |
| `qoder` | `ForwardQoder` | `QoderExecutor` | yes: `executor_for` returns it for this id |
| `qoder-cn` | `ForwardQoder` | `QoderExecutor` | yes: `executor_for` returns it for this id |
| `qoder-team` | `ForwardQoder` | `QoderExecutor` | yes: `executor_for` returns it for this id |
| `alims-intl` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `api-airforce` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `baidu` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `bazaarlink` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `bluesminds` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `devin-cli` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `agy-acp` | `ForwardAGYACP` | `AgyAcpExecutor` | yes: `executor_for` returns it for this id |
| `opencode-acp` | `ForwardOpenCodeACP` | `OpenCodeAcpExecutor` | yes: `executor_for` returns it for this id |
| `autoclaw` | `ForwardAutoclaw` | `AutoclawExecutor` | yes: `executor_for` returns it for this id |
| `vertex` | `ForwardVertex` | `VertexExecutor` | yes: `executor_for` returns it for this id |
| `vertex-partner` | `ForwardVertex` | `VertexExecutor` | yes: `executor_for` returns it for this id |
| `perplexity-web` | `ForwardPerplexityWeb` | `PerplexityWebExecutor` | yes: `executor_for` returns it for this id |
| `freebuff` | `ForwardFreebuff` | `FreebuffExecutor` | yes: `executor_for` returns it for this id |
| `free-pi` | `ForwardFreePi` | `FreePiExecutor` | yes: `executor_for` returns it for this id |
| `kilo-gateway` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `llm7` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `morph` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `poolside` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `sambanova` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `tencent` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `tokenrouter` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `trae` | `ForwardTrae` | `TraeExecutor` | yes: `executor_for` returns it for this id |
| `windsurf` | `ForwardWindsurf` | `WindsurfExecutor` | yes: `executor_for` returns it for this id |
| `cursor` | `ForwardCursor` | `CursorExecutor` | yes: `executor_for` returns it for this id |
| `zed` | `ForwardZed` | `ZedExecutor` | yes: `executor_for` returns it for this id |
| `minimax-code` | `ForwardMinimaxCode` | `MinimaxCodeExecutor` | yes: `executor_for` returns it for this id |
| `minimax-code-global` | `ForwardMinimaxCode` | `MinimaxCodeExecutor` | yes: `executor_for` returns it for this id |
| `daoxe` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `nan` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `opendesign` | `ForwardOpenDesign` | `OpenDesignExecutor` | yes: `executor_for` returns it for this id |
| `google-ai-plan` | `ForwardGoogleAiPlan` | `GoogleAiPlanExecutor` | yes: `executor_for` returns it for this id |
| `openadapter` | `ForwardOpenAI` | `OpenAiExecutor` | yes: `executor_for` returns it for this id |
| `antigravity` | `(none: generic forwarder, Gemini wire by registry format)` | `GeminiExecutor + `lanes::antigravity*` (project lookup, long-decode hops)` | yes |
| `gemini-cli` | `(none: generic forwarder)` | `GeminiExecutor` | yes |
| `openai-compatible-*, custom-embedding-*` | `(none: `resolveExecutor` falls to `ForwardCompatibleResponses` when apiType is responses, else generic OpenAI)` | `OpenAiExecutor (format switched to Responses by `attempt.rs` for responses apiType)` | yes |
| `anthropic-compatible-*` | `(none: generic Claude forwarder)` | `ClaudeExecutor` | yes |

## Request-path features

| feature (Go) | Rust entry point | wired |
|---|---|---|
| Executor choice per connection (`executorFor`, `isCustomJSONConn`) | `busbar-chat/src/attempt.rs` (`ExecutorAttempt::attempt`): custom JSON nodes go to `CustomJsonExecutor`, everything else to `executor_for(provider)` | yes |
| Custom JSON: one attempt is final, no account rotation | `busbar-chat/src/fallback.rs` walk returns the first failure for a custom JSON connection; `combo/dispatch.rs::custom_json_final` ends a combo turn at a failing custom JSON member (a provider-scope limit refusal only skips the member) and `is_custom_json_member` keeps it out of the hedge | yes (`tests/chat6_codex_combo.rs`) |
| Semantic cache + exact prompt cache (`chat.go` lookup before model resolution, store on the way out) | `busbar-chat/src/lanes/response_cache.rs`, called from `service.rs::handle_chat`; caches live on `ChatState` (`state.rs`) so the dashboard sees the same entries. Key includes session id, `X-9Router-Cache-Namespace` and the provider-preference steer (`ProviderPreferences::canonical`). Settings switches `semanticCacheEnabled` / `promptCacheEnabled` are re-read on every request. Only non-streaming `/chat/completions` is cached, as in Go | yes (`tests/chat4_response_cache.rs`) |
| Session id (`ExtractSessionID`, `claudeSessionIDFromBody`) | `service.rs::request_session_id` into `ChatRequest.session_id`, then `ExecutorAttempt.session_id` (Claude cloak, Gemini signature scope, cache key) | yes |
| API key id on the upstream request (signature scope) | `ChatRequest.api_key_id` into `ExecutorAttempt.api_key_id` into `ExecRequest.api_key_id` | yes |
| Thought-signature store, memory tier (`translator/thought_signature_store.go`) | `busbar-executor/src/gemini_stores.rs` (now the two-tier `busbar_translator::shared::signature_store::SignatureStore`), used by the Gemini request and response translators in `executors.rs` and `gemini_lane.rs` | yes |
| Thought-signature store, SQLite tier (`SetThoughtSignaturePersistence`, G26) | `busbar_chat::service::attach_signature_persistence(repo)`, called once by `busbar-server/src/state.rs::AppState::open_with_console_log` after the repo opens | yes (the executor hook is `busbar_executor::set_thought_signature_persistence`) |
| Codex quota block (`IsCodexConnectionExhausted`, `NoteCodexQuotaError`, `RefreshCodexQuota`, `ClearCodexQuotaBlock`, `probeCodexQuotaUnblocks`) | selection skips parked accounts (`connections.rs::quota_cache_blocked`, `filter_codex_quota_exhausted`, also in `fallback.rs`); `service.rs::dial_connection_inner` notes a `usage_limit_reached` 429, refreshes live quota otherwise (30s floor), and clears the block on success; when every candidate is parked, `fallback.rs::walk_accounts` calls `connections.rs::probe_codex_quota_unblocks` (wham/usage per account, endpoints on `ChatState.codex_quota_endpoints`) and re-filters | yes (`tests/chat6_codex_combo.rs`) |
| Antigravity quota cache (`IsAntigravityModelBlocked`, `BlockAntigravityModelUntil`, `NoteAntigravityModelNotFound`, `HandleAntigravityQuotaError`, `RefreshAntigravityQuota`, weekly summary) | `lanes/antigravity.rs` (cache, roster, 404 park, strike breaker, `fetchAvailableModels` + `retrieveUserQuotaSummary`); `connections.rs::quota_cache_blocked` reads it per model; `service.rs::antigravity_quota_feedback` writes it from a 404/409/429 answer (reset duration in the body, live quota refresh) | yes (`tests/chat6_antigravity_quota.rs`). Not ported because Go never calls them: `ClearAntigravityStrikes`. Not wired: `lanes/antigravity.rs::{admit, record_outcome, is_local_queue_refusal}` (Go `admitAntigravity`, `recordAntigravityOutcome`): the per-connection serial slot and breaker are not in the dial path, and an `UpstreamFailure.local` verdict cannot travel through `busbar_core::Error::Upstream` yet |
| OAuth refresh (`refreshOAuthLocked`, `forceRefreshLocked`, `parkRejectedOAuthAccount`, `clearOAuthAccountPark`, `connectionParkedForReauth`) | one entry point, `busbar_chat::service::refresh_oauth_connection(state, id, RefreshMode)`: per-connection lock, row re-read, bounded wait (20s) when another process holds the DB lease, then the exchange; a dead grant (401, or 400 with an OAuth `error` of `invalid_grant`, `invalid_request`, `refresh_token_reused`, `unrecoverable_refresh_error`) parks the account (`oauthLockedUntil`, `reauth_required`); success clears the park in the same write; a parked account is never force-refreshed. Chat (`dial_connection_inner`), media (`busbar-api/src/media/forward_conn.rs::refreshed_data`), the connection test (`providers/probe.rs`), the usage read (`usage/credentials.rs`) and ACP (`lanes/acp.rs`) all call it. `refresh_failure_message` is what may reach a client (upstream status only) | yes (`tests/chat6_oauth_park.rs`, `busbar-api/src/media/forward_conn.rs::simultaneous_refreshes_exchange_the_token_once`) |
| Antigravity project lookup (`FetchAntigravityProjectID`) | `service.rs::dial_connection_inner` before the first dial, result stored on the connection | yes |
| Provider limits (`admit`) and provider preferences (`provider` steer) | `service.rs::dial_connection_inner` (`provider_limits::admit`), `handle_chat` (`ProviderPreferences`) | yes |
| Pricing and cost | `usage_log.rs` (usage rows), `service.rs` combo model prices, `combo/cascade.rs`, `provider_prefs.rs` (sort by price), `model_list.rs` (OpenRouter pricing) | yes |
| Flaky 200 (zero content) is the answer's fault, not the account's | `service.rs::ComboAttempt::attempt` no longer locks every account of the member on a flaky 502; `fallback.rs` already parks nothing | yes |
| JSON completion answered to a `stream: true` request | `executors.rs` replays an OpenAI JSON completion as SSE (no tool calls) instead of failing the turn | yes (Rust-side robustness; Go relies on the upstream honouring `stream`) |

## Known unwired or partial

- Tag budgets, model budgets, per-session caps and in-flight budget reservation (`enforceTagBudget`, `enforceModelBudget`, `enforceSessionCaps`, `budget_reservation.go`): wired in `busbar-chat/src/budget_gate.rs` and called from `handle_chat`; tags are booked in `usageHistory.tags`, a streamed turn's hold is released when its body ends. Per-key budgets are still enforced by the `busbar-auth` rate-limit layer.
- `combo/dispatch.rs` applies Go's post-strategy capability reorder (`reorderComboByCapabilities`) with a two-tier approximation (satisfies / does not); Go ranks three tiers (hard and soft capabilities). A custom node seat keeps its place.
- Smart-select combos: `combo/smart.rs::{decode_rules, encode_rules}` are the port of Go `smart.DecodeRules/EncodeRules`, which the dashboard combo writes (`combos_smart.go`, `db/combos_rules.go`) call. No Rust caller exists because `crates/busbar-api` has no `matchRules` handling at all: that is a missing dashboard feature, not a dead helper.

## Unused public items (static search, no non-test caller)

Traced to Go:

- Done. `pool.rs::validate_target`: deleted. `HttpPool::client` validates every target (private, loopback, metadata, IPv6 literal, scheme) before any connection, so the wrapper was a second copy; `validate_target_with_private_access` stays under `#[cfg(test)]` for the unit tests. `tests/chat6_ssrf.rs` sends requests through `/chat/completions` with `ALLOW_PRIVATE_NETWORKING=false` to a loopback mock, `169.254.169.254` and `[::1]` (registry provider and custom node) and shows none is dialled unless the connection opts in. This also fixed bracketed IPv6 literals, which the guard used to resolve as a hostname.
- Done. `combo/dispatch.rs::expiry_first_order`, `combo/routing.rs::order_expiry_first`, `combo/capability.rs::capacity_adapter_for_request`: deleted (the strategy path calls `quota::order_by_expiry_scores` and `capacity_adapter_for_settings_with`). `ComboRequest.quota_windows` (never filled) is gone.
- Done. `combo/capability.rs::reorder_for_request`: wired after the strategy in `combo/dispatch.rs` (Go `combo_fallback_chat.go` step 2).
- Not mine, Go uses them on a live path, Rust does the same elsewhere or not at all (owners: busbar-executor): `sse_inband::inband_error_failure` (Go `claude_messages.go:298`, `gemini.go:66`: non-stream JSON body check; Rust `detect_inband_error` covers SSE only), `sse_terminal::normalize_empty_finish_reason` (Go `codebuddy.go:115`; Rust `providers/codebuddy.rs:177` inlines it), `sse_scanner::scan_stream_with_deadline` (Go `deepseek_web_delivery.go:73`, `responses_bridge.go:267`).
- Not used by Go outside tests: `proxy.rs::{pin_stream_identity,send_once}`, `stream_writer::write_chunk`, `providers/zcode.rs::wire_header_order`, `providers/grok_web.rs::generate_media`, `providers/qoder_catalog.rs::refresh_catalog`, `providers/qoder.rs::set_silent_timeout`. `transport.rs::build_edge_relay_headers` has no Go caller either (edge relay is applied in `busbar-chat/src/egress.rs`).
