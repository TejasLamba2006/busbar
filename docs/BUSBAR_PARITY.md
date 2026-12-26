# Busbar parity: what Busbar 1.0.55 to 1.0.79 does that rs-router does not

Source of truth for Busbar: `~/Desktop/Source-Codes/busbar` at `HEAD` (`4d2a8484`, v1.0.79), committed files only.
Rust side: this repository, working tree. Rows marked "uncommitted" rest on edits that are in the tree but not in a
commit (`crates/nr-api/src/media/audio_native.rs`, `busbar_audio_test.rs`).

How to read it:

- Verdict: **present** (same behaviour), **different** (the behaviour exists, a live Busbar user would see it change),
  **missing**, **not applicable** (Node, Next.js or dashboard only).
- `†` after an evidence path: found by identifier and read at the named function only where the row says so; the row
  was not traced end to end. Everything without `†` was read.
- Effort: S = one file or a handful of lines, M = several files in one crate, L = new subsystem.
- Risk is what happens to a live Busbar install the day it is switched to the Rust server.
- Busbar's `CHANGELOG.md` has no entries for 1.0.55 to 1.0.57 and no 1.0.64; those versions come from `git log`
  (`7f6427fc`, `57f9cdfd`, `5c2d441b`) and from 1.0.65's own "upstream port (v0.5.113 to v0.5.116)" list.
  The `# Unreleased` block sits between 1.0.58 and 1.0.59 and is listed under 1.0.58+.
- "Busbar wins where Busbar and Go disagree" (plan, phase 3). A row says `different` when Go's behaviour, which the
  Rust server inherits, is the one that disagrees.

## 1. Changelog rows (server behaviour only)

### 1.0.79

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.79 | `sarvam/saarika:v2.5` STT on `/v1/audio/transcriptions`: `language` sent as `language_code`, blank language auto-detects | present (uncommitted) | `nr-api/src/media/audio_native.rs` Sarvam branch (`speech-to-text`, `language_code`); `busbar_audio_test.rs` `sarvam_*` | S (commit it) | none once committed |
| 1.0.79 | ElevenLabs connection `providerSpecificData.baseUrl` may be a residency host (TTS and Scribe STT) | present (uncommitted) | `audio_native.rs` residency root handling; TTS side `media/tts.rs:456` | S | none once committed |
| 1.0.79 | `/v1/audio/speech` passes an ElevenLabs `output_format` through | present (uncommitted) | `audio_native.rs` `is_native_output_format` | S | none once committed |

### 1.0.78

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.78 | Empty-turn 502 (stream closes with zero usable content) does not lock the account or model | different | Busbar `src/sse/services/auth.js:404` skips locking for `zero usable content\|returned an empty stream\|dropped before first output` and transport drops. Rust: `nr-executor/src/peek.rs` `peek_first_stream_event` returns `Error::Upstream{502}`; `nr-chat/src/fallback.rs` `park_after_failure` locks the model with backoff (`nr-providers/src/errors.rs:241` `502..=504 => backoff_verdict`, 2 s doubling to 300 s). Only the 200-body flaky case (`nr_executor::is_flaky_failure`) is exempt, and only in a combo | S | one empty turn parks that model on that account for seconds to minutes; other sessions on the account see failover or 503 |
| 1.0.78 | Gemini/Vertex tool schema keeps properties named `items`, `required`, `properties` | present | `nr-translator/src/shared/schema.rs` `clean_node`; test `keyword_named_properties_survive_and_union_keywords_do_not_leak` | - | none |
| 1.0.78 | A 429-limited Claude or Codex account unlocks when live usage shows quota is back | present | `nr-api/src/usage/quota_hooks.rs` `release_rate_limit_locks`, `recover_claude_locks`, `usage_shows_capacity` (fires on any usage read, not only Claude and Codex) | - | none |
| 1.0.78 | Stalled Responses JSON buffering fails over after `RESPONSES_JSON_IDLE_TIMEOUT_MS` (120 s) | different | `nr-executor/src/executors.rs` `buffered_body` uses `provider_stall_timeout`; `stall.rs` `DEFAULT_STALL_TIMEOUT` = 360 s, env `STREAM_STALL_TIMEOUT_MS` or `NINEROUTER_STREAM_STALL_TIMEOUT_MS`, per connection `stallTimeoutMs`. Busbar's env name is not read | S | a hung non-streaming Responses call waits 360 s instead of 120 s |
| 1.0.78 | Codex: startup and in-stream overloads become real errors (failover), not an empty 200 | present | `nr-executor/src/codex_bootstrap.rs` † | - | none |
| 1.0.78 | Codex tool schemas drop `uniqueItems` and regex lookarounds | present | `nr-translator/src/shared/tool_schema.rs` †, `nr-executor/src/providers/codex.rs` † | - | none |
| 1.0.78 | Proxy: keep-alive sockets capped, request on a stale socket replayed once | different | `nr-executor/src/pool.rs:337` `pool_idle_timeout`, `http2_keep_alive_*`; `recovery.rs` `retryable_read_error` for mid-body resets. No explicit cap or one-shot replay | S | a dead pooled socket surfaces as one failed attempt, then the normal account walk |
| 1.0.78 | TLS curve list defaults to `X25519:P-256:P-384` | present | `nr-executor/src/pool.rs` `install_tls_curves` (`NINEROUTER_TLS_ECDH_CURVE` overrides) | - | none |
| 1.0.78 | Quota wording `rate_limit_exceeded`, tokens/requests per minute, "exceeded your current quota" backs the account off | different | `nr-providers/src/errors.rs`: `BACKOFF_WORDS` has `tokens per minute`, `requests per minute`; has no `rate_limit_exceeded`; `exceeded your current quota` is in `QUOTA_WORDS` (1 h flat cooldown, not backoff). Groq 413 `rate_limit_exceeded` falls through to "no fallback" | S | a Groq TPM 413 is not retried on the next account; Gemini/OpenAI quota 429 parks for 1 h where Busbar backs off 2 s, 4 s, ... |
| 1.0.78 | Zed: PKCS#1 keys not mistaken for tokens (16+ printable ASCII after the v1.5 fallback) | present | `nr-oauth/src/flows/pkce_zed.rs` `decrypt_token`, `plausible_token` | - | none |

### 1.0.77 to 1.0.73

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.77 | Claude Code passthrough only when User-Agent says `claude-cli` or `claude-code` (not `x-app: cli` alone) | present (stricter) | `nr-chat/src/lanes/claude_beta.rs` `detect_claude_code_request`: needs `X-App: cli` and a `claude-cli/<v> (external, <entrypoint>)` UA, plus beta or billing header. `x-app` alone never matches. A client with the UA but no `x-app` is not detected (Busbar detects it) | - | none for oh-my-pi/pi; a bare `claude-cli` UA without `x-app` is cloaked as non-Claude |
| 1.0.76 | Perch sign-in sets `signup_source: "cli"` after token exchange | present | `nr-oauth/src/flows/perch.rs:161-171` | - | none |
| 1.0.75 | Perch: `127.0.0.1` loopback callback, token exchange and refresh through `/data-edge` | present | `nr-oauth/src/flows/perch.rs` (`REDIRECT_URI`, `supabase_url = {app}/data-edge`); `nr-oauth/src/custom.rs` Perch refresh | - | none |
| 1.0.74 | Perch provider `perch`/`pc/*`, turn tickets, spent promo is an error, event stream to OpenAI SSE | present | `nr-executor/src/providers/perch.rs` (`TICKET_PATH`, `PROMO_SPENT`), `nr-providers/src/registry/busbar_data.rs` | - | existing Perch tokens carry over only if the `providerConnections` row is read as is |
| 1.0.74 | Test-suite repairs (mocks, baselines) | not applicable | Busbar tests only | - | none |
| 1.0.73 | Smart combo `routerModel` accepts a comma list or array; next router tried when one gives no decision | different | `nr-db/src/settings.rs:1058` `router_model: get_string("routerModel")`; `nr-chat/src/smart_router.rs:346-351` takes one model. An array reads as empty | S | a combo whose `routerModel` is a list loses its router and dispatches in standard order |

### 1.0.72 to 1.0.70

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.72 | Usage charts: browser crash on overview | not applicable | dashboard | - | none |
| 1.0.71 | Antigravity: Gemini 4 Hydrogen tiers, Gemini 4 Neon, 2.33.0 agent identity, per-account `fetchAvailableModels` | present | `nr-providers/src/provider_models.json` (`ag`, `antigravity`), `antigravity_profile.rs` (2.33.0), `nr-api/src/providers/models_list.rs` `fetchAvailableModels` | - | none |
| 1.0.71 | Antigravity CONTINUATION hops for `max_tokens` above 64K | present | `nr-chat/src/lanes/gemini_continuation.rs` † | - | none |
| 1.0.71 | Kiro CreateResponse fallback on 429 `USER_REQUEST_RATE_EXCEEDED`, `NINEROUTER_KIRO_CREATE_RESPONSE` | present | `nr-executor/src/providers/kiro/createresponse.rs` | - | none |
| 1.0.71 | Kiro identifies as IDE 1.4.154 | present | `nr-executor/src/providers/kiro.rs` † (string `1.4.154`) | - | none |
| 1.0.71 | OpenDesign Go, DeepRelay, QwenCloud, Synthetic quota trackers | present | `nr-api/src/usage/live/dispatch.rs`, `usage/live/deepseek.rs`, `providers/usage_eligible.rs` † | - | none |
| 1.0.71 | Codex GPT 6.2 Sol and Astra with `[1m]` variants | present | `nr-providers/src/provider_models.json` (`codex`, `cx`) | - | none |
| 1.0.71 | ElevenLabs current TTS models, `scribe_v3`, live TTS list with 24 h per-key cache | present | `provider_models.json` (`elevenlabs`), `nr-api/src/media/voices.rs`, `elevenlabs_models.rs` | - | none |
| 1.0.71 | NVIDIA NIM embedding models and `input_type` | present | `nr-api/src/media/embeddings.rs`, `ports_smediab/embeddings.rs` | - | none |
| 1.0.71 | Token Saver REA allow prompt toggle | present | `nr-db/src/settings.rs` `rea_allow_enabled` | - | none |
| 1.0.71 | Cloudflare AI retired models dropped, `clef`, `clef-omni`, `clairic` System One models, result envelope unwrapped | present | `provider_models.json` (`cf`, `cloudflare-ai`), `provider_model_kinds.json`, `nr-api/src/media/forward.rs` | - | none |
| 1.0.71 | Translator strips `x-anthropic-billing-header` from system text | present | `nr-chat/src/lanes/claude.rs`, `nr-executor/src/claude_messages.rs` † | - | none |
| 1.0.71 | Alibaba Token Plan, Kimi, Mistral, Qoder, OpenCode Go, Pi, Proxy Pools upstream notes | present | registry rows in `nr-providers/src/registry/*_data.rs`; not diffed per provider | - | none |
| 1.0.71 | Usage charts `T` unit, `next`/`node-forge` deps | not applicable | dashboard / Node deps | - | none |
| 1.0.70 | Bedrock and Bedrock-xAI live "Refresh Models" via paginated `GET /inference-profiles`, Bearer and SigV4 | missing | Busbar `open-sse/executors/bedrock.js` (`listBedrockInferenceProfiles`), `src/app/api/providers/[id]/models/route.js`. Rust has no `inference-profiles` call (`nr-api/src/providers/models_list.rs` has no bedrock branch) | M | Refresh Models on a Bedrock connection returns the static list; newly enabled profiles never appear |

### 1.0.69

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.69 | `claude-fable-5-2`, `claude-haiku-5-5` added, `claude-fable-5-1` retired from catalogs (caps and pricing kept) | present | `provider_models.json` (`claude`, `cc`, `gh`, `opencode-zen`); `capabilities_static.json`, `nr-policy/src/pricing/tables.rs` keep fable-5-1 | - | none |
| 1.0.69 | Auto-track the advertised `claude-cli` version (floor 2.1.322, pin `CLAUDE_CLI_VERSION`) | different | `nr-chat/src/lanes/claude_version.rs`, `registry/busbar_data.rs` (2.1.322). Env `CLAUDE_CLI_VERSION` is not read | S | a pinned version in the service environment is ignored |
| 1.0.69 | List live Claude models over OAuth bearer (`Anthropic-Beta: oauth-2025-04-20`) | present | `nr-api/src/providers/models_list.rs` (`oauth-2025-04-20`) | - | none |
| 1.0.69 | Gemini 4 Carbon tiers, `gemini-4-*` priced at $2/$10 | present | `provider_models.json` (`ag`, `cmc`), `nr-policy/src/pricing/tables.rs` | - | none |
| 1.0.69 | CommandCode live catalog from `/provider/v1/models?view=client` | present | `nr-chat/src/live_catalog/fetch.rs` | - | none |
| 1.0.69 | `thinking_levels` in `/v1/models` and OpenCode effort variants | present | `nr-chat/src/live_catalog/*`, `nr-api/src/media/clientconfig/mod.rs` | - | none |
| 1.0.69 | SenseNova International, Synthetic upgrade and quota, ClinePass tracker, MiniMax Code lease usage | present | `registry/known_data.rs` (`token.sensenova.ai`, `api.synthetic.new/openai`), `nr-api/src/usage/live/minimax.rs`, `nr-executor/src/mcodelease.rs` | - | none |
| 1.0.69 | Proxy Pools All/Enabled/Disabled filter, Shift+click range | not applicable | dashboard | - | none |
| 1.0.69 | `undici` pin, `engines.node`, no `zstd` advertised without a decoder | not applicable | Node. Rust `reqwest` is built with gzip and brotli only (`nr-executor/src/pool.rs`) | - | none |
| 1.0.69 | OpenCode: selected proxy through `wreq-js`, free-lane overload 429 retried with backoff, rejected cached session ids dropped | present | `nr-executor/src/providers/opencode_lane.rs`, `opencode_forward.rs` (Rust has no `wreq-js`; proxy goes through `pool.rs`) | - | none |
| 1.0.69 | Codex and Codex Image: advertise CLI `0.167.1`, native `images/edits`, fall back to `gpt-5.6-terra` when `gpt-6-sol` is rejected | present | `registry/known_data.rs` `CODEX_CLI_VERSION` = 0.180.0 (newer); `nr-api/src/media/images_codex_wire.rs` `MAIN_MODEL`, `FALLBACK_MODEL`; `images_edits.rs` † | - | none |
| 1.0.69 | Claude: `tool_reference` blocks renamed during tool cloaking | present | `nr-chat/src/lanes/claude_tools.rs` † | - | none |
| 1.0.69 | Bare `claude-*` routes to Claude OAuth when no Master `anthropic` connection is active | present | `nr-chat/src/resolution.rs:233-243` (client-scoped through `request_connections`) | - | none |
| 1.0.69 | Catch missed Claude quota resets between auto-ping ticks | present | `nr-api/src/usage/quota_hooks.rs` `recover_claude_locks` | - | none |
| 1.0.69 | Single framed `[DONE]` in passthrough streams | present | `nr-executor/src/sse_terminal.rs` † | - | none |
| 1.0.69 | Always emit `tool_result.is_error` for strict Anthropic parsers (Zed) | present | `nr-executor/src/claude_messages.rs`, `claude_wire.rs` † | - | none |
| 1.0.69 | Strip `~optional` from Antigravity tool schemas | present | `nr-translator/tests/schema_advanced_parity.rs:471` pins it | - | none |
| 1.0.69 | NVIDIA NIM: drop rejected params, `dropClientMetadata`, 90 s timeout, 15 min degraded cooldown | different | `nr-providers/src/errors.rs` `"nvidia" if text.contains("degraded")` gives the 15 min model-scoped cooldown. No `dropClientMetadata` and no 90 s timeout found | S | NIM requests carrying client metadata may be rejected |
| 1.0.69 | Fal keys validated via `/v1/models`; multipart STT via `undici` `FormData` | present / not applicable | `nr-api/src/providers/vendor_validate.rs` †; the FormData part is Node only | - | none |
| 1.0.69 | `muse-web` Cookie-Editor JSON normalisation | missing | Busbar `open-sse/executors/` `muse-web`. Rust registers no `muse-web` (`nr-providers/tests/busbar_providers.rs:142` asserts that on purpose: it needs a real browser) | L | `muse-web` connections stop working |
| 1.0.69 | Xiaomi Token Plan catalog, Qoder disabled entries kept, model type selector, input labels | present / not applicable | `provider_models.json`; dashboard parts n/a | - | none |

### 1.0.68 to 1.0.65

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.68 | Numes provider (338 models, `/api/v1/key` validation, live catalog) | present | `nr-providers/src/registry/busbar_data.rs:845` | - | none |
| 1.0.67 | Bare-model cross-provider failover (`getBareModelFailoverTargets`) | missing | Busbar `src/sse/services/model.js:123`, `src/sse/handlers/chat.js:242`. Rust `nr-chat/src/resolution.rs:230-300` resolves a bare id to the first provider that has a connection (codex-only slug, `claude`/`anthropic`, node prefix, then openai, anthropic, deepseek) and stops | M | `crow-uncensored:free`, `gpt-5.6-sol` and similar bare ids that Busbar spread over several providers fail or run on one provider only |
| 1.0.67 | Per-connection `maxConcurrent` cap (`skipFullAccounts`) | missing | Busbar `src/sse/services/auth.js:24`, `usageRepo.js` `getAccountActiveRequestCount`. Rust has `nr-resilience/src/connlimit.rs` but only the Antigravity lane uses it (`nr-chat/src/lanes/antigravity.rs:31`) | M | the field in connection data is ignored; one account takes every parallel request |
| 1.0.67 | No account cooldown on mid-stream transport drops (499, terminated, socket hang up, ECONNRESET, UND_ERR_SOCKET) | present | `nr-chat/src/fallback.rs:825` ("transport failures park nothing"); `nr-chat/src/lanes/claude_error.rs:16` | - | none |
| 1.0.67 | Per-key `maxBudgetUsd`, `budgetResetPeriod`, `maxRequestsPerMinute` | different | `nr-db/src/repo/apikey_busbar.rs` `apply_limits` maps them into `limitMicros`, `budgetPeriod`, `rateLimitRPM` and `hardCutoff`; enforced by `nr-chat/src/budget_gate.rs` and `nr-auth/src/middleware/ratelimit`. Differences: Busbar day and month start at UTC (`keyLimits.js` `periodStart`), Rust uses the server's local midnight (`nr-policy/src/budget.rs` `resolve_window`); error `code` `key_budget_exceeded` / `key_rate_limit_exceeded` vs Go's; Busbar RPM is a sliding 60 s window; budget `0` is refused with 403 (`nr-auth/src/lib.rs:565`) | S | day boundary shifts by the UTC offset; clients matching the old error codes break; a key with `maxBudgetUsd: 0` is rejected |
| 1.0.67 | Logs: Copy as cURL, Timeline links to `requestDetails` | not applicable | dashboard (see section 3 for the timeline route) | - | none |
| 1.0.67 | Client-owned connection filter (`ownerKeyId`, `clientActive`) | present | `nr-db/src/repo/apikey_busbar.rs` `client_scope`; `nr-chat/src/resolution.rs` `request_connections`; `nr-chat/src/model_list.rs:59` (`disabledModels:<key id>`) | - | none |
| 1.0.66 | CrowLLM provider | present | `registry/busbar_data.rs` | - | none |
| 1.0.65 | Non-streaming JSON fallback when upstream answers `application/json` to a stream request | present | `nr-executor/src/executors.rs` buffered path † | - | none |
| 1.0.65 | Model probe: 502 `Unexpected non-whitespace character after JSON` | not applicable | JS `JSON.parse` on a multi-document body; Rust reads the verdict from the payload (`nr-api/src/media/tools_model_probe.rs`) | - | none |
| 1.0.65 | Azure over an HTTP proxy: no single-curve `X25519` on `ProxyAgent` | present | `nr-executor/src/pool.rs` curve list includes P-256 | - | none |
| 1.0.65 | `proxyFetch`: stop reusing dead keep-alive sockets (NVIDIA/Cloudflare 249 s hang) | different | see 1.0.78 proxy row | S | as above |
| 1.0.65 | Proxy pool candidate rotation, proxy log buffer | present / missing | rotation: `nr-chat/src/proxy_pool.rs`, `proxy_walk.rs`. Proxy log buffer (`src/lib/proxyLogBuffer.js`, `/api/usage/proxy-logs`): missing, section 3 | M | no proxy attempt log in the dashboard |
| 1.0.65 | DeepSeek thinking budgets on compat nodes, OpenAI tool-result turns keep intent | present | `nr-translator/src/thinking.rs` † | - | none |
| 1.0.65 | Translator keeps all Gemini tool results, concrete MIME for remote Gemini images | present | `nr-translator/src/gemini/*` †, `nr-chat/src/image_inline.rs` † | - | none |
| 1.0.65 | Claude cache markers kept for DashScope targets | present | `nr-translator/src/claude/request.rs:535` `collapse_text_blocks` keeps `cache_control`; `registry/config.rs:109` `preserve_cache_control` | - | none |
| 1.0.65 | OpenCode Go endpoint and Claude reasoning, OpenCode free tier `terminal` tool alias | different | OpenCode Go: `opencode_lane.rs` †. The `terminal` alias (`cab9978c`, free tier 429 `FreeUsageLimitError`) is not found in `opencode_forward.rs` | S | free-tier requests naming a `terminal` tool may hit the 429 |
| 1.0.65 | Codex Image GPT Image 2.6, upstream tool failures, native OAuth generation | present | `images_codex_wire.rs` (list holds `gpt-image-2.6-flare`) | - | none |
| 1.0.65 | CommandCode data bridge at CLI 1.88.5, auto-import | present | `nr-executor/src/providers/commandcode.rs` † | - | none |
| 1.0.65 | CodeBuddy-intl keeps client system prompts, sanitises CLI identity | present | `nr-executor/src/providers/codebuddy.rs` † | - | none |
| 1.0.65 | Kiro: no regions spliced into service hostnames | present | `nr-executor/src/providers/kiro/*` † | - | none |
| 1.0.65 | Dedupe drops `tool_reference` blocks naming stripped tools (z.ai 400) | present | `nr-translator/src/shared/tool_dedupe.rs` | - | none |
| 1.0.65 | Antigravity separate Gemini 4 Argon quota | present | `nr-api/src/usage/live/antigravity.rs` | - | none |
| 1.0.65 | TTS lists public voices without self-fetch auth, SenseNova flash and `glm-5.3` models | present | `nr-api/src/media/voices.rs`; `provider_models.json` (`sensenova-intl`) | - | none |
| 1.0.65 | Runtime, CLI launcher, tray, deepseek PoW worker file, Add All Active Models | not applicable | Node packaging and CLI; Rust ships one binary | - | none |

### 1.0.63 to 1.0.59

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.63 | Bedrock and Bedrock-xAI run `normalizeClaudePassthrough` (empty thinking blocks stripped, 400 "each thinking block must contain non-whitespace thinking") | different | Rust normalises Claude bodies in `nr-executor/src/executors.rs:271-290` only for `ExecutorMode::Claude`; `providers/bedrock.rs:367 client_body` passes a Claude client's body through unchanged | S | long Claude conversations through Bedrock can hit the 400 again |
| 1.0.62 | Request logs from Claude-format clients store canonical token counts and cost | present | `nr-chat/src/usage_log.rs` writes `usage.prompt_tokens` after translation | - | none |
| 1.0.61 | SystemOne (`jev-*`), image, TTS, STT, embedding, video, web search, web fetch requests logged to `requestDetails` with preview | missing | Busbar `src/sse/utils/mediaRequestLog.js` and the eight handlers in `src/sse/handlers/`. Rust media handlers write no `requestDetails` row; only Codex images write a usage row (`nr-api/src/media/images_codex.rs:305`) | M | media calls vanish from Logs and from cost totals |
| 1.0.61 | Per-request cost in the Requests table and drawer | present | `usage_log.rs` `cost`, `RequestDetailListRow.cost` (`nr-db/src/usage/write.rs`) | - | none |
| 1.0.61 | `/v1/models` stops treating non-client keys (`clientEmail: null`) as client keys | present | `apikey_busbar.rs` `client_scope` needs a non-empty `clientEmail` | - | none |
| 1.0.60 | `ws` externalised so `cc/transcribe` frames are not corrupted | not applicable | Next.js bundling | - | none |
| 1.0.59 | `cc/transcribe` and `claude/transcribe`: Claude Code OAuth voice dictation over `voice_stream` WebSocket, 16 kHz PCM16, token refresh, 20 languages, `json`/`text`/`verbose_json` | missing | Busbar `open-sse/handlers/sttCore.js`. Rust `nr-api/src/media/stt.rs` handles Codex (`cx/transcribe`), Antigravity, Gemini only | M | `cc/transcribe` requests get "model not found" |

### 1.0.58 and the Unreleased block

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.58 | Runcrate, Nace Drex, Ollama local embeddings/TTS, CommandCode Kimi K3.1 Pro, Codex GPT-6.1 Terra, MiniMax desktop lease | present | `registry/busbar_data.rs`, `provider_models.json`, `nr-executor/src/mcodelease.rs`, `nr-api/src/media/embeddings.rs` | - | none |
| 1.0.58 | OpenCode free-tier TLS hello, stable sessions, fingerprint normalisation, lazy-runtime recovery | present / not applicable | `opencode_lane.rs`, `opencode_forward.rs`; lazy runtime install is Node only | - | none |
| 1.0.58 | Claude adaptive thinking, GPT max effort, Gemini schemas, native Claude Headroom document preservation, non-streaming SSE errors | present | `nr-executor/src/claude_messages.rs`, `nr-translator/src/thinking.rs`, `nr-executor/src/sse_error.rs`; Headroom document preservation not traced | - | none |
| 1.0.58 | CodeBuddy and CommandCode headers, DeepSeek proof-of-work, Pi model limits | present | `providers/codebuddy.rs`, `commandcode.rs`, `deepseek_web*.rs` | - | none |
| 1.0.58 | Busbar client isolation, proxy replay, protected tool output, pricing, Responses output-token floors preserved | present | isolation: `apikey_busbar.rs`; floor: `nr-executor/src/responses_body.rs:47` (min 16). Chat `max_completion_tokens` floor of 16 (`maxTokens.js applyMinMaxCompletionTokens`) not found | S | gpt-5-class chat calls with `max_completion_tokens` below 16 are rejected upstream |
| Unreleased | Codex Image driven by `gpt-6-sol`, `cx/gpt-6-sol-image` | present | `images_codex_wire.rs:11` `MAIN_MODEL`; `images_codex_test.rs:423` | - | none |
| Unreleased | `*gpt-6*image*` capability pattern ahead of `gpt-6` | present | `nr-providers/src/capabilities_patterns.json` (order checked) | - | none |

### 1.0.55 to 1.0.57 (from git log, not in `CHANGELOG.md`)

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.55 | OrcaRouter free tier with live `/v1/models` catalog | present | `nr-providers/src/models_list.rs:29`, `registry/meta_data.rs:3865` | - | none |
| 1.0.56 | Model probe output cap clamped to the provider minimum | present | same floor as `responses_body.rs:47` applies to probes † | - | none |
| 1.0.57 | Responses output-token floor at the provider boundary | present | `nr-executor/src/responses_body.rs:47` | - | none |

## 2. Settings Rust never names

| Setting | Busbar behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| `claudeClassifierCompat` (`off`/`auto`/`always`) | answers Claude Code's auto-mode security classifier (`<block>no</block>` or `<severity>0</severity>`) without calling upstream | missing | Busbar `open-sse/handlers/chatCore/claudeClassifierCompat.js`; Rust has no marker `You are a security monitor for autonomous AI coding agents` | S | only if set: Claude Code auto mode fails closed ("blocking it for safety") on routed models |
| `customPromptEnabled`, `customPrompt` | appends a user prompt to the system message in all wire shapes | missing | Busbar `open-sse/rtk/customPrompt.js`, `systemInject.js`. Rust's nearest is `systemPromptEnabled`, `systemPromptPrefix`, `systemPromptSuffix` (`nr-db/src/settings.rs`, `nr-chat/src/token_saver.rs:364`); different keys, so a stored custom prompt stops being sent | S | silent loss of an operator prompt |
| `dnsToolEnabled` | per-tool MITM DNS flag, re-applied on start (`restoreToolDNS`) | missing | Busbar `src/mitm/manager.js:225-258`. Rust `nr-server/src/mitm/dns.rs` `check_dns_status` reads `/etc/hosts`; nothing stored or restored | S | after `/etc/hosts` is cleaned or the host is rebuilt, tools stay un-redirected |
| `headroomCompressUserMessages` | Headroom `config.compress_user_messages = true` | missing | Busbar `open-sse/rtk/headroom.js:379`; Rust `nr-tokensaver/src/headroom_client.rs:246` sends `{"mode":"lossy_inline"}` only | S | user messages are no longer compressed; larger prompts |
| `observabilityMaxRecords`, `observabilityBatchSize`, `observabilityFlushIntervalMs`, `observabilityMaxJsonSize` (+ `enableObservability`) | request-detail on or off (default **off**), row cap 1000, batch 20, flush 5 s, each of four JSON fields cut to 5 KB | different | Busbar `src/lib/db/repos/requestDetailsRepo.js:13-50`. Rust parses `enableObservability` (`nr-db/src/settings.rs:734`) and never reads it; `nr-chat/src/usage_log.rs:56 should_log_request_detail` gates on `observabilityMode` only, empty means on; prune is `retentionDays` (default 7) plus a hard 100000 rows (`nr-api/src/system/database_maintenance.rs:52-60`); no per-field size cut; `maxRequestRecords` exists but is not applied at write | M | an install that ran with observability off starts storing prompts and responses; the table grows far past 1000 rows |
| `pxpipeEnabled`, `pxpipeAutoInstall`, `pxpipeMinChars`, `pxpipeTimeoutMs` | renders bulky Claude context as PNG through the npm `pxpipe-proxy` library | missing | Busbar `open-sse/rtk/pxpipe.js`, `src/lib/pxpipe/*`, `/api/pxpipe/*`. No Rust image renderer; the library is Node | L (or decide not to port) | only if enabled: requests go out uncompressed; the four keys survive in `raw` settings |
| `quotaVisibility` | hidden quota rows, stored in settings, read by the dashboard | present | settings keep unknown keys in `SettingsData.raw`; `web/src/components/quota/visibility.ts`, `QuotaTrackerView.svelte:147` | - | none |
| `samlAttributeEmail`, `samlAttributeName` | custom SAML attribute for email and name, then a fallback list of common claims | different | Busbar `src/lib/auth/saml.js:186,235`. Rust `nr-auth/src/sso/saml.rs:73-74` reads `samlEmailAttribute` and `samlNameAttribute`, one attribute, default `email`/`name`, no claim fallback list | S | SSO login breaks for IdPs that use a non-default attribute; with SSO-only login that is a lockout |
| `serverPort` | listen port (default 20128), saved to `port.json` in the data dir, used on next start | missing | Busbar `src/app/api/settings/route.js:123-142`, `cli/README.md:73-78`. Rust `nr-core/src/config.rs:13` `DEFAULT_PORT` = **20130**, from `PORT`; no `port.json`, no `serverPort` | S | every client, tunnel and CLI config pointing at 20128 stops connecting |
| `tunnelProvider` | default `cloudflare`, never read | not applicable | Busbar `src/lib/db/repos/settingsRepo.js:14` is the only hit. Rust tunnels: `nr-api/src/system/tunnel/cloudflare.rs`, `tailscale.rs` | - | none |
| `webFetchFallbackProvider`, `webSearchFallbackProvider` | provider that runs the intercepted web tool call | missing | Busbar `webFetchIntercept.js`, `webSearchIntercept.js`; see section 3 | L | see native web tools |
| `webSearchRouteModel` | sends a request carrying a native web-search tool to this model | missing | Busbar `open-sse/services/webSearchRouting.js`, `src/sse/handlers/chat.js`; Rust has no override | S | Claude Code web search reaches the wrong model |

## 3. Behaviours not in the changelog bullets

| Behaviour | Busbar | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| Bare-model failover | `getBareModelFailoverTargets` over every active provider that lists the id | missing | see 1.0.67 row | M | see 1.0.67 row |
| `maxConcurrent` per connection | skips accounts at their cap when a sibling has room, counts in-flight per account | missing | see 1.0.67 row | M | see 1.0.67 row |
| Native web search and fetch interception | `web_search*` and `web_fetch*` server tools become function tools `9router_web_search`/`9router_web_fetch`; the call is run through the gateway's own search and fetch, response rewritten to `server_tool_use` + result blocks, with Anthropic's URL rules (prior context, allowed and blocked domains, `max_uses`, 250 chars) | missing | Busbar `open-sse/services/webSearchFallback.js`, `handlers/chatCore/webSearchIntercept.js`, `webFetchIntercept.js`. Rust only maps the Claude `web_search_20250305` tool for Codex (`nr-executor/src/providers/codex_web_search.rs`) | L | Claude Code web search and fetch tools return nothing or a tool call the client cannot answer on non-Anthropic upstreams |
| Claude extra usage | `blockExtraUsage` (default on): a Claude OAuth connection whose usage shows `extraUsage.queued` is parked until the session window resets (5 min fallback), unless `blockExtraUsage: false` | missing | Busbar `src/lib/providers/claudeExtraUsage.js`, `src/sse/services/claudeExtraUsage.js`, `auth.js:262,483`. No `extra_usage` anywhere in Rust (`nr-api/src/usage/live/claude.rs` does not read it) | M | paid overage is billed on accounts the owner had blocked |
| Empty-turn handling | probe of the stream before bytes go out (128 KB, 12 s), combo falls through on a stream that ends with no content frame | present (probe) / different (lock) | `nr-executor/src/peek.rs` `peek_first_stream_event`, `zero_content.rs`, `anti_flaky.rs`; lock difference in the 1.0.78 row | S | see 1.0.78 |
| Thinking-signature recovery | on 400 `Invalid signature in thinking block` strip historical thinking outside the active tool chain and retry once | different | Busbar `open-sse/utils/thinkingSignatureRecovery.js`. Rust checks signatures before sending and drops invalid blocks (`nr-translator/src/claude/sanitize.rs:106`, `blocks.rs:18`, `signature.rs`); no retry on the 400 | S | a block the structural check accepts but Anthropic rejects (account switch mid-session) fails with the 400 |
| Upstream rate-limit parking | exact `resetsAt` capped at 30 min (Antigravity uncapped); 401, 402, 403, 404 park 2 min; quota wording uses backoff | different | Rust `nr-chat/src/retry.rs`: `MAX_RESET_COOLDOWN` 2 h, 402 park 24 h (`BILLING_HOLDOUT_COOLDOWN`), up to 31 d with Retry-After, `errors.rs` quota words 1 h | S | accounts stay parked far longer after a 402 or a long reset header |
| Model capability probe and evidence | per-capability probe (text, vision, tools, structuredOutput, reasoning), `modelCapabilityEvidence` table, `/api/models/capabilities`, `/api/models/test-batch` with auto-hide of hard failures | missing | Busbar `src/lib/modelCapabilityProbe.js`, `modelProbe.js`, `modelCapabilityEvidenceRepo.js`, `src/app/api/models/test-batch/route.js`. Rust has the single model test verdict only (`nr-api/src/media/tools_model_probe.rs`); no `modelCapabilityEvidence` table in `nr-db/src/schema/tables.rs` (the table stays untouched in a Busbar database) | L | capability badges and batch test disappear; evidence rows are not used |
| Activity log | `activityLog` table; `auth.login`, `auth.login_failed`, `account.cooldown`, `request.error`, settings and key changes; `/api/usage/activity` | different | Rust has the hash-chained `audit_log` (`nr-api/src/admin/audit_record.rs`, `/api/audit`), another table, no account-cooldown or request-error events | M | old `activityLog` rows are not shown; no cooldown trail |
| Request timeline and proxy log | `/api/usage/request-timeline` reads `usageHistory.meta.ms/ttft`; `/api/usage/proxy-logs` reads an in-memory proxy attempt ring | missing | Busbar `src/app/api/usage/request-timeline/route.js`, `src/lib/proxyLogBuffer.js`. Rust routes under `/api/usage/` are `api-keys`, `by-run`, `chart`, `export`, `providers`, `request-details`, `stats`, `stream`, `{connection_id}` (`nr-api/src/usage/*`); `usageHistory.meta` holds only provider, model, connection (`nr-chat/src/usage_log.rs:~822`), no `ms` or `ttft` | M | Timeline and Proxy log pages have no data source |
| Other Busbar routes without a Rust twin | `/api/usage/{activity,errors,history,logs,request-log,request-log/[id],request-logs}` | missing | listing of `src/app/api/usage/` vs the Rust route table | M | the Busbar dashboard's log pages fail; the Vite dashboard needs the same routes (phase 4) |
| Media request logs | see 1.0.61 | missing | see 1.0.61 | M | see 1.0.61 |
| Custom model fields | `caps` (vision, audioInput, videoInput, imageOutput, audioOutput, videoOutput, reasoning), `transport` (`gemini-live` for STT), `upstreamModelId` (System One custom models) | different | Rust stores the whole POST body in `kv customModels` (`nr-api/src/providers/models.rs:save_custom_model`) and sanitises only `upstreamModelId` and `extraBody`. Rust reads `caps` keys `vision`, `reasoning`, `search`, `tools`, `image`/`imageOutput`, `audio` (`nr-providers/src/custom_caps.rs:31`), so `audioInput`, `videoInput`, `audioOutput`, `videoOutput` are ignored; `transport` is not read; `upstreamModelId` is not applied on the System One route (`nr-api/src/media/forward.rs`) | S | custom models lose audio/video badges; a Gemini Live custom STT model runs on the wrong lane; a System One decision model is sent under its alias |
| Usage rows written by Rust | Busbar writes `usageHistory.apiKey` = raw key, `status` default `ok`, `meta` = `{ms, ttft}`; per-key spend is `SUM(cost) WHERE apiKey = <raw key>` (`src/sse/services/keyLimits.js:getKeySpendUsd`); per-key usage views filter `apiKey = ?` | different | Rust `nr-chat/src/usage_log.rs:~810` writes `apiKey = mask_api_key(...)` (`first8***last4`), `clientKey` masked, `status: "success"`, `meta` = `{"provider","model","connectionId"}` | M (status and meta S; the masked key is a decision: Busbar cannot match it, and storing the raw key reverses a Go security rule) | after a rollback Busbar counts none of the Rust rows toward key budgets, per-key usage or the timeline; a key that spent its budget on the Rust server starts again at 0 |

## 4. Missing and different rows, worst first, grouped in slices of work

Slices touch separate files, so they can run in parallel. Shared file: `nr-db/src/settings.rs`; land slice 0 first.

**Slice 0, settings fields (`nr-db/src/settings.rs`, `nr-api/src/admin/settings_validate.rs`)**
add typed fields and defaults for `enableObservability` (read), `observabilityMaxRecords`, `observabilityBatchSize`,
`observabilityFlushIntervalMs`, `observabilityMaxJsonSize`, `customPromptEnabled`, `customPrompt`,
`headroomCompressUserMessages`, `claudeClassifierCompat`, `webSearchRouteModel`, `webSearchFallbackProvider`,
`webFetchFallbackProvider`, `serverPort`, `dnsToolEnabled`, `routerModel` as list.

1. **Port** (slice A: `nr-core/src/config.rs`, `nr-server/src/{cli,serve,cmd}.rs`): default 20128, read `serverPort`/`port.json`. Every client breaks otherwise. S.
2. **Request-detail logging on by default** (slice B: `nr-chat/src/usage_log.rs`, `nr-api/src/system/database_maintenance.rs`, `nr-db/src/usage/write.rs`): honour `enableObservability` (default off), `observabilityMaxRecords`, `MaxJsonSize`. Prompts stored that Busbar never stored. M.
3. **Claude extra usage block** (slice C: `nr-api/src/usage/live/claude.rs`, `usage/quota_hooks.rs`, `nr-chat/src/connections.rs`): `blockExtraUsage` default on. Paid overage. M.
4. **Usage rows** (slice B, same files as 2): `status` `ok`, `meta` with `ms` and `ttft`; decide on the key column. Budgets reset on rollback. S to M.
5. **SAML attribute names** (slice D: `nr-auth/src/sso/saml.rs`): read `samlAttributeEmail`, `samlAttributeName`, add the claim fallback list. Lockout. S.
6. **Bare-model failover** (slice E: `nr-chat/src/resolution.rs`, `nr-chat/src/service.rs`, `nr-chat/src/fallback.rs`). M.
7. **`maxConcurrent`** (slice E, `nr-chat/src/connections.rs`). M.
8. **Native web search and fetch interception, `webSearchRouteModel`, fallback providers** (slice F: new `nr-chat/src/web_intercept/*`; one hook in `service.rs` after slice E). L.
9. **Error classification and parking** (slice G: `nr-providers/src/errors.rs`, `nr-chat/src/retry.rs`; `fallback.rs` after slice E): empty-turn 502 parks nothing, `rate_limit_exceeded`, "exceeded your current quota" as backoff, 402 and reset caps, Responses idle timeout 120 s (`nr-executor/src/stall.rs`). S.
10. **Key budget semantics** (slice H: `nr-policy/src/budget.rs`, `nr-chat/src/budget_gate.rs`): UTC day and month, Busbar error codes, sliding RPM. S.
11. **Token-saver and chat settings** (slice I: `nr-chat/src/token_saver.rs`, `nr-tokensaver/src/headroom_client.rs`, `nr-chat/src/smart_router.rs`): `customPrompt`, `headroomCompressUserMessages`, `claudeClassifierCompat`, `routerModel` list. S each.
12. **Media** (slice J: `nr-api/src/media/stt.rs` plus a new `stt_claude.rs`, media request logs in `nr-api/src/media/*`, custom `transport` and `upstreamModelId` in `media/forward.rs`): `cc/transcribe`, log rows for 1.0.61 handlers. M.
13. **Log routes and tables** (slice K: `nr-api/src/usage/*`, `nr-db/src/schema/tables.rs`, `web/`): activity log, request timeline, proxy log, request-log routes. M.
14. **Bedrock** (slice L: `nr-api/src/providers/models_list.rs`, `nr-executor/src/providers/bedrock.rs`): inference-profile refresh, empty thinking strip. M.
15. **Custom model caps** (slice M: `nr-providers/src/custom_caps.rs`, `nr-db/src/repo/aliases.rs`): `audioInput`, `videoInput`, `audioOutput`, `videoOutput`. S.
16. **Capability probe and evidence** (slice N: `nr-api/src/media/tools_model_probe.rs`, new route file, `nr-db/src/schema/tables.rs` after slice K). L.
17. **Smaller items** (slice O: `nr-server/src/mitm/*` for `dnsToolEnabled`; `nr-executor/src/providers/opencode_forward.rs` for the `terminal` alias; `nr-executor/src/pool.rs` for the stale-socket replay; `nr-executor/src/responses_body.rs` for the chat `max_completion_tokens` floor; `CLAUDE_CLI_VERSION` in `nr-chat/src/lanes/claude_version.rs`). S each.
18. **Browser providers and pxpipe** (slice P): `qwen-web`, `muse-web`, `chatgpt-web`, `pxpipe*`. L each; no Rust browser driver exists. Refuse at start when a connection or `pxpipeEnabled` needs them, as phase 0 does for keys.
