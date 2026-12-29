# Busbar 1.0.55 to 1.0.80 parity

Source of truth for Busbar: v1.0.79 at `4d2a8484`, compared with v1.0.80 at `f6e48ce8` (merge `bd6daa6c`).
Busbar 2 source: current working tree. The 1.0.80 commit series is cited where it establishes completion.

How to read it:

- Verdict: **present** (same behaviour), **different** (the behaviour exists, a live Busbar user would see it change),
  **missing**, **not applicable** (Node, Next.js or dashboard only).
- `†` marks evidence traced only at the named function rather than end to end.
- Effort: S = one file or a handful of lines, M = several files in one crate, L = new subsystem.
- Risk is what happens to a live Busbar 1 install the day it switches to Busbar 2.
- Busbar's `CHANGELOG.md` has no entries for 1.0.55 to 1.0.57 and no 1.0.64; those versions come from `git log`
  (`7f6427fc`, `57f9cdfd`, `5c2d441b`) and from 1.0.65's own "upstream port (v0.5.113 to v0.5.116)" list.
  The `# Unreleased` block sits between 1.0.58 and 1.0.59 and is listed under 1.0.58+.
- Busbar behavior takes precedence where it differs from Go; rows marked `different` describe a user-visible deviation.

## 1. Changelog rows (server behaviour only)

### 1.0.80

Source: `git diff 4d2a8484 f6e48ce8` (Busbar 1.0.80, merged after v1.0.79).

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.80 | Agentastic provider: registry, aliases, 59 models and limits, bare `agentastic:` ids, Responses executor with CLI headers and retries, OAuth sign-in and refresh, connection test, model list, dashboard | present | `busbar-providers/src/agentastic.rs`; `busbar-executor/src/providers/agentastic.rs`; `busbar-oauth/src/flows/agentastic.rs`, `custom.rs`; `busbar-server/tests/busbar_agentastic.rs` | - | Node's vision guess from the model name is not copied beyond the shared name patterns |
| 1.0.80 | `POST /api/oauth/relay` writable only by a local request, `GET` needs the dashboard | present | `busbar-auth/src/lib.rs` `is_local_request`; `busbar-oauth/src/callback.rs` | - | none. The relay keeps 64 entries (Node 200) |
| 1.0.80 | Custom node prefix may not be a built-in name (409 `PREFIX_CONFLICT`); old rows keep loading | different | `busbar-providers/src/aliases.rs` `is_reserved_provider_prefix` covers the new names | - | routing differs: a stored node with prefix `ast` and a connection wins over the built-in here, the built-in wins in Node |
| 1.0.80 | FreePi headers (`x-turn-id`, `x-ad-context: none`, `x-freepi-tool-errors`, per-account `x-freepi-cost-exp`), version 0.6.46, retry on a version 400, 409 returned as is, models and limits, browser sign-in | present | `busbar-executor/src/providers/free_pi.rs`, `free_pi_version.rs`; `busbar-providers/src/free_pi.rs`; `busbar-oauth/src/flows/import_misc_free_pi.rs` | - | sign-in polls send no timezone or locale |
| 1.0.80 | FreePi ads in the chat path: banner per user message, inline every 5th, impression report, `x-freepi-ad-token`, refetch on 403 `ads_required` | different, on purpose | not ported: Node reports impressions for ads nobody sees. Rust shows ads only in the dashboard (`/api/free-pi/ad`) and reports one only after the card was at least half visible in a foreground tab for one second. The creative is read from `headline`, `brand_name`, `image_url`/`icon_url`; only `source: gravity` ads fire a pixel, and `imp_fired` says whether it was fired (Go read `title`, fired any pixel and always claimed it). The Go background prefetch (`/api/free-pi/ad/prefetch`, warm ad cache), which reported ads nobody saw, is removed with its tests (`docs/waivers/freepiads.json`). A 403 `ads_required` is returned with a message to view the ad in the dashboard: no retry, no other account, no cooldown | - | upstream may refuse with `ads_required` until the user views an ad |
| 1.0.80 | FreePi identity: every request to `api.freepi.ai` sends `User-Agent: free-pi-cli/<client version>`; `/ads/next` sends `x-ad-context: none` | present | `busbar-providers/src/free_pi.rs` `USER_AGENT`; `busbar-executor/src/providers/free_pi.rs`; `busbar-api/src/providers/free_pi_ads.rs` | - | none |

### 1.0.79

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.79 | `sarvam/saarika:v2.5` STT on `/v1/audio/transcriptions`: `language` sent as `language_code`, blank language auto-detects | present | `busbar-api/src/media/audio_native.rs` Sarvam branch (`speech-to-text`, `language_code`); `busbar-api/src/media/busbar_audio_test.rs` `sarvam_*` | - | none |
| 1.0.79 | ElevenLabs connection `providerSpecificData.baseUrl` may be a residency host (TTS and Scribe STT) | present | `busbar-api/src/media/audio_native.rs` residency root handling; TTS side `busbar-api/src/media/tts.rs` | - | none |
| 1.0.79 | `/v1/audio/speech` passes an ElevenLabs `output_format` through | present | `busbar-api/src/media/audio_native.rs` `is_native_output_format` | - | none |

### 1.0.78

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.78 | Empty-turn 502 (stream closes with zero usable content) does not lock the account or model | present | `busbar-providers/src/errors.rs` `is_transient_drop`; `busbar-chat/src/fallback.rs` parks and counts nothing for it; `busbar_routing.rs` | - | none |
| 1.0.78 | Gemini/Vertex tool schema keeps properties named `items`, `required`, `properties` | present | `busbar-translator/src/shared/schema.rs` `clean_node`; test `keyword_named_properties_survive_and_union_keywords_do_not_leak` | - | none |
| 1.0.78 | A 429-limited Claude or Codex account unlocks when live usage shows quota is back | present | `busbar-api/src/usage/quota_hooks.rs` `release_rate_limit_locks`, `recover_claude_locks`, `usage_shows_capacity` (fires on any usage read, not only Claude and Codex) | - | none |
| 1.0.78 | Stalled Responses JSON buffering fails over after `RESPONSES_JSON_IDLE_TIMEOUT_MS` (120 s) | present | `busbar-executor/src/stall.rs` `responses_json_idle_timeout` (120 s, `RESPONSES_JSON_IDLE_TIMEOUT_MS`), Codex JSON folding in `busbar-executor/src/providers/codex.rs` | - | none |
| 1.0.78 | Codex: startup and in-stream overloads become real errors (failover), not an empty 200 | present | `busbar-executor/src/codex_bootstrap.rs` † | - | none |
| 1.0.78 | Codex tool schemas drop `uniqueItems` and regex lookarounds | present | `busbar-translator/src/shared/tool_schema.rs` †, `busbar-executor/src/providers/codex.rs` † | - | none |
| 1.0.78 | Proxy: keep-alive sockets capped, request on a stale socket replayed once | present | `busbar-executor/src/executors.rs` `send_request` and `proxy.rs` `Egress::send` replay a dead keep-alive socket once; as Busbar `pool.rs` drops idle sockets after 4 s (`FETCH_KEEPALIVE_TIMEOUT_MS`) | S | none |
| 1.0.78 | TLS curve list defaults to `X25519:P-256:P-384` | present | `busbar-executor/src/pool.rs` `install_tls_curves` (`NINEROUTER_TLS_ECDH_CURVE` overrides) | - | none |
| 1.0.78 | Quota wording `rate_limit_exceeded`, tokens/requests per minute, "exceeded your current quota" backs the account off | different | `busbar-providers/src/errors.rs`, `busbar-chat/src/retry.rs` `retryable_cooldown_sec`. `rate_limit_exceeded` backs off, and a 413 carrying it (Groq tokens per minute) moves to the next account. A 429 that names its wait (`Retry-After`, Google `retryDelay`) parks for that wait. A "quota exceeded" 429 that names a per-minute or per-second limit backs off (2 s, 4 s, ...). Without a named wait or window, "quota exceeded" and "insufficient credit" wording parks 1 h: pinned by Go-ported tests | - | a 429 that says "quota exceeded" and names neither a wait nor a per-minute limit parks for 1 h where Busbar backs off |
| 1.0.78 | Zed: PKCS#1 keys not mistaken for tokens (16+ printable ASCII after the v1.5 fallback) | present | `busbar-oauth/src/flows/pkce_zed.rs` `decrypt_token`, `plausible_token` | - | none |

### 1.0.77 to 1.0.73

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.77 | Claude Code passthrough only when User-Agent says `claude-cli` or `claude-code` (not `x-app: cli` alone) | present (stricter) | `busbar-chat/src/lanes/claude_beta.rs` `detect_claude_code_request`: needs `X-App: cli` and a `claude-cli/<v> (external, <entrypoint>)` UA, plus beta or billing header. `x-app` alone never matches. A client with the UA but no `x-app` is not detected (Busbar detects it) | - | none for oh-my-pi/pi; a bare `claude-cli` UA without `x-app` is cloaked as non-Claude |
| 1.0.76 | Perch sign-in sets `signup_source: "cli"` after token exchange | present | `busbar-oauth/src/flows/perch.rs:161-171` | - | none |
| 1.0.75 | Perch: `127.0.0.1` loopback callback, token exchange and refresh through `/data-edge` | present | `busbar-oauth/src/flows/perch.rs` (`REDIRECT_URI`, `supabase_url = {app}/data-edge`); `busbar-oauth/src/custom.rs` Perch refresh | - | none |
| 1.0.74 | Perch provider `perch`/`pc/*`, turn tickets, spent promo is an error, event stream to OpenAI SSE | present | `busbar-executor/src/providers/perch.rs` (`TICKET_PATH`, `PROMO_SPENT`), `busbar-providers/src/registry/busbar_data.rs` | - | existing Perch tokens carry over only if the `providerConnections` row is read as is |
| 1.0.74 | Test-suite repairs (mocks, baselines) | not applicable | Busbar tests only | - | none |
| 1.0.73 | Smart combo `routerModel` accepts a comma list or array; next router tried when one gives no decision | present | `busbar-db/src/settings.rs` `parse_router_models`; `busbar-chat/src/smart_router.rs` `resolve_smart_choice`. A key with a model list must be allowed every router in the list | - | none |

### 1.0.72 to 1.0.70

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.72 | Usage charts: browser crash on overview | not applicable | dashboard | - | none |
| 1.0.71 | Antigravity: Gemini 4 Hydrogen tiers, Gemini 4 Neon, 2.33.0 agent identity, per-account `fetchAvailableModels` | present | `busbar-providers/src/provider_models.json` (`ag`, `antigravity`), `antigravity_profile.rs` (2.33.0), `busbar-api/src/providers/models_list.rs` `fetchAvailableModels` | - | none |
| 1.0.71 | Antigravity CONTINUATION hops for `max_tokens` above 64K | present | `busbar-chat/src/lanes/gemini_continuation.rs` † | - | none |
| 1.0.71 | Kiro CreateResponse fallback on 429 `USER_REQUEST_RATE_EXCEEDED`, `NINEROUTER_KIRO_CREATE_RESPONSE` | present | `busbar-executor/src/providers/kiro/createresponse.rs` | - | none |
| 1.0.71 | Kiro identifies as IDE 1.4.154 | present | `busbar-executor/src/providers/kiro.rs` † (string `1.4.154`) | - | none |
| 1.0.71 | OpenDesign Go, DeepRelay, QwenCloud, Synthetic quota trackers | present | `busbar-api/src/usage/live/dispatch.rs`, `usage/live/deepseek.rs`, `providers/usage_eligible.rs` † | - | none |
| 1.0.71 | Codex GPT 6.2 Sol and Astra with `[1m]` variants | present | `busbar-providers/src/provider_models.json` (`codex`, `cx`) | - | none |
| 1.0.71 | ElevenLabs current TTS models, `scribe_v3`, live TTS list with 24 h per-key cache | present | `provider_models.json` (`elevenlabs`), `busbar-api/src/media/voices.rs`, `elevenlabs_models.rs` | - | none |
| 1.0.71 | NVIDIA NIM embedding models and `input_type` | present | `busbar-api/src/media/embeddings.rs`, `ports_smediab/embeddings.rs` | - | none |
| 1.0.71 | Token Saver REA allow prompt toggle | present | `busbar-db/src/settings.rs` `rea_allow_enabled` | - | none |
| 1.0.71 | Cloudflare AI retired models dropped, `clef`, `clef-omni`, `clairic` System One models, result envelope unwrapped | present | `provider_models.json` (`cf`, `cloudflare-ai`), `provider_model_kinds.json`, `busbar-api/src/media/forward.rs` | - | none |
| 1.0.71 | Translator strips `x-anthropic-billing-header` from system text | present | `busbar-chat/src/lanes/claude.rs`, `busbar-executor/src/claude_messages.rs` † | - | none |
| 1.0.71 | Alibaba Token Plan, Kimi, Mistral, Qoder, OpenCode Go, Pi, Proxy Pools upstream notes | present | registry rows in `busbar-providers/src/registry/*_data.rs`; not diffed per provider | - | none |
| 1.0.71 | Usage charts `T` unit, `next`/`node-forge` deps | not applicable | dashboard / Node deps | - | none |
| 1.0.70 | Bedrock and Bedrock-xAI live "Refresh Models" via paginated `GET /inference-profiles`, Bearer and SigV4 | present | `busbar-executor/src/providers/bedrock.rs` `list_inference_profiles`, `bedrock_access` (Bedrock API keys `ABSK…` / `bearerToken` as bearer, chat and validation too); `bedrock-xai` also serves `moonshotai`, `openai`, `zai` | - | none |

### 1.0.69

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.69 | `claude-fable-5-2`, `claude-haiku-5-5` added, `claude-fable-5-1` retired from catalogs (caps and pricing kept) | present | `provider_models.json` (`claude`, `cc`, `gh`, `opencode-zen`); `capabilities_static.json`, `busbar-policy/src/pricing/tables.rs` keep fable-5-1 | - | none |
| 1.0.69 | Auto-track the advertised `claude-cli` version (floor 2.1.322, pin `CLAUDE_CLI_VERSION`) | present | `busbar-chat/src/lanes/claude_version.rs` reads `CLAUDE_CODE_VERSION`, else `CLAUDE_CLI_VERSION`; bundled 2.1.337 | S | none |
| 1.0.69 | List live Claude models over OAuth bearer (`Anthropic-Beta: oauth-2025-04-20`) | present | `busbar-api/src/providers/models_list.rs` (`oauth-2025-04-20`) | - | none |
| 1.0.69 | Gemini 4 Carbon tiers, `gemini-4-*` priced at $2/$10 | present | `provider_models.json` (`ag`, `cmc`), `busbar-policy/src/pricing/tables.rs` | - | none |
| 1.0.69 | CommandCode live catalog from `/provider/v1/models?view=client` | present | `busbar-chat/src/live_catalog/fetch.rs` | - | none |
| 1.0.69 | `thinking_levels` in `/v1/models` and OpenCode effort variants | present | `busbar-chat/src/live_catalog/*`, `busbar-api/src/media/clientconfig/mod.rs` | - | none |
| 1.0.69 | SenseNova International, Synthetic upgrade and quota, ClinePass tracker, MiniMax Code lease usage | present | `registry/known_data.rs` (`token.sensenova.ai`, `api.synthetic.new/openai`), `busbar-api/src/usage/live/minimax.rs`, `busbar-executor/src/mcodelease.rs` | - | none |
| 1.0.69 | Proxy Pools All/Enabled/Disabled filter, Shift+click range | not applicable | dashboard | - | none |
| 1.0.69 | `undici` pin, `engines.node`, no `zstd` advertised without a decoder | not applicable | Node. Rust `reqwest` is built with gzip and brotli only (`busbar-executor/src/pool.rs`) | - | none |
| 1.0.69 | OpenCode: selected proxy through `wreq-js`, free-lane overload 429 retried with backoff, rejected cached session ids dropped | present | `busbar-executor/src/providers/opencode_lane.rs`, `opencode_forward.rs` (Rust has no `wreq-js`; proxy goes through `pool.rs`) | - | none |
| 1.0.69 | Codex and Codex Image: advertise CLI `0.167.1`, native `images/edits`, fall back to `gpt-5.6-terra` when `gpt-6-sol` is rejected | present | `registry/known_data.rs` `CODEX_CLI_VERSION` = 0.180.0 (newer); `busbar-api/src/media/images_codex_wire.rs` `MAIN_MODEL`, `FALLBACK_MODEL`; `images_edits.rs` † | - | none |
| 1.0.69 | Claude: `tool_reference` blocks renamed during tool cloaking | present | `busbar-chat/src/lanes/claude_tools.rs` † | - | none |
| 1.0.69 | Bare `claude-*` routes to Claude OAuth when no Master `anthropic` connection is active | present | `busbar-chat/src/resolution.rs:233-243` (client-scoped through `request_connections`) | - | none |
| 1.0.69 | Catch missed Claude quota resets between auto-ping ticks | present | `busbar-api/src/usage/quota_hooks.rs` `recover_claude_locks` | - | none |
| 1.0.69 | Single framed `[DONE]` in passthrough streams | present | `busbar-executor/src/sse_terminal.rs` † | - | none |
| 1.0.69 | Always emit `tool_result.is_error` for strict Anthropic parsers (Zed) | present | `busbar-executor/src/claude_messages.rs`, `claude_wire.rs` † | - | none |
| 1.0.69 | Strip `~optional` from Antigravity tool schemas | present | `busbar-translator/tests/schema_advanced_parity.rs:471` pins it | - | none |
| 1.0.69 | NVIDIA NIM: drop rejected params, `dropClientMetadata`, 90 s timeout, 15 min degraded cooldown | present, except the timeout | `busbar-executor/src/providers/nvidia.rs` `sanitize_body` drops `client_metadata` and the other rejected params; `busbar-providers/src/errors.rs` gives the 15 min model-scoped cooldown. No 90 s timeout: the common stall limits apply (300 s to the first event, 360 s between chunks) | S | an account that hangs without answering is left after minutes instead of 90 s |
| 1.0.69 | Fal keys validated via `/v1/models`; multipart STT via `undici` `FormData` | present / not applicable | `busbar-api/src/providers/vendor_validate.rs` †; the FormData part is Node only | - | none |
| 1.0.69 | `muse-web` Cookie-Editor JSON normalisation | missing | Busbar `open-sse/executors/` `muse-web`. Rust registers no `muse-web` (`busbar-providers/tests/busbar_providers.rs:142` asserts that on purpose: it needs a real browser) | L | `muse-web` connections stop working |
| 1.0.69 | Xiaomi Token Plan catalog, Qoder disabled entries kept, model type selector, input labels | present / not applicable | `provider_models.json`; dashboard parts n/a | - | none |

### 1.0.68 to 1.0.65

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.68 | Numes provider (338 models, `/api/v1/key` validation, live catalog) | present | `busbar-providers/src/registry/busbar_data.rs:845` | - | none |
| 1.0.67 | Bare-model cross-provider failover (`getBareModelFailoverTargets`) | present | `busbar-chat/src/resolution.rs` `bare_failover`; providers are tried primary first, then by id (Busbar: registry file order); skipped under provider preferences or a pinned `x-connection-id` | - | none |
| 1.0.67 | Per-connection `maxConcurrent` cap (`skipFullAccounts`) | present | `busbar-chat/src/connections.rs` `over_cap`, `account_limit.rs` `InFlight` (held until the answer body is dropped) | - | none |
| 1.0.67 | No account cooldown on mid-stream transport drops (499, terminated, socket hang up, ECONNRESET, UND_ERR_SOCKET) | present | `busbar-chat/src/fallback.rs:825` ("transport failures park nothing"); `busbar-chat/src/lanes/claude_error.rs:16` | - | none |
| 1.0.67 | Per-key `maxBudgetUsd`, `budgetResetPeriod`, `maxRequestsPerMinute` | different | `busbar-db/src/repo/apikey_busbar.rs` `apply_limits` maps them into `limitMicros`, `budgetPeriod`, `rateLimitRPM` and `hardCutoff`; enforced by `busbar-chat/src/budget_gate.rs` and `busbar-auth/src/middleware/ratelimit`. Differences: Busbar day and month start at UTC (`keyLimits.js` `periodStart`), Rust uses the server's local midnight (`busbar-policy/src/budget.rs` `resolve_window`); error `code` `key_budget_exceeded` / `key_rate_limit_exceeded` vs Go's; Busbar RPM is a sliding 60 s window; budget `0` is refused with 403 (`busbar-auth/src/lib.rs:565`) | S | day boundary shifts by the UTC offset; clients matching the old error codes break; a key with `maxBudgetUsd: 0` is rejected |
| 1.0.67 | Endpoint page per-key model/combo access (`provider/*`), endpoint scopes, budget/RPM, client email; `access`, `allowedEndpoints`, `clientEmail`, `limits` on the keys API | present | `busbar-api/src/admin/keys.rs`, `keys_support.rs` (Busbar validators and error strings); `web/src/components/keys/*`, `ApiKeyCreateModal.svelte`; `busbar-server/tests/busbar_keys.rs`. Writing `access` also clears the native model list; glob/deny patterns stay native and Busbar cannot read them. A non-string `clientEmail` or non-object `limits` is a 400 (Busbar clears) | - | rows report effective limits; a weekly or warn-only budget is native only |
| 1.0.67 | Logs: Copy as cURL, Timeline links to `requestDetails` | present | `web/src/components/logs/` (`curlSnippet.ts` also redacts credential-named members and `sk-` strings; `TimelineTab.svelte` opens the stored request) | - | none |
| 1.0.67 | Client-owned connection filter (`ownerKeyId`, `clientActive`) | present | `busbar-db/src/repo/apikey_busbar.rs` `client_scope`; `busbar-chat/src/resolution.rs` `request_connections`; `busbar-chat/src/model_list.rs:59` (`disabledModels:<key id>`) | - | none |
| 1.0.66 | CrowLLM provider | present | `registry/busbar_data.rs` | - | none |
| 1.0.65 | Non-streaming JSON fallback when upstream answers `application/json` to a stream request | present | `busbar-executor/src/executors.rs` buffered path † | - | none |
| 1.0.65 | Model probe: 502 `Unexpected non-whitespace character after JSON` | not applicable | JS `JSON.parse` on a multi-document body; Rust reads the verdict from the payload (`busbar-api/src/media/tools_model_probe.rs`) | - | none |
| 1.0.65 | Azure over an HTTP proxy: no single-curve `X25519` on `ProxyAgent` | present | `busbar-executor/src/pool.rs` curve list includes P-256 | - | none |
| 1.0.65 | `proxyFetch`: stop reusing dead keep-alive sockets (NVIDIA/Cloudflare 249 s hang) | present | see 1.0.78 proxy row | S | none |
| 1.0.65 | Proxy pool candidate rotation, proxy log buffer | present | rotation: `busbar-chat/src/proxy_pool.rs`, `proxy_walk.rs`. Proxy log: `busbar-executor/src/proxy_log.rs`, Logs, Proxy tab | - | none |
| 1.0.65 | DeepSeek thinking budgets on compat nodes, OpenAI tool-result turns keep intent | present | `busbar-translator/src/thinking.rs` † | - | none |
| 1.0.65 | Translator keeps all Gemini tool results, concrete MIME for remote Gemini images | present | `busbar-translator/src/gemini/*` †, `busbar-chat/src/image_inline.rs` † | - | none |
| 1.0.65 | Claude cache markers kept for DashScope targets | present | `busbar-translator/src/claude/request.rs:535` `collapse_text_blocks` keeps `cache_control`; `registry/config.rs:109` `preserve_cache_control` | - | none |
| 1.0.65 | OpenCode Go endpoint and Claude reasoning, OpenCode free tier `terminal` tool alias | present | OpenCode Go: `opencode_lane.rs` †. The `terminal` alias: `busbar-translator` `alias_terminal_tools`, applied by `opencode_gate_shape.rs` on the free gate | S | none |
| 1.0.65 | Codex Image GPT Image 2.6, upstream tool failures, native OAuth generation | present | `images_codex_wire.rs` (list holds `gpt-image-2.6-flare`) | - | none |
| 1.0.65 | CommandCode data bridge at CLI 1.88.5, auto-import | present | `busbar-executor/src/providers/commandcode.rs` † | - | none |
| 1.0.65 | CodeBuddy-intl keeps client system prompts, sanitises CLI identity | present | `busbar-executor/src/providers/codebuddy.rs` † | - | none |
| 1.0.65 | Kiro: no regions spliced into service hostnames | present | `busbar-executor/src/providers/kiro/*` † | - | none |
| 1.0.65 | Dedupe drops `tool_reference` blocks naming stripped tools (z.ai 400) | present | `busbar-translator/src/shared/tool_dedupe.rs` | - | none |
| 1.0.65 | Antigravity separate Gemini 4 Argon quota | present | `busbar-api/src/usage/live/antigravity.rs` | - | none |
| 1.0.65 | TTS lists public voices without self-fetch auth, SenseNova flash and `glm-5.3` models | present | `busbar-api/src/media/voices.rs`; `provider_models.json` (`sensenova-intl`) | - | none |
| 1.0.65 | Runtime, CLI launcher, tray, deepseek PoW worker file, Add All Active Models | not applicable | Node packaging and CLI; Rust ships one binary | - | none |

### 1.0.63 to 1.0.59

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.63 | Bedrock and Bedrock-xAI run `normalizeClaudePassthrough` (empty thinking blocks stripped, 400 "each thinking block must contain non-whitespace thinking") | present | `providers/bedrock.rs` `normalize_claude_client_body` (Claude clients on the Claude wire) | - | none |
| 1.0.62 | Request logs from Claude-format clients store canonical token counts and cost | present | `busbar-chat/src/usage_log.rs` writes `usage.prompt_tokens` after translation | - | none |
| 1.0.61 | SystemOne (`jev-*`), image, TTS, STT, embedding, video, web search, web fetch requests logged to `requestDetails` with preview | present | `busbar-api/src/media/meter.rs`: one usage row, detail row (chat's privacy switch, sizes instead of base64) and cost per call, success or failure, through chat's logger; `busbar-server/tests/busbar_media_usage.rs`. Cost is token pricing only: neither Go nor Busbar price images, seconds or characters, so those cost 0. Tag and model budgets count media spend but are not checked before a media call (the key budget is) | - | none |
| 1.0.61 | `GET /v1/videos/{id}` asks the provider for the job (`handleVideoGet`); create answers `x-9router-connection-id` | present | `busbar-api/src/media/video.rs` `video_get`. Differs from Go, which answers a "completed" stub. Without `x-connection-id` an account that answers 404 is followed by the next one (Busbar asks one) | - | none |
| 1.0.61 | Per-request cost in the Requests table and drawer | present | `usage_log.rs` `cost`, `RequestDetailListRow.cost` (`busbar-db/src/usage/write.rs`) | - | none |
| 1.0.61 | `/v1/models` stops treating non-client keys (`clientEmail: null`) as client keys | present | `apikey_busbar.rs` `client_scope` needs a non-empty `clientEmail` | - | none |
| 1.0.60 | `ws` externalised so `cc/transcribe` frames are not corrupted | not applicable | Next.js bundling | - | none |
| 1.0.59 | `cc/transcribe` and `claude/transcribe`: Claude Code OAuth voice dictation over `voice_stream` WebSocket, 16 kHz PCM16, token refresh, 20 languages, `json`/`text`/`verbose_json` | missing | Busbar `open-sse/handlers/sttCore.js`. Rust `busbar-api/src/media/stt.rs` handles Codex (`cx/transcribe`), Antigravity, Gemini only | M | `cc/transcribe` requests get "model not found" |

### 1.0.58 and the Unreleased block

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.58 | Runcrate, Nace Drex, Ollama local embeddings/TTS, CommandCode Kimi K3.1 Pro, Codex GPT-6.1 Terra, MiniMax desktop lease | present | `registry/busbar_data.rs`, `provider_models.json`, `busbar-executor/src/mcodelease.rs`, `busbar-api/src/media/embeddings.rs` | - | none |
| 1.0.58 | OpenCode free-tier TLS hello, stable sessions, fingerprint normalisation, lazy-runtime recovery | present / not applicable | `opencode_lane.rs`, `opencode_forward.rs`; lazy runtime install is Node only | - | none |
| 1.0.58 | Claude adaptive thinking, GPT max effort, Gemini schemas, native Claude Headroom document preservation, non-streaming SSE errors | present | `busbar-executor/src/claude_messages.rs`, `busbar-translator/src/thinking.rs`, `busbar-executor/src/sse_error.rs`; Headroom document preservation not traced | - | none |
| 1.0.58 | CodeBuddy and CommandCode headers, DeepSeek proof-of-work, Pi model limits | present | `providers/codebuddy.rs`, `commandcode.rs`, `deepseek_web*.rs` | - | none |
| 1.0.58 | Busbar client isolation, proxy replay, protected tool output, pricing, Responses output-token floors preserved | present | isolation: `apikey_busbar.rs`; Responses floor: `responses_body.rs`; Chat floor of 16 and `max_tokens` rename for gpt-5+ and o-series: `openai_normalize.rs` | S | none |
| Unreleased | Codex Image driven by `gpt-6-sol`, `cx/gpt-6-sol-image` | present | `images_codex_wire.rs:11` `MAIN_MODEL`; `images_codex_test.rs:423` | - | none |
| Unreleased | `*gpt-6*image*` capability pattern ahead of `gpt-6` | present | `busbar-providers/src/capabilities_patterns.json` (order checked) | - | none |

### 1.0.55 to 1.0.57 (from git log, not in `CHANGELOG.md`)

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.55 | OrcaRouter free tier with live `/v1/models` catalog | present | `busbar-providers/src/models_list.rs:29`, `registry/meta_data.rs:3865` | - | none |
| 1.0.56 | Model probe output cap clamped to the provider minimum | present | same floor as `responses_body.rs:47` applies to probes † | - | none |
| 1.0.57 | Responses output-token floor at the provider boundary | present | `busbar-executor/src/responses_body.rs:47` | - | none |

## 2. Settings parity gaps

| Setting | Busbar 1 behavior | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| `claudeClassifierCompat` (`off`/`auto`/`always`) | answers Claude Code's auto-mode security classifier (`<block>no</block>` or `<severity>0</severity>`) without calling upstream | present | `busbar-chat/src/classifier_compat.rs`; `busbar-chat/tests/busbar_request_path.rs`. `auto` and `always` do the same, as in Busbar. A streaming request gets an event stream (Busbar answers JSON). Set through `/api/settings`: the dashboard has no switch | - | none |
| `customPromptEnabled`, `customPrompt` | appends a user prompt to the system message in all wire shapes | present | `busbar-chat/src/token_saver.rs` `saver_settings` adds it after `systemPromptSuffix`, also from a client key's own settings. As with the system prompt, a combo's own prompt replaces it and the token saver bypass header skips it. The dashboard edits only the system prompt | - | none |
| `dnsToolEnabled` | per-tool MITM DNS flag, re-applied on start (`restoreToolDNS`) | not applicable (yet) | The Rust server never starts the MITM proxy itself (Busbar restores DNS only after auto-starting it), so restoring `/etc/hosts` entries would point tools at nothing. `mitm` forwards to the configured port | S | a user of `mitmEnabled` runs `busbar mitm enable` himself |
| `headroomCompressUserMessages` | Headroom `config.compress_user_messages = true` | present | `busbar-tokensaver/src/headroom_client.rs`. Sent to an external proxy only (`headroomEngine: external`); the built-in engine ignores it. The dashboard has no switch | - | a database from Busbar 1 has no `headroomEngine`, so it uses the built-in engine until `external` is chosen |
| `observabilityMaxRecords`, `observabilityBatchSize`, `observabilityFlushIntervalMs`, `observabilityMaxJsonSize` (+ `enableObservability`) | request-detail on or off (default **off**), row cap 1000, batch 20, flush 5 s, each of four JSON fields cut to 5 KB | present | `busbar-db/src/settings.rs` `request_details` (same defaults for every database; `ENABLE_REQUEST_LOGS` wins over the setting), `busbar-db/src/usage/details.rs`. Retention by age (`retentionDays`) still applies | - | none |
| `pxpipeEnabled`, `pxpipeAutoInstall`, `pxpipeMinChars`, `pxpipeTimeoutMs` | renders bulky Claude context as PNG through the npm `pxpipe-proxy` library | missing | Busbar `open-sse/rtk/pxpipe.js`, `src/lib/pxpipe/*`, `/api/pxpipe/*`. No Rust image renderer; the library is Node | L (or decide not to port) | only if enabled: requests go out uncompressed; the four keys survive in `raw` settings |
| `quotaVisibility` | hidden quota rows, stored in settings, read by the dashboard | present | settings keep unknown keys in `SettingsData.raw`; `web/src/components/quota/visibility.ts`, `QuotaTrackerView.svelte:147` | - | none |
| `samlAttributeEmail`, `samlAttributeName` | custom SAML attribute for email and name, then a fallback list of common claims | present | `busbar-auth/src/sso/saml.rs`: both keys (Go `samlEmailAttribute` wins if set), claim lists, audience may be the SP entity ID, blank `samlIssuer` is `urn:9router:sp`, `settings.baseUrl` pins the origin. Still different: without `settings.baseUrl` or `BASE_URL` SAML login is refused (Busbar trusts `Host`); an assertion with no email claim and no NameID is refused; a signed assertion in an unsigned Response is accepted | - | SAML-only install with neither base URL set cannot sign in |
| `serverPort` | listen port (default 20128), saved to `port.json` in the data dir, used on next start | present | `busbar-core/src/config.rs` and `busbar-server/src/cli.rs`; `-p`/`--port`, `-H`/`--host`, `--save-port` work before the command. First-start import from `~/.9router` is also implemented | - | none |
| `tunnelProvider` | default `cloudflare`, never read | not applicable | Busbar `src/lib/db/repos/settingsRepo.js:14` is the only hit. Rust tunnels: `busbar-api/src/system/tunnel/cloudflare.rs`, `tailscale.rs` | - | none |
| `webFetchFallbackProvider`, `webSearchFallbackProvider` | provider that runs the intercepted web tool call | present | `busbar-chat/src/web_intercept.rs` `run_fetch`, under the caller's key rules | - | none |
| `webSearchRouteModel` | sends a request carrying a native web-search tool to this model | present | `busbar-chat/src/web_intercept.rs` `route_model`; a key that may not call the routed model keeps its own | - | none |

## 3. Behaviours not in the changelog bullets

| Behaviour | Busbar 1 | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| Bare-model failover | `getBareModelFailoverTargets` over every active provider that lists the id | present | see 1.0.67 row | - | none |
| `maxConcurrent` per connection | skips accounts at their cap when a sibling has room, counts in-flight per account | present; a full pool waits in a short queue, then 429 (Node serves over the cap) | see 1.0.67 row | - | none |
| Native web search and fetch interception | `web_search*` and `web_fetch*` server tools become function tools `9router_web_search`/`9router_web_fetch`; the call is run through the gateway's own search and fetch, response rewritten to `server_tool_use` + result blocks, with Anthropic's URL rules (prior context, allowed and blocked domains, `max_uses`, 250 chars) | different | `busbar-chat/src/web_intercept.rs`, streaming and not (a streaming client gets the finished reply re-framed as SSE; Busbar answers it with JSON). A tool is converted only while its fallback provider is set (Busbar converts and then answers "disabled"). Claude and Chat clients; Responses clients keep their native tools | - | Claude Code web search and fetch tools return nothing or a tool call the client cannot answer on non-Anthropic upstreams |
| Claude extra usage | `blockExtraUsage` (default on): a Claude OAuth connection whose usage shows `extraUsage.queued` is parked until the session window resets (5 min fallback), unless `blockExtraUsage: false` | present | `busbar-api/src/usage/quota_hooks.rs` (on every usage read and after each served request), `busbar-db/src/repo/accounts.rs` `sync_claude_extra_usage`, `claude_extra_usage_park`, dashboard toggle and credits row. A failed or unreadable usage read changes nothing: an unparked account keeps serving (as Busbar). Differences: the request-time check runs in the background (60 s usage cache, Busbar 5 min); `ignoreRateLimit` and force-fallback do not lift the park; dashboard connection tests can still use a parked account | - | none |
| Empty-turn handling | probe of the stream before bytes go out (128 KB, 12 s), combo falls through on a stream that ends with no content frame | present | probe: `busbar-executor/src/peek.rs`; no park: see 1.0.78 | - | none |
| Thinking-signature recovery | on 400 `Invalid signature in thinking block` strip historical thinking outside the active tool chain and retry once | present | `busbar-chat/src/lanes/thinking_signature.rs`, called from `service.rs` `dial_connection_inner`. Blocks whose signature is malformed are still dropped before sending (`busbar-translator/src/claude/sanitize.rs`). Only for Claude, Anthropic and Anthropic-compatible connections | - | none |
| Upstream rate-limit parking | exact `resetsAt` capped at 30 min (Antigravity uncapped); 401, 402, 403, 404 park 2 min; quota wording uses backoff | different | A 404 now locks only the model and tries the next account (Antigravity keeps returning it). A 500 locks nothing (pinned Go test). Reset ceiling 2 h, 402 24 h up to 31 d and quota words 1 h stay: pinned by Go-ported tests. A usage read that shows capacity releases a 429 or 402 park early, for providers whose usage can be read; for a 402, credit in any one wallet is enough | - | accounts stay parked far longer after a 402 or a long reset header |
| Model capability probe and evidence | per-capability probe (text, vision, tools, structuredOutput, reasoning), `modelCapabilityEvidence` table, `/api/models/capabilities`, `/api/models/test-batch` with auto-hide of chosen classes, cancel, one run per connection | present | `busbar-api/src/providers/{model_tools,capability_probe}.rs`, `busbar-db/src/repo/capability_evidence.rs`; UI: `web/src/components/connections/ModelBatchTestPanel.svelte`. Differs: the test probe goes through the gateway pinned to the connection, so a steer or model assignment on that account can move it to another; a batch accepts any visible chat model id, not only catalogued ones; hidden models are filed under the alias the dashboard reads | - | none |
| Connection group test, availability, pricing editor, provider filters | `/api/providers/test-batch`, `/api/models/availability`, pricing modal on `/api/pricing`, category/media/model/display-mode filters with URL sync | present | `busbar-api/src/providers/model_tools.rs`; `web/src/components/{connections/ProvidersOverviewGrid,connections/ConnectionBatchTestModal,models/PricingEditorModal}.svelte`, `providerFiltering.ts`. Differs: the free group is free and free-tier providers whatever their auth type; no status code or diagnosis per row; availability has no clear-cooldown POST and no dashboard badge | - | none |
| Activity log | `activityLog` table; `auth.login`, `auth.login_failed`, `account.cooldown`, `request.error`, settings and key changes; `/api/usage/activity` | present | `busbar-db/src/usage/activity.rs`, `busbar-api/src/usage/logs.rs`; rows for keys, combos, connections, proxy pools, settings, logins, cooldowns, failed requests. OAuth sign-ins that add a connection and client accounts are not logged; the actor is always `master`, `system` or `unknown` | - | none |
| Request timeline and proxy log | `/api/usage/request-timeline` reads `usageHistory.meta.ms/ttft`; `/api/usage/proxy-logs` reads an in-memory proxy attempt ring | present | `busbar-api/src/usage/logs.rs`, `busbar-executor/src/proxy_log.rs`. `Egress` sends record every physical attempt; an executor with its own client gets one row per upstream attempt. Both carry `connectionId`. Media handlers and quota or probe calls with their own client are not recorded | S | proxy log covers chat traffic only for own-client sends |
| Logs page | `/dashboard/console-log{,/requests,/timeline,/activity,/proxy}` | present | `web/src/components/logs/`; the request log stores messages and reply text only, so the Provider request/response tabs fill only from rows Busbar wrote | - | none |
| Other Busbar routes without a Busbar 2 twin | `/api/usage/{activity,errors,history,logs,request-log,request-log/[id],request-logs}` | present | `busbar-api/src/usage/logs.rs`; dashboard session or CLI token only, never an API key | - | none |
| Gateway-wide API-key access | Node accepts any unrestricted API key on `/v1/usage`, `/v1/files` and `/v1/batches`; Busbar 2 does not run batches and answers 501 there, and refuses API keys on gateway-wide usage, files, Headroom, MCP, CLI tool-status and model-catalog-sync routes | intended difference | `busbar-auth/src/key_routes.rs` `is_operator_route`; gateway-wide routes require dashboard or CLI authorization, preventing one key from reading shared usage or other callers' files | - | API keys cannot use these gateway-wide routes |
| Client sessions | `role` in the session cookie, client login by API key, signup with the master password, `/api/auth/status` role fields, client route and page gate, one lockout for all modes | present (stricter) | `busbar-auth/src/client_routes.rs`, `busbar-server/src/pages.rs`, `tests/busbar_client_session.rs`. Differences: the key row is re-read on every request (disable, delete, expiry, rotation end the session) and a password change ends client sessions; no key in the token; a client login does not reset the lockout; signup honours TOTP and the remote default-password block; a client may open only its five pages; SSO-only mode refuses signup and the login page hides client login | - | none |
| Client data (connections, usage, quota, token saver, hidden models, playground) | own rows only, by `ownerKeyId` and key id | present (stricter) | `busbar-auth/src/client_routes.rs` `CLIENT_ROUTES`, `busbar-api/src/{providers/connections,providers/client_rules,usage/client,admin/settings}.rs`, `busbar-server/tests/busbar_client_data.rs`, `web/src/components/client/`. Differences: secrets are masked in every client answer; a client connection is an API key or cookie for a listed hosted provider with a fixed field list (no URL, proxy, local profile or compatible node); the connection test ignores the request body; `headroomUrl` is neither shown nor writable; usage rows carry `apiKeyId` (older rows match on the plaintext key); request details are filtered before paging; the playground runs on the client key under its limits | - | rows written by a Rust build older than `apiKeyId` are not shown to a client |
| Login page, client sidebar, request-error toasts, Busbar name and logo | Email field, Create client account, five-entry sidebar with email chip, toasts from `/api/usage/errors`, name, logo, title and manifest as Busbar | present | `web/src/components/{LoginView,Sidebar,TopBar}.svelte`, `web/src/lib/{brand,requestErrorToast}.ts`, `pages.rs` `branded_asset` | - | a client gets no toasts (Busbar shows every user's errors); TOTP issuer and donate links still retain upstream branding |
| Media request logs | see 1.0.61 | present | see 1.0.61 | - | none |
| Custom model fields | `caps` (vision, audioInput, videoInput, imageOutput, audioOutput, videoOutput, reasoning), `transport` (`gemini-live` for STT), `upstreamModelId` (System One custom models) | present | `busbar-providers/src/custom_caps.rs`, `busbar-chat/src/model_list.rs`, `busbar-api/src/media/stt.rs`, `media/forward_conn.rs` | - | none |
| Usage rows written by Rust | Busbar writes `usageHistory.apiKey` = raw key, `status` default `ok`, `meta` = `{ms, ttft}`; per-key spend is `SUM(cost) WHERE apiKey = <raw key>` (`src/sse/services/keyLimits.js:getKeySpendUsd`); per-key usage views filter `apiKey = ?` | different | `meta` now carries `ms` and `ttft`. `status` stays `success`: no Busbar query filters on status and its UI reads `success` as ok. `apiKey` stays masked (owner's decision) | - | per-key budgets and usage views in Busbar do not count Rust rows |
| Per-key spend reads (budgets, token quotas, `/me/*`, team spend, pruning carryover) | `WHERE apiKey = <raw key>` | different | Rows match on `apiKeyId`. A row without one matches on the raw key, or on the mask only while no other key has that mask (`busbar-db/src/repo/key_ledger.rs`) | - | two keys with one mask: their old id-less masked rows count for neither |
| Headers on forwarded media requests | every header but `Authorization`, `Cookie`, `Proxy-Authorization` | different (stricter) | Allowlist `FORWARDED_HEADERS` in `busbar-api/src/media/forward_conn.rs`; the gateway key and CLI token never travel on | - | a custom header a client relied on is dropped |
| Response and semantic caches | shared by all keys | different (stricter) | Entries are per key id (`busbar-chat/src/service.rs`) | - | fewer hits across keys |
| Connection note in client views; video poll naming another account's provider | note shown; pinned id resolved without scope | different (stricter) | `providers/connections.rs` `view`, `media/video.rs` `poll_provider` | - | none |
| Vertex token cache, per-model bucket with a client session id | keyed by `client_email`; by session id alone | different (stricter) | keyed by a digest of the whole credential; by key id and session id | - | none |

## 4. Open parity work

The items below are confirmed gaps or behavior differences.

1. **Settings**: `pxpipe*` remains unported. `claudeClassifierCompat`, `customPrompt` and `headroomCompressUserMessages` work but have no switch in the dashboard.
2. **Media**: `cc/transcribe` / `claude/transcribe` voice dictation remains missing. Other media usage logging is present.
3. **Web tools**: interception differs from Busbar; the exact request/response behavior and restrictions are in section 3.
4. **Browser-only providers and pxpipe**: `qwen-web`, `muse-web`, `chatgpt-web`, and `pxpipe*` remain unimplemented; the Rust server has no browser driver or PXPipe renderer.
5. **Behavior differences**: budget reset hour, selected error codes, some rate-limit parking and usage rows differ; see the corresponding rows above.
6. **Coverage**: rerun the comparison against future Busbar releases, since the 1.0.80 baseline does not include later changes.

## Local trust and password rules

These notes compare Busbar 2 with the original Node app:

- "This machine" means a loopback peer with no forwarding header and a loopback `Host` and `Origin`. A proxy that rewrites `Host` to a loopback name and adds no header still looks local: set `X-Forwarded-For` on it, or set a password or `INITIAL_PASSWORD` before exposing the gateway.
- `/api/settings/database` takes an owner session, the CLI token or the correct password, also with login switched off. The `x-9r-password` header uses login's lockout counters, is refused in SSO-only mode or with two-factor login on, and refuses the default password from another machine. The Node app also wants a session or the CLI token.
- `POST /api/auth/reset-password` takes the CLI token, or an owner session on this machine (Node also allows a local caller with login switched off).
- `POST /api/setup` works on this machine or with the CLI token.
- From another machine the default password is refused even with `newPassword`.
- Simultaneous logins from one address get at most five verifications (429 for the rest).
- A write whose `Sec-Fetch-Site` or `Origin` shows a foreign page is refused (403) on login, setup and dashboard routes; the CLI token and callers that send no `Origin` are not affected. A plain-HTTP proxy must pass the public `Host` (or `X-Forwarded-Host`).

