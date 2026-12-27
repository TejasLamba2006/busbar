# Busbar parity: what Busbar 1.0.55 to 1.0.80 does that rs-router does not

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

### 1.0.80

Source: `git diff 4d2a8484 f6e48ce8` (the release is merged but newer than the `HEAD` named above).

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.80 | Agentastic provider: registry, aliases, 59 models and limits, bare `agentastic:` ids, Responses executor with CLI headers and retries, OAuth sign-in and refresh, connection test, model list, dashboard | present | `nr-providers/src/agentastic.rs`; `nr-executor/src/providers/agentastic.rs`; `nr-oauth/src/flows/agentastic.rs`, `custom.rs`; `nr-server/tests/busbar_agentastic.rs` | - | Node's vision guess from the model name is not copied beyond the shared name patterns |
| 1.0.80 | `POST /api/oauth/relay` writable only by a local request, `GET` needs the dashboard | present | `nr-auth/src/lib.rs` `is_local_request`; `nr-oauth/src/callback.rs` | - | none. The relay keeps 64 entries (Node 200) |
| 1.0.80 | Custom node prefix may not be a built-in name (409 `PREFIX_CONFLICT`); old rows keep loading | different | `nr-providers/src/aliases.rs` `is_reserved_provider_prefix` covers the new names | - | routing differs: a stored node with prefix `ast` and a connection wins over the built-in here, the built-in wins in Node |
| 1.0.80 | FreePi headers (`x-turn-id`, `x-ad-context: none`, `x-freepi-tool-errors`, per-account `x-freepi-cost-exp`), version 0.6.46, retry on a version 400, 409 returned as is, models and limits, browser sign-in | present | `nr-executor/src/providers/free_pi.rs`, `free_pi_version.rs`; `nr-providers/src/free_pi.rs`; `nr-oauth/src/flows/import_misc_free_pi.rs` | - | sign-in polls send no timezone or locale |
| 1.0.80 | FreePi ads in the chat path: banner per user message, inline every 5th, impression report, `x-freepi-ad-token`, refetch on 403 `ads_required` | different, on purpose | not ported: Node reports impressions for ads nobody sees. Rust shows ads only in the dashboard (`/api/free-pi/ad`) and reports one only after the card was at least half visible in a foreground tab for one second. The creative is read from `headline`, `brand_name`, `image_url`/`icon_url`; only `source: gravity` ads fire a pixel, and `imp_fired` says whether it was fired (Go read `title`, fired any pixel and always claimed it). The Go background prefetch (`/api/free-pi/ad/prefetch`, warm ad cache), which reported ads nobody saw, is removed with its tests (`docs/waivers/freepiads.json`). A 403 `ads_required` is returned with a message to view the ad in the dashboard: no retry, no other account, no cooldown | - | upstream may refuse with `ads_required` until the user views an ad |
| 1.0.80 | FreePi identity: every request to `api.freepi.ai` sends `User-Agent: free-pi-cli/<client version>`; `/ads/next` sends `x-ad-context: none` | present | `nr-providers/src/free_pi.rs` `USER_AGENT`; `nr-executor/src/providers/free_pi.rs`; `nr-api/src/providers/free_pi_ads.rs` | - | none |

### 1.0.79

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.79 | `sarvam/saarika:v2.5` STT on `/v1/audio/transcriptions`: `language` sent as `language_code`, blank language auto-detects | present (uncommitted) | `nr-api/src/media/audio_native.rs` Sarvam branch (`speech-to-text`, `language_code`); `busbar_audio_test.rs` `sarvam_*` | S (commit it) | none once committed |
| 1.0.79 | ElevenLabs connection `providerSpecificData.baseUrl` may be a residency host (TTS and Scribe STT) | present (uncommitted) | `audio_native.rs` residency root handling; TTS side `media/tts.rs:456` | S | none once committed |
| 1.0.79 | `/v1/audio/speech` passes an ElevenLabs `output_format` through | present (uncommitted) | `audio_native.rs` `is_native_output_format` | S | none once committed |

### 1.0.78

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.78 | Empty-turn 502 (stream closes with zero usable content) does not lock the account or model | present | `nr-providers/src/errors.rs` `is_transient_drop`; `nr-chat/src/fallback.rs` parks and counts nothing for it; `busbar_routing.rs` | - | none |
| 1.0.78 | Gemini/Vertex tool schema keeps properties named `items`, `required`, `properties` | present | `nr-translator/src/shared/schema.rs` `clean_node`; test `keyword_named_properties_survive_and_union_keywords_do_not_leak` | - | none |
| 1.0.78 | A 429-limited Claude or Codex account unlocks when live usage shows quota is back | present | `nr-api/src/usage/quota_hooks.rs` `release_rate_limit_locks`, `recover_claude_locks`, `usage_shows_capacity` (fires on any usage read, not only Claude and Codex) | - | none |
| 1.0.78 | Stalled Responses JSON buffering fails over after `RESPONSES_JSON_IDLE_TIMEOUT_MS` (120 s) | present | `nr-executor/src/stall.rs` `responses_json_idle_timeout` (120 s, `RESPONSES_JSON_IDLE_TIMEOUT_MS`), Codex JSON folding in `providers/codex.rs` | - | none |
| 1.0.78 | Codex: startup and in-stream overloads become real errors (failover), not an empty 200 | present | `nr-executor/src/codex_bootstrap.rs` † | - | none |
| 1.0.78 | Codex tool schemas drop `uniqueItems` and regex lookarounds | present | `nr-translator/src/shared/tool_schema.rs` †, `nr-executor/src/providers/codex.rs` † | - | none |
| 1.0.78 | Proxy: keep-alive sockets capped, request on a stale socket replayed once | present | `nr-executor/src/executors.rs` `send_request` and `proxy.rs` `Egress::send` replay a dead keep-alive socket once; as Busbar `pool.rs` drops idle sockets after 4 s (`FETCH_KEEPALIVE_TIMEOUT_MS`) | S | none |
| 1.0.78 | TLS curve list defaults to `X25519:P-256:P-384` | present | `nr-executor/src/pool.rs` `install_tls_curves` (`NINEROUTER_TLS_ECDH_CURVE` overrides) | - | none |
| 1.0.78 | Quota wording `rate_limit_exceeded`, tokens/requests per minute, "exceeded your current quota" backs the account off | different | `rate_limit_exceeded` backs off and a 413 carrying it moves to the next account (not on a 400: pinned Go rule). "exceeded your current quota", "quota exceeded", "insufficient credit" still park 1 h: pinned by Go-ported tests | - | a Groq TPM 413 is not retried on the next account; Gemini/OpenAI quota 429 parks for 1 h where Busbar backs off 2 s, 4 s, ... |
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
| 1.0.70 | Bedrock and Bedrock-xAI live "Refresh Models" via paginated `GET /inference-profiles`, Bearer and SigV4 | present | `nr-executor/src/providers/bedrock.rs` `list_inference_profiles`, `bedrock_access` (Bedrock API keys `ABSK…` / `bearerToken` as bearer, chat and validation too); `bedrock-xai` also serves `moonshotai`, `openai`, `zai` | - | none |

### 1.0.69

| Version | Behaviour | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| 1.0.69 | `claude-fable-5-2`, `claude-haiku-5-5` added, `claude-fable-5-1` retired from catalogs (caps and pricing kept) | present | `provider_models.json` (`claude`, `cc`, `gh`, `opencode-zen`); `capabilities_static.json`, `nr-policy/src/pricing/tables.rs` keep fable-5-1 | - | none |
| 1.0.69 | Auto-track the advertised `claude-cli` version (floor 2.1.322, pin `CLAUDE_CLI_VERSION`) | present | `nr-chat/src/lanes/claude_version.rs` reads `CLAUDE_CODE_VERSION`, else `CLAUDE_CLI_VERSION`; bundled 2.1.337 | S | none |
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
| 1.0.67 | Bare-model cross-provider failover (`getBareModelFailoverTargets`) | present | `nr-chat/src/resolution.rs` `bare_failover`; providers are tried primary first, then by id (Busbar: registry file order); skipped under provider preferences or a pinned `x-connection-id` | - | none |
| 1.0.67 | Per-connection `maxConcurrent` cap (`skipFullAccounts`) | present | `nr-chat/src/connections.rs` `over_cap`, `InFlight` (held until the answer body is dropped) | - | none |
| 1.0.67 | No account cooldown on mid-stream transport drops (499, terminated, socket hang up, ECONNRESET, UND_ERR_SOCKET) | present | `nr-chat/src/fallback.rs:825` ("transport failures park nothing"); `nr-chat/src/lanes/claude_error.rs:16` | - | none |
| 1.0.67 | Per-key `maxBudgetUsd`, `budgetResetPeriod`, `maxRequestsPerMinute` | different | `nr-db/src/repo/apikey_busbar.rs` `apply_limits` maps them into `limitMicros`, `budgetPeriod`, `rateLimitRPM` and `hardCutoff`; enforced by `nr-chat/src/budget_gate.rs` and `nr-auth/src/middleware/ratelimit`. Differences: Busbar day and month start at UTC (`keyLimits.js` `periodStart`), Rust uses the server's local midnight (`nr-policy/src/budget.rs` `resolve_window`); error `code` `key_budget_exceeded` / `key_rate_limit_exceeded` vs Go's; Busbar RPM is a sliding 60 s window; budget `0` is refused with 403 (`nr-auth/src/lib.rs:565`) | S | day boundary shifts by the UTC offset; clients matching the old error codes break; a key with `maxBudgetUsd: 0` is rejected |
| 1.0.67 | Endpoint page per-key model/combo access (`provider/*`), endpoint scopes, budget/RPM, client email; `access`, `allowedEndpoints`, `clientEmail`, `limits` on the keys API | present | `nr-api/src/admin/keys.rs`, `keys_support.rs` (Busbar validators and error strings); `web/src/components/keys/*`, `ApiKeyCreateModal.svelte`; `nr-server/tests/busbar_keys.rs`. Writing `access` also clears the native model list; glob/deny patterns stay native and Busbar cannot read them. A non-string `clientEmail` or non-object `limits` is a 400 (Busbar clears) | - | rows report effective limits; a weekly or warn-only budget is native only |
| 1.0.67 | Logs: Copy as cURL, Timeline links to `requestDetails` | present | `web/src/components/logs/` (`curlSnippet.ts` also redacts credential-named members and `sk-` strings; `TimelineTab.svelte` opens the stored request) | - | none |
| 1.0.67 | Client-owned connection filter (`ownerKeyId`, `clientActive`) | present | `nr-db/src/repo/apikey_busbar.rs` `client_scope`; `nr-chat/src/resolution.rs` `request_connections`; `nr-chat/src/model_list.rs:59` (`disabledModels:<key id>`) | - | none |
| 1.0.66 | CrowLLM provider | present | `registry/busbar_data.rs` | - | none |
| 1.0.65 | Non-streaming JSON fallback when upstream answers `application/json` to a stream request | present | `nr-executor/src/executors.rs` buffered path † | - | none |
| 1.0.65 | Model probe: 502 `Unexpected non-whitespace character after JSON` | not applicable | JS `JSON.parse` on a multi-document body; Rust reads the verdict from the payload (`nr-api/src/media/tools_model_probe.rs`) | - | none |
| 1.0.65 | Azure over an HTTP proxy: no single-curve `X25519` on `ProxyAgent` | present | `nr-executor/src/pool.rs` curve list includes P-256 | - | none |
| 1.0.65 | `proxyFetch`: stop reusing dead keep-alive sockets (NVIDIA/Cloudflare 249 s hang) | present | see 1.0.78 proxy row | S | none |
| 1.0.65 | Proxy pool candidate rotation, proxy log buffer | present | rotation: `nr-chat/src/proxy_pool.rs`, `proxy_walk.rs`. Proxy log: `nr-executor/src/proxy_log.rs`, Logs, Proxy tab | - | none |
| 1.0.65 | DeepSeek thinking budgets on compat nodes, OpenAI tool-result turns keep intent | present | `nr-translator/src/thinking.rs` † | - | none |
| 1.0.65 | Translator keeps all Gemini tool results, concrete MIME for remote Gemini images | present | `nr-translator/src/gemini/*` †, `nr-chat/src/image_inline.rs` † | - | none |
| 1.0.65 | Claude cache markers kept for DashScope targets | present | `nr-translator/src/claude/request.rs:535` `collapse_text_blocks` keeps `cache_control`; `registry/config.rs:109` `preserve_cache_control` | - | none |
| 1.0.65 | OpenCode Go endpoint and Claude reasoning, OpenCode free tier `terminal` tool alias | present | OpenCode Go: `opencode_lane.rs` †. The `terminal` alias: `nr-translator` `alias_terminal_tools`, applied by `opencode_gate_shape.rs` on the free gate | S | none |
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
| 1.0.63 | Bedrock and Bedrock-xAI run `normalizeClaudePassthrough` (empty thinking blocks stripped, 400 "each thinking block must contain non-whitespace thinking") | present | `providers/bedrock.rs` `normalize_claude_client_body` (Claude clients on the Claude wire) | - | none |
| 1.0.62 | Request logs from Claude-format clients store canonical token counts and cost | present | `nr-chat/src/usage_log.rs` writes `usage.prompt_tokens` after translation | - | none |
| 1.0.61 | SystemOne (`jev-*`), image, TTS, STT, embedding, video, web search, web fetch requests logged to `requestDetails` with preview | present | `nr-api/src/media/meter.rs`: one usage row, detail row (chat's privacy switch, sizes instead of base64) and cost per call, success or failure, through chat's logger; `nr-server/tests/busbar_media_usage.rs`. Cost is token pricing only: neither Go nor Busbar price images, seconds or characters, so those cost 0. Tag and model budgets count media spend but are not checked before a media call (the key budget is) | - | none |
| 1.0.61 | `GET /v1/videos/{id}` asks the provider for the job (`handleVideoGet`); create answers `x-9router-connection-id` | present | `nr-api/src/media/video.rs` `video_get`. Differs from Go, which answers a "completed" stub. Without `x-connection-id` an account that answers 404 is followed by the next one (Busbar asks one) | - | none |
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
| 1.0.58 | Busbar client isolation, proxy replay, protected tool output, pricing, Responses output-token floors preserved | present | isolation: `apikey_busbar.rs`; Responses floor: `responses_body.rs`; Chat floor of 16 and `max_tokens` rename for gpt-5+ and o-series: `openai_normalize.rs` | S | none |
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
| `dnsToolEnabled` | per-tool MITM DNS flag, re-applied on start (`restoreToolDNS`) | not applicable (yet) | The Rust server never starts the MITM proxy itself (Busbar restores DNS only after auto-starting it), so restoring `/etc/hosts` entries would point tools at nothing. `mitm` forwards to the configured port | S | a user of `mitmEnabled` runs `busbar mitm enable` himself |
| `headroomCompressUserMessages` | Headroom `config.compress_user_messages = true` | missing | Busbar `open-sse/rtk/headroom.js:379`; Rust `nr-tokensaver/src/headroom_client.rs:246` sends `{"mode":"lossy_inline"}` only | S | user messages are no longer compressed; larger prompts |
| `observabilityMaxRecords`, `observabilityBatchSize`, `observabilityFlushIntervalMs`, `observabilityMaxJsonSize` (+ `enableObservability`) | request-detail on or off (default **off**), row cap 1000, batch 20, flush 5 s, each of four JSON fields cut to 5 KB | present; different for non-Busbar databases | `nr-db/src/settings.rs` `request_details`, `nr-db/src/usage/details.rs`. A database with `_meta.backupSchemaVersion` (Busbar's stamp) takes Busbar's defaults and `ENABLE_REQUEST_LOGS`; any other keeps storing every detail uncapped unless it sets the keys. A 9Router Node database also carries the stamp. Retention by age (`retentionDays`) still applies | - | a Busbar settings export imported into a fresh database carries no stamp, so logging stays on unless the export says otherwise |
| `pxpipeEnabled`, `pxpipeAutoInstall`, `pxpipeMinChars`, `pxpipeTimeoutMs` | renders bulky Claude context as PNG through the npm `pxpipe-proxy` library | missing | Busbar `open-sse/rtk/pxpipe.js`, `src/lib/pxpipe/*`, `/api/pxpipe/*`. No Rust image renderer; the library is Node | L (or decide not to port) | only if enabled: requests go out uncompressed; the four keys survive in `raw` settings |
| `quotaVisibility` | hidden quota rows, stored in settings, read by the dashboard | present | settings keep unknown keys in `SettingsData.raw`; `web/src/components/quota/visibility.ts`, `QuotaTrackerView.svelte:147` | - | none |
| `samlAttributeEmail`, `samlAttributeName` | custom SAML attribute for email and name, then a fallback list of common claims | present | `nr-auth/src/sso/saml.rs`: both keys (Go `samlEmailAttribute` wins if set), claim lists, audience may be the SP entity ID, blank `samlIssuer` is `urn:9router:sp`, `settings.baseUrl` pins the origin. Still different: without `settings.baseUrl` or `BASE_URL` SAML login is refused (Busbar trusts `Host`); an assertion with no email claim and no NameID is refused; a signed assertion in an unsigned Response is accepted | - | SAML-only install with neither base URL set cannot sign in |
| `serverPort` | listen port (default 20128), saved to `port.json` in the data dir, used on next start | present | As Busbar (program name `busbar` or `BUSBAR_RUNTIME`): default 20128, `~/.busbar`, `port.json` read by `nr-core/src/config.rs`, written when `/api/settings` saves `serverPort`; `-p`, `--save-port`, `-H` work. Not ported: the one-time copy of `~/.9router` into `~/.busbar` | - | a user who only ever ran 9router starts with an empty `~/.busbar` |
| `tunnelProvider` | default `cloudflare`, never read | not applicable | Busbar `src/lib/db/repos/settingsRepo.js:14` is the only hit. Rust tunnels: `nr-api/src/system/tunnel/cloudflare.rs`, `tailscale.rs` | - | none |
| `webFetchFallbackProvider`, `webSearchFallbackProvider` | provider that runs the intercepted web tool call | present | `web_intercept.rs` `run_fetch`, under the caller's key rules | - | none |
| `webSearchRouteModel` | sends a request carrying a native web-search tool to this model | present | `web_intercept.rs` `route_model`; a key that may not call the routed model keeps its own | - | none |

## 3. Behaviours not in the changelog bullets

| Behaviour | Busbar | Verdict | Evidence | Effort | Risk when switching |
|---|---|---|---|---|---|
| Bare-model failover | `getBareModelFailoverTargets` over every active provider that lists the id | present | see 1.0.67 row | - | none |
| `maxConcurrent` per connection | skips accounts at their cap when a sibling has room, counts in-flight per account | present | see 1.0.67 row | - | none |
| Native web search and fetch interception | `web_search*` and `web_fetch*` server tools become function tools `9router_web_search`/`9router_web_fetch`; the call is run through the gateway's own search and fetch, response rewritten to `server_tool_use` + result blocks, with Anthropic's URL rules (prior context, allowed and blocked domains, `max_uses`, 250 chars) | different | `nr-chat/src/web_intercept.rs`, streaming and not (a streaming client gets the finished reply re-framed as SSE; Busbar answers it with JSON). A tool is converted only while its fallback provider is set (Busbar converts and then answers "disabled"). Claude and Chat clients; Responses clients keep their native tools | - | Claude Code web search and fetch tools return nothing or a tool call the client cannot answer on non-Anthropic upstreams |
| Claude extra usage | `blockExtraUsage` (default on): a Claude OAuth connection whose usage shows `extraUsage.queued` is parked until the session window resets (5 min fallback), unless `blockExtraUsage: false` | present | `nr-api/src/usage/quota_hooks.rs` (on every usage read and after each served request), `nr-db/src/repo/accounts.rs` `sync_claude_extra_usage`, `claude_extra_usage_park`, dashboard toggle and credits row. A failed or unreadable usage read changes nothing: an unparked account keeps serving (as Busbar). Differences: the request-time check runs in the background (60 s usage cache, Busbar 5 min); `ignoreRateLimit` and force-fallback do not lift the park; dashboard connection tests can still use a parked account | - | none |
| Empty-turn handling | probe of the stream before bytes go out (128 KB, 12 s), combo falls through on a stream that ends with no content frame | present | probe: `nr-executor/src/peek.rs`; no park: see 1.0.78 | - | none |
| Thinking-signature recovery | on 400 `Invalid signature in thinking block` strip historical thinking outside the active tool chain and retry once | different | Busbar `open-sse/utils/thinkingSignatureRecovery.js`. Rust checks signatures before sending and drops invalid blocks (`nr-translator/src/claude/sanitize.rs:106`, `blocks.rs:18`, `signature.rs`); no retry on the 400 | S | a block the structural check accepts but Anthropic rejects (account switch mid-session) fails with the 400 |
| Upstream rate-limit parking | exact `resetsAt` capped at 30 min (Antigravity uncapped); 401, 402, 403, 404 park 2 min; quota wording uses backoff | different | A 404 now locks only the model and tries the next account (Antigravity keeps returning it). A 500 locks nothing (pinned Go test). Reset ceiling 2 h, 402 24 h up to 31 d and quota words 1 h stay: pinned by Go-ported tests | - | accounts stay parked far longer after a 402 or a long reset header |
| Model capability probe and evidence | per-capability probe (text, vision, tools, structuredOutput, reasoning), `modelCapabilityEvidence` table, `/api/models/capabilities`, `/api/models/test-batch` with auto-hide of chosen classes, cancel, one run per connection | present | `nr-api/src/providers/{model_tools,capability_probe}.rs`, `nr-db/src/repo/capability_evidence.rs`; UI: `web/src/components/connections/ModelBatchTestPanel.svelte`. Differs: the test probe goes through the gateway pinned to the connection, so a steer or model assignment on that account can move it to another; a batch accepts any visible chat model id, not only catalogued ones; hidden models are filed under the alias the dashboard reads | - | none |
| Connection group test, availability, pricing editor, provider filters | `/api/providers/test-batch`, `/api/models/availability`, pricing modal on `/api/pricing`, category/media/model/display-mode filters with URL sync | present | `nr-api/src/providers/model_tools.rs`; `web/src/components/{connections/ProvidersOverviewGrid,connections/ConnectionBatchTestModal,models/PricingEditorModal}.svelte`, `providerFiltering.ts`. Differs: the free group is free and free-tier providers whatever their auth type; no status code or diagnosis per row; availability has no clear-cooldown POST and no dashboard badge | - | none |
| Activity log | `activityLog` table; `auth.login`, `auth.login_failed`, `account.cooldown`, `request.error`, settings and key changes; `/api/usage/activity` | present | `nr-db/src/usage/activity.rs`, `nr-api/src/usage/logs.rs`; rows for keys, combos, connections, proxy pools, settings, logins, cooldowns, failed requests. OAuth sign-ins that add a connection and client accounts are not logged; the actor is always `master`, `system` or `unknown` | - | none |
| Request timeline and proxy log | `/api/usage/request-timeline` reads `usageHistory.meta.ms/ttft`; `/api/usage/proxy-logs` reads an in-memory proxy attempt ring | present | `nr-api/src/usage/logs.rs`, `nr-executor/src/proxy_log.rs`. `Egress` sends record every physical attempt; an executor with its own client gets one row per upstream attempt. Both carry `connectionId`. Media handlers and quota or probe calls with their own client are not recorded | S | proxy log covers chat traffic only for own-client sends |
| Logs page | `/dashboard/console-log{,/requests,/timeline,/activity,/proxy}` | present | `web/src/components/logs/`; the request log stores messages and reply text only, so the Provider request/response tabs fill only from rows Busbar wrote | - | none |
| Other Busbar routes without a Rust twin | `/api/usage/{activity,errors,history,logs,request-log,request-log/[id],request-logs}` | present | `nr-api/src/usage/logs.rs`; dashboard session or CLI token only, never an API key | - | none |
| Client sessions | `role` in the session cookie, client login by API key, signup with the master password, `/api/auth/status` role fields, client route and page gate, one lockout for all modes | present (stricter) | `nr-auth/src/client_routes.rs`, `nr-server/src/pages.rs`, `tests/busbar_client_session.rs`. Differences: the key row is re-read on every request (disable, delete, expiry, rotation end the session) and a password change ends client sessions; no key in the token; a client login does not reset the lockout; signup honours TOTP and the remote default-password block; a client may open only its five pages; SSO-only mode refuses signup and the login page hides client login | - | none |
| Client data (connections, usage, quota, token saver, hidden models, playground) | own rows only, by `ownerKeyId` and key id | present (stricter) | `nr-auth/src/client_routes.rs` `CLIENT_ROUTES`, `nr-api/src/{providers/connections,providers/client_rules,usage/client,admin/settings}.rs`, `nr-server/tests/busbar_client_data.rs`, `web/src/components/client/`. Differences: secrets are masked in every client answer; a client connection is an API key or cookie for a listed hosted provider with a fixed field list (no URL, proxy, local profile or compatible node); the connection test ignores the request body; `headroomUrl` is neither shown nor writable; usage rows carry `apiKeyId` (older rows match on the plaintext key); request details are filtered before paging; the playground runs on the client key under its limits | - | rows written by a Rust build older than `apiKeyId` are not shown to a client |
| Login page, client sidebar, request-error toasts, Busbar name and logo | Email field, Create client account, five-entry sidebar with email chip, toasts from `/api/usage/errors`, name, logo, title and manifest as Busbar | present | `web/src/components/{LoginView,Sidebar,TopBar}.svelte`, `web/src/lib/{brand,requestErrorToast}.ts`, `pages.rs` `branded_asset` | - | a client gets no toasts (Busbar shows every user's errors); TOTP issuer, donate links and the update command still say 9router |
| Media request logs | see 1.0.61 | missing | see 1.0.61 | M | see 1.0.61 |
| Custom model fields | `caps` (vision, audioInput, videoInput, imageOutput, audioOutput, videoOutput, reasoning), `transport` (`gemini-live` for STT), `upstreamModelId` (System One custom models) | present | `nr-providers/src/custom_caps.rs`, `nr-chat/src/model_list.rs`, `nr-api/src/media/stt.rs`, `media/forward_conn.rs` | - | none |
| Usage rows written by Rust | Busbar writes `usageHistory.apiKey` = raw key, `status` default `ok`, `meta` = `{ms, ttft}`; per-key spend is `SUM(cost) WHERE apiKey = <raw key>` (`src/sse/services/keyLimits.js:getKeySpendUsd`); per-key usage views filter `apiKey = ?` | different | `meta` now carries `ms` and `ttft`. `status` stays `success`: no Busbar query filters on status and its UI reads `success` as ok. `apiKey` stays masked (owner's decision) | - | per-key budgets and usage views in Busbar do not count Rust rows |
| Per-key spend reads (budgets, token quotas, `/me/*`, team spend, pruning carryover) | `WHERE apiKey = <raw key>` | different | Rows match on `apiKeyId`. A row without one matches on the raw key, or on the mask only while no other key has that mask (`nr-db/src/repo/key_ledger.rs`) | - | two keys with one mask: their old id-less masked rows count for neither |
| Headers on forwarded media requests | every header but `Authorization`, `Cookie`, `Proxy-Authorization` | different (stricter) | Allowlist `FORWARDED_HEADERS` in `nr-api/src/media/forward_conn.rs`; the gateway key and CLI token never travel on | - | a custom header a client relied on is dropped |
| Response and semantic caches | shared by all keys | different (stricter) | Entries are per key id (`nr-chat/src/service.rs`) | - | fewer hits across keys |
| Connection note in client views; video poll naming another account's provider | note shown; pinned id resolved without scope | different (stricter) | `providers/connections.rs` `view`, `media/video.rs` `poll_provider` | - | none |
| Vertex token cache, per-model bucket with a client session id | keyed by `client_email`; by session id alone | different (stricter) | keyed by a digest of the whole credential; by key id and session id | - | none |

## 4. Missing and different rows, worst first, grouped in slices of work

Slices touch separate files, so they can run in parallel. Shared file: `nr-db/src/settings.rs`; land slice 0 first.

**Slice 0, settings fields (`nr-db/src/settings.rs`, `nr-api/src/admin/settings_validate.rs`)**
add typed fields and defaults for `enableObservability` (read), `observabilityMaxRecords`, `observabilityBatchSize`,
`observabilityFlushIntervalMs`, `observabilityMaxJsonSize`, `customPromptEnabled`, `customPrompt`,
`headroomCompressUserMessages`, `claudeClassifierCompat`, `webSearchRouteModel`, `webSearchFallbackProvider`,
`webFetchFallbackProvider`, `serverPort`, `dnsToolEnabled`, `routerModel` as list.

1. **Port** (slice A: `nr-core/src/config.rs`, `nr-server/src/{cli,serve,cmd}.rs`): default 20128, read `serverPort`/`port.json`. Every client breaks otherwise. S.
2. **Request-detail logging on by default** (slice B: `nr-chat/src/usage_log.rs`, `nr-api/src/system/database_maintenance.rs`, `nr-db/src/usage/write.rs`): honour `enableObservability` (default off), `observabilityMaxRecords`, `MaxJsonSize`. Prompts stored that Busbar never stored. M.
3. (done) **Claude extra usage block** (slice C: `nr-api/src/usage/live/claude.rs`, `usage/quota_hooks.rs`, `nr-chat/src/connections.rs`): `blockExtraUsage` default on. Paid overage. M.
4. **Usage rows** (slice B, same files as 2): `status` `ok`, `meta` with `ms` and `ttft`; decide on the key column. Budgets reset on rollback. S to M.
5. (done) **SAML attribute names** (slice D: `nr-auth/src/sso/saml.rs`): read `samlAttributeEmail`, `samlAttributeName`, add the claim fallback list. Lockout. S.
6. **Bare-model failover** (slice E: `nr-chat/src/resolution.rs`, `nr-chat/src/service.rs`, `nr-chat/src/fallback.rs`). M.
7. **`maxConcurrent`** (slice E, `nr-chat/src/connections.rs`). M.
8. **Native web search and fetch interception, `webSearchRouteModel`, fallback providers** (slice F: new `nr-chat/src/web_intercept/*`; one hook in `service.rs` after slice E). L.
9. **Error classification and parking** (slice G: `nr-providers/src/errors.rs`, `nr-chat/src/retry.rs`; `fallback.rs` after slice E): empty-turn 502 parks nothing, `rate_limit_exceeded`, "exceeded your current quota" as backoff, 402 and reset caps, Responses idle timeout 120 s (`nr-executor/src/stall.rs`). S.
10. **Key budget semantics** (slice H: `nr-policy/src/budget.rs`, `nr-chat/src/budget_gate.rs`): UTC day and month, Busbar error codes, sliding RPM. S.
11. **Token-saver and chat settings** (slice I: `nr-chat/src/token_saver.rs`, `nr-tokensaver/src/headroom_client.rs`, `nr-chat/src/smart_router.rs`): `customPrompt`, `headroomCompressUserMessages`, `claudeClassifierCompat`, `routerModel` list. S each.
12. **Media** (slice J: `nr-api/src/media/stt.rs` plus a new `stt_claude.rs`, media request logs in `nr-api/src/media/*`, custom `transport` and `upstreamModelId` in `media/forward.rs`): `cc/transcribe`, log rows for 1.0.61 handlers. M.
13. **Log routes and tables** (slice K: `nr-api/src/usage/*`, `nr-db/src/schema/tables.rs`, `web/`): activity log, request timeline, proxy log, request-log routes. M.
14. (done) **Bedrock** (slice L: `nr-api/src/providers/models_list.rs`, `nr-executor/src/providers/bedrock.rs`): inference-profile refresh, empty thinking strip. M.
15. (done) **Custom model caps** (slice M: `nr-providers/src/custom_caps.rs`, `nr-db/src/repo/aliases.rs`): `audioInput`, `videoInput`, `audioOutput`, `videoOutput`. S.
16. **Capability probe and evidence** (slice N: `nr-api/src/media/tools_model_probe.rs`, new route file, `nr-db/src/schema/tables.rs` after slice K). L.
17. **Smaller items** (slice O: `nr-server/src/mitm/*` for `dnsToolEnabled`; `nr-executor/src/providers/opencode_forward.rs` for the `terminal` alias; `nr-executor/src/pool.rs` for the stale-socket replay; `nr-executor/src/responses_body.rs` for the chat `max_completion_tokens` floor; `CLAUDE_CLI_VERSION` in `nr-chat/src/lanes/claude_version.rs`). S each.
18. **Browser providers and pxpipe** (slice P): `qwen-web`, `muse-web`, `chatgpt-web`, `pxpipe*`. L each; no Rust browser driver exists. Refuse at start when a connection or `pxpipeEnabled` needs them, as phase 0 does for keys.

## Local trust and password rules (security review before the first beta)

Where rs-router differs from 9router-go, and from Node Busbar where said:

- "This machine" means a loopback peer with no forwarding header and a loopback `Host` and `Origin`. A proxy that rewrites `Host` to a loopback name and adds no header still looks local: set `X-Forwarded-For` on it, or set a password or `INITIAL_PASSWORD` before exposing the gateway.
- `/api/settings/database` takes an owner session, the CLI token or the correct password, also with login switched off. The `x-9r-password` header uses login's lockout counters, is refused in SSO-only mode or with two-factor login on, and refuses the default password from another machine. Node also wants a session or the CLI token.
- `POST /api/auth/reset-password` takes the CLI token, or an owner session on this machine (Node also allows a local caller with login switched off).
- `POST /api/setup` works on this machine or with the CLI token.
- From another machine the default password is refused even with `newPassword`.
- Simultaneous logins from one address get at most five verifications (429 for the rest).
- A write whose `Sec-Fetch-Site` or `Origin` shows a foreign page is refused (403) on login, setup and dashboard routes; the CLI token and callers that send no `Origin` are not affected. A plain-HTTP proxy must pass the public `Host` (or `X-Forwarded-Host`).

