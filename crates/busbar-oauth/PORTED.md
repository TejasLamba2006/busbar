| `handlers/oauth/freebuff_session_switch_test.go` | unported | Go test switch admission/release remains absent because busbar-executor exposes no Rust switch operation. |
| `device.go` | partial — shared routes/persistence ported; provider-specific persistence gaps remain |
| `device_start.go` | partial — Qoder, KiloCode, GitHub, Grok CLI, Kiro, Kimi, CodeBuddy, WorkBuddy, Nous, OpenCode, Muse, GLM, ZCode and OpenDesign; MiniMax delegated |
| `device_poll.go` | partial — Qoder, KiloCode, GitHub, Grok CLI, Kiro, Kimi, CodeBuddy, WorkBuddy, Nous, OpenCode, Muse, GLM, ZCode and OpenDesign; MiniMax delegated |
| `device_qoder_catalog.go` (Go source) | partial — OAuth triggers executor catalog refresh; tests remain incomplete |
| `device_opencode.go` (Go source) | partial — OpenCode flow remains in device_start.rs/device_poll.rs; edge-case fidelity and tests incomplete |
| `device_opendesign.go` (Go source) | partial — start/poll/control-key/workspace behavior ported; transient retry and timeout still absent |
| `muse_device.go` (Go source) | partial — token exchange/key minting/one-shot retry ported; in-place backoff, strict TTL expiry, and tests incomplete |
| `minimax_code.go` | delegated — `flows/device/import_codex_minimax.rs` handles provider start/poll |
| `nous.go` (Go source) | partial — existing implementation remains; tests incomplete |
| `glm.go` (Go source) | partial — CLI polling and coding-plan key acquisition ported; error fidelity and tests incomplete |
| `workbuddy.go` | partial — existing generic flow remains; dedicated parity tests incomplete |
| `zcode_device.go` (Go source) | partial — device flow and stable account identity reuse ported; header fidelity and tests incomplete |
| `device_test.go` | partial — dispatch and JWT identity checks exist; Go route validation matrix incomplete |
| `device_context_test.go` | unported — context cancellation/deadline cases absent |
| `device_opencode_gate_test.go` | unported — provider gate tests absent |
| `device_opencode_test.go` | unported — Go OpenCode flow tests not ported 1:1 |
| `device_opendesign_test.go` | partial — runtime-key fallback and both terminal mappings ported; mock server, retry, workspace and persistence cases remain |
| `device_qoder_catalog_test.go` | unported — refresh/seam and non-fatal failure tests absent |
| `device_qoder_parity_test.go` | unported — Qoder poll/persistence parity tests absent |
| `device_qoder_team_test.go` | unported — Teams identity tests absent |
| `minimax_code_test.go` | delegated with device flow implementation |
| `muse_device_test.go` | partial — TTL/email helper tests remain unported |
| `nous_test.go` | unported — Nous flow tests absent |
| `glm_test.go` | unported — mock-server GLM flow tests absent |
| `workbuddy_test.go` | unported — dedicated WorkBuddy flow tests absent |
| `zcode_device_test.go` | unported — stable identity persistence tests absent |

| `import_codex.go` (Go source set) | partial — common connection helpers/Codex account claims and import routes ported; ChatGPT SIWC tests incomplete |
| `codex_account.go` | partial — namespaced and legacy account/plan claims ported; padded-token case ported |
| `commandcode_go.go` | partial — authorization, callback validation, upsert-by-key and auto-import ported; tests incomplete |
| `kiro_external_idp.go` | partial — external IDP normalization/validation and credential persistence ported; tests incomplete |
| `kiro_import.go` | partial — refresh-token import, refresh validation and cache auto-import ported; tests incomplete |
| `google_ai_plan.go` | partial — DPoP-bound PKCE exchange, strict ID token checks and refresh verification; live refresh nonce/clock retry parity incomplete |
| `minimax_code.go` | delegated with device flow implementation |
| `grokcli_bulk.go` | partial — wrapped/object/array/concatenated payload parsing and account persistence ported; test matrix incomplete |
| `chatgpt.go` | partial — SIWC dynamic authorize/exchange, retained client ID reuse, issued-client validation and nonce/identity checks ported; exact Go parity incomplete |
| `chatgpt_proxy.go` | partial — fixed-port ChatGPT callback listener, token exchange, status and stop lifecycle implemented |
| `codex_proxy.go` | unported — fixed-port Codex callback proxy lifecycle absent |
| `commandcode_import.go` | partial — local auth-file lookup/import ported; tests incomplete |
| `chatgpt_test.go` | partial — authorize shape, missing issued-client rejection and identity checks covered; mock-server exchange tests absent |
| `commandcode_go_test.go` | unported — authorize/callback/database test matrix absent |
| `commandcode_import_test.go` | unported — local CLI auth file tests absent |
| `kiro_import_test.go` | partial — normalization checks exist; mock refresher and persistence tests incomplete |
| `google_ai_plan_test.go` | unported — DPoP mock-server and temporary DB tests absent |
| `minimax_code_test.go` | delegated with device flow implementation |
| `grokcli_bulk_test.go` | partial — parser tests exist; route/database import assertions incomplete |
| `chatgpt_proxy_test.go` | partial — start validation, session lifecycle, status polling and stop idempotency tests ported |
| `codex_proxy_test.go` | partial — ChatGPT loopback lifecycle tests ported; Codex-specific fixed-port proxy remains unported |
| `codex_account_test.go` | partial — namespaced and root claims plus padded payload covered |
| `oauth_test.go` (Codex bulk import cases) | partial — Codex account and JWT decoder tests ported; import DB assertions remain incomplete |

## OAuth authorization-code, PKCE and callback recovery status

| Go source/test | Status | Notes |
|---|---|---|
| `oauth.go` | partial | Generic OAuth import route remains; provider-specific import handlers, sealed writes and full Go tests not ported. |
| `authcode.go` | partial | Gemini CLI/iFlow authorize and exchange routes implemented; reconnect behavior parity incomplete. |
| `pkce.go` | partial | Claude/xAI/GitLab/Codex PKCE and ChatGPT SIWC authorize/exchange with issued-client and nonce identity checks; Gemini/iFlow authcode, Google, Cline, Zed routes; loopback listeners remain incomplete |
| `redirect.go` | partial | Safe redirect override and forwarded host/proto fallback implemented; TLS-derived scheme behavior remains incomplete |
| `callback.go` | partial | Public callback page and bounded query relay implemented; fragment handoff and exact relay behavior incomplete |
| `antigravity.go` | partial | Google authorization and exchange routes exist; token endpoint config override and relogin preservation incomplete |
| `agy_acp.go` | partial | Shared Google path returns isolated agy-acp connection; exact ID/name/provider tests incomplete |
| `cline.go` | partial | Cline authorize/bundle and token exchange routes present; identity fields, refresh preservation and exact provider tests incomplete |
| `zed.go` | partial — Zed RSA key exchange/decryption implemented, including PKCS#1 v1.5 wire format; end-to-end endpoint identity tests incomplete |
| `naming.go` | partial | Email/name/default precedence implemented for PKCE and Cline paths; not all OAuth providers use it. |
| `lease.go` | partial | Provider validation, broker-unavailable status, idempotent lease row persistence; local broker protocol absent. |
| `special.go` | partial — Cursor pasted-token validation, Kimchi authorize/token verification, GitLab PAT and iFlow cookie exchange ported; Cursor auto-import remains incomplete |
| `nous.go` | partial — Device-code/agent-key endpoints remain in device-flow module. |
| `glm.go` | partial — Device polling and coding-plan key resolution remain in device-flow module. |
| `mimo.go` | unported — X25519 private-key serialization/callback decryption not implemented; routes return explicit 501. |
| `lease_test.go` | unported — Go broker-absence/idempotency/auth-type test matrix absent. |
| `pkce_test.go` | partial — authorize shapes and invalid provider covered; mock-server token exchange cases remain |
| `pkce_exchange_error_test.go` | unported — Token endpoint error shaping/transport cases absent. |
| `authcode_test.go` | unported — Go authorize shape/iFlow Basic + userinfo test absent. |
| `authcode_reconnect_test.go` | unported — Bound state, account identity, and operator-edit reconnect matrix absent |
| `authcode_seal_test.go` | unported — Vault sealing test absent |
| `callback_test.go` | partial — Rust tests cover public HTML and one-shot multi-param relay; remaining Go callback cases absent |
| `antigravity_test.go` | unported — Mock token endpoint, redirect and persistence tests absent |
| `agy_acp_test.go` | unported — Own-provider isolation and exchange errors not tested 1:1 |
| `cline_test.go` | unported — Provider validation, bundle suffix, identity/name matrix absent |
| `cline_seal_test.go` | unported — Vault/refresh preservation tests absent |
| `zed_token_test.go` | partial — Token plausibility helper implemented; dedicated table test absent |
| `special_test.go` | partial — Local validation checks exist; mock upstream and MiMo cryptographic roundtrip remain absent |

## Misc OAuth and browser-import slice

| Go source / tests | Status | Notes |
|---|---|---|
| `handlers/oauth/autoclaw.go` | partial — Captcha config, signed upstream authorize/exchange, and credential persistence ported; shared loopback callback listener and user email lookup incomplete |
| `handlers/oauth/autoclaw_loopback.go` | unported — Fixed port listener and callback relay omitted |
| `handlers/oauth/free_pi.go` | partial — Consent-gated device flow, poll, reset, and connection persistence implemented; TTL and response diagnostics incomplete |
| `handlers/oauth/free_pi_client.go` | partial — Device/consent/poll/reset requests ported; proxy-aware transport and all error shapes incomplete |
| `handlers/oauth/free_pi_connection.go` | partial — Read and save credential flow ported; vault-aware update/name/payload behavior incomplete |
| `handlers/oauth/free_pi_consent.go` | ported — Consent text and version endpoint ported verbatim |
| `handlers/oauth/freebuff.go` | partial — Initiation, polling, and connection persistence ported; full upstream fields/status/error matrix incomplete |
| `handlers/oauth/freebuff_session.go` | partial — Session response and metadata ported; selected model persistence and refusal distinction incomplete |
| `handlers/oauth/freebuff_session_switch.go` | unported — Switch returns 501; lease-aware release/admit operation is not exposed by busbar-executor. |
| `handlers/oauth/trae.go` | partial — Guidance, exchange, pasted-token and persistence path ported; user info/region and refresh-preserving upsert omitted. |
| `handlers/oauth/windsurf.go` | partial — Authorize, import/register and persistence ported; one-time token, profile lookup and exact callback behavior incomplete |
| `handlers/oauth/workbuddy.go` | partial — Separate authorize/poll routes ported; exact client headers, endpoint config and token response diagnostics incomplete |
| `handlers/oauth/autoclaw_test.go` | unported — Go authorize/captcha/profile assertions absent |
| `handlers/oauth/autoclaw_loopback_test.go` | unported — Concurrent callback/refcount/idle listener cases absent |
| `handlers/oauth/free_pi_test.go` | unported — Consent, privacy, bounded map, persistence, and reset matrix absent |
| `handlers/oauth/free_pi_poll_test.go` | unported — Poll wire shapes and TTL relationship tests absent |
| `handlers/oauth/freebuff_test.go` | unported — Go initiation/poll mock-server and database test matrix absent |
| `handlers/oauth/freebuff_session_test.go` | unported — Session response/status/database update test matrix absent |
| `handlers/oauth/freebuff_session_switch_test.go` | unported — Switch success/no-op/validation tests absent with implementation |
| `handlers/oauth/custom_test.go` | partial — Zed PKCS#1 v1.5 decrypt roundtrip ported; Trae and Windsurf tests absent |
| `handlers/oauth/workbuddy_test.go` | partial — Workbuddy behavior covered by generic device flow; dedicated test absent |
| `internal/browserlogin/browserlogin.go` | partial — Browser discovery, throwaway profile launch, and CDP cookie retrieval implemented; display environment and full platform paths incomplete |
| `internal/browsercookies/browsercookies.go` | partial — Cookie DB read/copy, profile lock, filtering, expiration implemented; Windows DPAPI and all Chromium schema fallbacks incomplete |
| `internal/browsercookies/discovery.go` | partial — Common browser profile/direct-path discovery implemented; platform path matrix and edge cases incomplete |
| `internal/browsercookies/rows.go` | partial — Chromium cookie row query ported; expiry-column schema fallback incomplete |
| `internal/browsercookies/header.go` | partial — Ordered session cookie headers and pasted JSON normalization implemented; all Go cases absent |
| `internal/browsercookies/decrypt.go` | partial — AES-GCM, AES-CBC, PBKDF2, domain prefix and key scoring implemented; exact platform DPAPI path incomplete |
| `internal/browsercookies/secrets.go` | partial — CHROME_PASS, Keychain/secret-tool and fallback secrets partially ported; platform candidate handling incomplete |
| `internal/browsercookies/keyring_dbus.go` | unported — D-Bus Secret Service fallback unavailable; only secret-tool path implemented |
| `internal/browsercookies/keyring_other.go` | partial — Non-Linux keyring fallback absent |
| `internal/browsercookies/dpapi_windows.go` | unported — Windows DPAPI unprotect absent |
| `internal/browsercookies/dpapi_other.go` | ported — Non-Windows DPAPI unavailable behavior returns no key. |
| `internal/browsercookies/localstorage.go` | partial — LevelDB scanning and object/bare value extraction ported; Go profile resolution and signed-out cases now covered |
| `internal/browserlogin/browserlogin_test.go` | partial — Cookie normalization tests added; discovery/sign-in/display/CDP tests absent |
| `internal/browsercookies/decrypt_test.go` | partial — Cookie header normalization test added; decryption fixtures/keyless/CBC cases absent |
| `internal/browsercookies/header_test.go` | partial — Header ordering/lookup covered in part; full cookie selection/normalization/lock cases absent |
| `internal/browsercookies/localstorage_test.go` | ported — Profile derivation through `Network/Cookies` resolves the matching LevelDB token; signed-out `null` value returns no credential. |
| `internal/browsercookies/read_test.go` | unported — Go end-to-end cookie DB seal/read/error tests absent |
| `internal/browserlogin/deepseek.go` | unported — DeepSeek browser login helper absent |
| `internal/browserlogin/deepseek_test.go` | unported — DeepSeek login tests absent |
| `internal/browserlogin/deepseek_cdp_test.go` | unported — DeepSeek CDP tests absent |
