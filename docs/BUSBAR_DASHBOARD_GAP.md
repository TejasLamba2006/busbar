# Busbar dashboard vs the Rust dashboard: gap inventory (phases 3 and 4)

Busbar (read only, committed code via `git show HEAD:path`): `~/Desktop/Source-Codes/busbar`. Rust server: this repository.
Scope: Busbar `src/app/(dashboard)`, `src/app/login`, `src/shared/components`, `src/dashboardGuard.js`, `src/lib/auth/*`, and the
`src/app/api/*` routes those pages call.

## 0. Reading notes

- **`web/` is Svelte 5 + Vite, not React.** `web/package.json` has `svelte ^5.57`, `@sveltejs/vite-plugin-svelte`; the React
  names that remain (`lucide-react`, `assets/react.svg`) are leftovers. Components are `web/src/components/**/*.svelte`,
  API wrappers are `web/src/api/endpoints/*.ts`. Slice briefs must say Svelte.
- **Both dashboards share the 9router URL scheme** (`/dashboard/endpoint`, `/dashboard/providers`, `/dashboard/usage`, ...,
  `web/src/lib/router.ts` `TAB_ROUTES`), so a Busbar page usually has a same-named Rust page. The gap is in the Busbar additions.
- "Verified" below means I read the code on both sides. "Not diffed" means the Rust page exists but I did not compare it field by field
  against Busbar; the changelog items I know about are listed. A keyword missing in Rust was never taken as proof: each "missing"
  below was checked by route literal, handler search and the web API wrappers.
- `docs/ROUTE_DIFF.md` is a Rust-vs-Go diff, so it says nothing about Busbar-only routes; this document replaces it for Busbar.
- The working tree has uncommitted Rust edits by other slices (engine-side client isolation in `busbar-chat`, `busbar-db/src/repo/apikey_busbar.rs`).
  "Present" here means present in the tree as I read it.

## 1. The client session: what Busbar does, precisely

This has to be ported into `busbar-auth` before any client page exists. All facts are from `src/dashboardGuard.js`,
`src/lib/auth/dashboardSession.js`, `src/lib/auth/loginLimiter.js`, `src/app/api/auth/login/route.js`, `status/route.js`
and the per-route session checks listed in 1.4.

### 1.1 Who is a client, how they log in

- A client is an `apiKeys` row used as a login. `authenticateClientKey(email, keyPassword)` (`src/lib/db/repos/apiKeysRepo.js`):
  the key is trimmed, the row must exist and be active. If an email is given it must equal `(clientEmail || name)` lower-cased; the
  email is optional. Any active key can log in, not only keys with `clientEmail` (a plain master-created key becomes a client session too).
- `POST /api/auth/login` body `{password, email, mode}`. The login page sends `mode: "client"` when the email box is filled, else `"signin"`.
  The master password is tried first when `!email || mode !== "client"`; if it matches, the session is `role: "master"`. Otherwise the
  password is treated as an API key.
- Signup: `POST /api/auth/login` `{mode:"signup", masterPassword, clientEmail, keyName}`. The master password must match (wrong: `recordFail(ip)`, 401
  "Only Master password can create client accounts."). Email must match `^[^\s@]+@[^\s@]+\.[^\s@]+$`, is lower-cased. It creates a key named
  `keyName || email` with `{clientEmail}` and signs the caller in as that client. The response carries the plaintext key once
  (`apiKey`); the page shows "Save this API key password now."
- Lockout: per-IP, 5 failures, then 30 s, 2 min, 10 min, 30 min (reset after 1 h without failures); 429 with `Retry-After`, `retryAfter`,
  `resetHint`. Invalid client logins call `invalidLogin` (401 with `remainingBeforeLock`). Tunnel host + `tunnelDashboardAccess !== true`: 403.
- Activity events: `auth.login` (actor = clientEmail or `master`), `auth.login_failed`.

### 1.2 The session token

- Cookie `auth_token`, HS256 JWT, 24 h, httpOnly, SameSite=Lax, `Secure` on https. Secret: `JWT_SECRET` or `DATA_DIR/jwt-secret`.
- Client claims: `{authenticated:true, role:"client", apiKeyId, apiKey (the plaintext key), clientEmail}`.
  A token without `role` is read as `master` (`payload.role || "master"`).
- **No revalidation.** A key disabled or deleted after login keeps its session (and its usage filter, which uses the embedded plaintext key) until the token expires.
- `GET /api/auth/status` returns `role`, `clientEmail`, `apiKeyId`, `displayName` (= `clientEmail` for a client), `authenticated`; the login page
  redirects a client to `/dashboard/providers`, a master to `/dashboard`.

### 1.3 Route gate (`src/dashboardGuard.js`, `proxy()`, runs before every route)

For `session.role === "client"`, in this order:

1. `ALWAYS_PROTECTED` prefix (`/api/shutdown`, `/api/settings/database`, `/api/version/shutdown`, `/api/version/update`,
   `/api/system/update`, `/api/oauth/{cursor,kiro,zed}/auto-import`, `/api/oauth/minimax-code*/lease`) -> 403 `{"error":"Forbidden: Master account required"}`.
2. Any `/api/*` that is not public and not under a client prefix -> the same 403. **Client prefixes:** `/api/providers`, `/api/models`,
   `/api/usage`, `/api/settings`, `/api/oauth`, `/api/headroom`, `/api/pxpipe`, `/api/auth`, `/api/locale`, `/api/version`, `/api/health`, `/api/init`.
   Public (no session needed): `/api/health,init,locale,version`, `/api/auth/{login,logout,status,oidc*,saml*}`, `/api/settings/require-login`, `/v1*`, `/api/v1*`, `/codex`, `/responses`.
   So a client gets 403 on: `/api/keys`, `/api/provider-nodes`, `/api/proxy-pools`, `/api/combos`, `/api/media-providers`, `/api/pricing`,
   `/api/tags`, `/api/cli-tools`, `/api/mcp`, `/api/translator`, `/api/tunnel`, `/api/cloud`, and **`/api/dashboard/playground/*`** (not listed,
   so the Playground the sidebar offers to a client answers 403 in Busbar HEAD, by reading the guard; I did not run it).
3. Pages: `/dashboard` (exact) and `/dashboard/{endpoint,combos,cli-tools,proxy-pools,skills,console-log,translator}` redirect to `/dashboard/providers`.
   `/dashboard/{providers,basic-chat,usage,quota,token-saver}` are the client sidebar; `media-providers`, `mitm`, `profile`, `pxpipe` are not blocked by URL
   (their APIs mostly 403).
4. Local-only routes (`/api/auth/reset-password`, `/api/headroom/{start,stop,proxy}`, ...) need CLI token or loopback + any valid session. A client JWT counts
   as a valid session, so **a client logged in from the host machine can `POST /api/auth/reset-password` and clear the master password.** Do not port.

### 1.4 What each client-reachable route returns to a client

Verified by reading each handler.

| Route | Client result |
|---|---|
| `GET /api/providers`, `/api/providers/client` | only connections with `providerSpecificData.ownerKeyId === session.apiKeyId`; `isActive` is replaced by `clientActive !== false`; `/api/providers` adds `assignedModels` (the key's `access.allow` when restricted, else `[]`) and `isClientSession:true`; `/client` returns the safe-field list (`SAFE_FIELDS`, `SAFE_PSD_FIELDS`), key-like names masked to `abcd1234***`, paginated, plus `providerOptions`, `totals`. |
| `POST /api/providers` | creates an API-key or cookie connection stamped `providerSpecificData.{ownerKeyId, ownerEmail, clientActive:true}`, `email = clientEmail`, name `Client: <email> - <name>`, **`isActive:false`** (so master routing never uses it; the client's own key uses it when `clientActive !== false`). |
| `GET/PUT/DELETE /api/providers/{id}`, `POST /api/providers/{id}/test` | 404 unless the client owns the connection. PUT ignores `isActive` and writes `providerSpecificData.clientActive` instead. |
| `GET /api/usage/providers` | the client's own connections (full objects, `...connection`, own stored secrets included). Master gets the distinct provider list. |
| `GET /api/usage/{connectionId}` | quota/usage of a connection, refused unless the client owns it. |
| `GET /api/usage/stats`, `/chart`, `/history`, `/request-logs` | same payload as master but filtered by the session's `apiKey`; `stats` drops `recentRequests` and adds `isClientSession:true`. |
| `GET /api/usage/request-details` | rows whose `connectionId` is one of the client's connections; payload bodies (`request`, `providerRequest`, `providerResponse`, `response`) are replaced by `{redacted:true}` for everyone, master included. |
| `GET /api/usage/{stream, request-timeline, request-log, request-log/{id}, activity, proxy-logs}` | 403 `Master only` / `Forbidden: Recent Requests are available to the Master account only`. |
| `GET /api/settings`, `PATCH /api/settings` | only the 14 token-saver keys (`rtkEnabled`, `headroom*`, `caveman*`, `ponytail*`, `customPrompt*`, `pxpipe*`), merged from global settings and `apiKeys.tokenSaverSettings`; PATCH writes the client's own `tokenSaverSettings` (the engine merges them over global per request, `src/sse/handlers/chat.js:429`). |
| `GET/POST/DELETE /api/models/disabled` | scoped to kv scope `disabledModels:<apiKeyId>`, so a client hides models only for itself; the engine filters by that owner scope (`modelVisibility.js`). |
| `/api/auth/status`, `/logout`, `/api/version`, `/api/health`, `/api/locale`, `/api/init` | as for master. |

**Busbar holes. Do not port them; each needs an explicit decision in the Rust layer:**

1. Client-reachable and unscoped: `GET /api/usage/errors` and `/api/usage/logs` (every user's failed requests and recent logs; the dashboard toast poller calls `/errors` for clients too);
   `PUT/DELETE /api/models/alias`, `PUT /api/models`, `/api/models/custom` (global writes); `POST /api/models/test` and `/api/models/catalog-sync` (spend the owner's accounts, `getInternalHeaders` picks the first unrestricted key);
   `POST /api/models/test-batch` and `/api/providers/test-batch` (no ownership check; test-batch can globally hide models via `disableCanonicalModels`); `GET /api/providers/{id}/models`, `PUT /api/providers/{id}/overrides`, `POST /api/providers/{id}/test-models`, `POST /api/providers/refresh-models`.
2. `/api/oauth/*` is client-reachable but no OAuth route stamps `ownerKeyId` (`git grep ownerKeyId -- src/app/api/oauth src/lib/oauth` is empty), so an OAuth/cookie login done by a client creates a **master-visible, active** connection. `/api/providers/web-login` is the same.
3. The JWT carries the plaintext key; usage filters match on it. Rust stores hashed keys (`argon2id`), so the session must carry `apiKeyId` only.
4. `/api/auth/reset-password` from a client on loopback (1.3 item 4); `/api/auth/{oidc,saml}/test` accept any session, a client can make the server fetch an arbitrary issuer URL.
5. Playground: `playgroundGateway.js` runs every operation with `getInternalHeaders({allowRestrictedFallback:false})`, i.e. the first active **unrestricted** key in `createdAt` order, never the caller's own key. A client's playground (if it were reachable) would run on the owner's connections.

### 1.5 What the Rust auth layer does today (verified)

- `SessionClaims` (`crates/busbar-auth/src/lib.rs`) has no `role`, no key id, no email, and serde ignores unknown claims. `verify_session` accepts the same
  HS256 secret file (`DATA_DIR/jwt-secret`, `crates/busbar-server/src/state.rs:110`) Busbar writes. **A Busbar client cookie opened against the Rust server in the same data
  directory is a valid master session today** (no `tv`/`ph`: "judged by its epoch alone"). This is the first thing to close.
- `require_dashboard_auth` (`crates/busbar-auth/src/lib.rs`) lets a request through when `requireLogin=false`, **or any valid session, or the CLI token, or a plain API key
  in `Authorization`/`x-api-key`/`?key=`** (`api_key_valid_for_dashboard`; keys with a Busbar rule are excluded by `has_busbar_rule`). Busbar does not accept an API key
  on `/api/*`. This is a 9router-go behaviour; decide to keep it (documented) or drop it.
- `POST /api/auth/login` (`crates/busbar-server/src/pages.rs::login`) is password-only (+ `newPassword`, `totpCode`); no email, no `mode`, no signup, no role in the response.
  `GET /api/auth/status` (`pages.rs::auth_status`) has no `role`, `clientEmail`, `apiKeyId`; `displayName` is `"Password user"` unless SSO.
- `is_always_protected_path` covers Busbar's `ALWAYS_PROTECTED` list except the Zed auto-import and the MiniMax lease routes (`/api/oauth/{provider}/lease-connect` exists in `crates/busbar-oauth/src/routes.rs`, not listed as always-protected). Rust has no `/api/system/update` route (`/api/version/update` is the equal and is listed).
- `/api/providers`, `/api/providers/client`, `/api/connections` (`crates/busbar-api/src/providers/connections.rs`) return every connection to any caller; no ownership, no `clientActive`.
  The engine side already isolates clients (`ClientScope`, `busbar-db/src/repo/apikey_busbar.rs`, `connections.rs:104-130`), so only the dashboard API is open.
- `audit_record::context` derives `actor_id` from a hash of the cookie, so a client session would be logged with an opaque actor and no role/email.
- Engine keys with a Busbar rule (`clientEmail`, model list, limits, endpoint list) are never dashboard credentials (`has_busbar_rule`) and only reach the routes in
  `crates/busbar-auth/src/key_routes.rs::enforces_key_rules`. Keep this; it is already stricter than Busbar.

### 1.6 Required Rust behaviour (spec for the auth slice)

1. `SessionClaims` gains `role` (`"master"` default only when the claim is absent), `api_key_id` (`apiKeyId`), `client_email` (`clientEmail`). No plaintext key in the token. Tokens carry `tv`/`ph`
   as today; for a client, `ph` (master password fingerprint) is not used, the key row is the revocation: **every request re-reads the key row**
   (exists, `isActive`, not expired, not `refused_rule`) or the session is dropped. Accept Busbar tokens read with `role: "client"` and `apiKey` (ignore `apiKey`).
2. One `Principal` per dashboard request: `Master | Client{key_id, email} | Cli | KeyHeader(row)`. Master-only is the default; each client route is listed in an allowlist
   table in one file (method + path + scoping function), anything not listed answers 403 `{"error":"Forbidden: Master account required"}` (Busbar's wording, which the page code matches).
3. Client allowlist (initial): `GET /api/providers`, `/api/providers/client`, `POST /api/providers`/`/api/connections` (stamped as in 1.4), `GET|PUT|DELETE /api/providers/{id}` and `/api/connections/{id}`, `POST /api/providers/{id}/test`,
   `/api/providers/validate`, `GET /api/usage/{stats,chart,history,providers,request-details}` and `/api/usage/{connectionId}`, `GET|PATCH /api/settings` (token-saver keys only),
   `/api/models/disabled` (owner scope), `/api/auth/{status,logout}`, `/api/version`, `/api/health`, `/api/headroom/{status,extras}`. Everything in 1.4 "holes" is **denied** until it is scoped.
4. Pages: `require_dashboard_page` redirects `/dashboard` and the blocked prefixes of 1.3 to `/dashboard/providers` for a client.
5. Login: `mode` `signin|client|signup` as Busbar; signup requires the master password (same lockout bucket), creates the key through the same function as `POST /api/keys` with `clientEmail`;
   `role` in the response; `Cache-Control: no-store`; audit rows carry role and email.
6. `/api/auth/status` adds `role`, `clientEmail`, `apiKeyId`; `displayName` for a client is its email.
7. Tests, per rule, from a database written by Busbar, through HTTP: client cookie on every route of 1.4 (expected status and body), Busbar-minted cookie accepted as client and refused as master, key disabled mid-session,
   `reset-password` from loopback with a client cookie, usage filters not leaking another key's rows.

## 2. Key access and limits (exact change)

Busbar stores, per key: `accessRestricted`/`accessAllow` (model and combo list, entries may be `provider/*` wildcards, max 200 entries of 256 chars),
`allowedEndpoints` (scope ids or `/v1/...` prefixes, max 50), `clientEmail`, and `tokenSaverSettings._limits` = `{maxBudgetUsd, budgetResetPeriod: daily|monthly|total, maxRequestsPerMinute}`.
Validation lives in `src/shared/utils/keyAccess.js`; constants (14 endpoint scopes) in `src/shared/constants/keyAccess.js`. API: `GET/POST /api/keys`, `GET/PUT/DELETE /api/keys/{id}`; the `PUT` accepts
`isActive, access, allowedEndpoints, clientEmail, name, limits`, `POST` accepts `name, allowedEndpoints, clientEmail, access, limits`. Master only.

The Rust engine already enforces these columns (`busbar-db/src/repo/apikey_busbar.rs`: `model_access`, `refused_endpoint`, `client_scope`, limits mapped to the native columns). The dashboard does not read them:

**Why a Busbar-restricted key shows as unrestricted (verified):**

| Layer | File | Fault |
|---|---|---|
| Server list | `crates/busbar-api/src/admin/keys.rs::list` (`GET /api/keys`) | `access` is built from the Go table `api_key_model_access` plus plan patterns (`access_from_patterns(union_patterns(own, plan))`), never from `key.model_access()` (the `accessRestricted`/`accessAllow` columns). An empty Go list yields `{"restricted":false,"allow":[]}`. The row also omits `allowedEndpoints`, `clientEmail` and `limits`. |
| Server models route | `keys.rs::get_models` (`GET /api/keys/{id}/models`) | reads `repo.get_allowed_models` (Go table) only; same blind spot. |
| Server write | `keys.rs::update` (`UpdateKey`), `keys.rs::create` (`CreateKey`), `set_models` | no fields for `accessRestricted/accessAllow`, `allowedEndpoints`, `clientEmail`, `_limits`; `access` writes the Go table. A restriction set by Busbar can never be shown, edited or cleared from the dashboard. |
| Web type | `web/src/api/types.ts` `interface APIKey` | has no `access`, `allowedEndpoints`, `clientEmail`, `limits`. |
| Web badges | `web/src/components/keys/keyPresentation.ts::policyBadges` | builds badges from rate limits, quota, context, expiry only; **never reads `access`**. `ApiKeysTable.svelte` `policyCell` (around line 824) prints `unrestricted` when `policyBadges(k)` is empty. |
| Web modal | `web/src/components/keys/ApiKeyPolicyModal.svelte::loadModels` | loads `api.getApiKeyModels` (Go list) and its Save calls `api.setApiKeyModels(id, models)` on the Go table. |

**Change:**
- API field `access` on `GET /api/keys` and `GET /api/keys/{id}/models` = union of the Busbar columns (`key.model_access()`: restricted iff `accessRestricted`, `allow` = `accessAllow`), the Go list and the plan patterns. Keep the fail-closed rule: unreadable list is `{restricted:true, allow:[]}`.
  Add `allowedEndpoints: string[]`, `clientEmail: string|null`, `limits: {maxBudgetUsd, budgetResetPeriod, maxRequestsPerMinute}` (normalised as `normalizeKeyLimits`).
- Write side: `PUT/POST /api/keys` accept `access:{restricted,allow}` (write the Busbar columns and keep the Go table in step, or make one of them canonical; pick one and migrate), `allowedEndpoints`, `clientEmail`, `limits`, with Busbar's validators and error strings.
  The `_limits` write must go through the existing `apply_limits` mapping so the native columns stay in step; clearing a limit in `ApiKeyPolicyModal` (`limitMicros:0`) must also clear `_limits`, otherwise the Busbar value re-applies.
- Web: add the four fields to `APIKey` and `APIKeyPolicy`; `policyBadges` adds a `Models: n` / `No models` badge when `access.restricted`, an `Endpoints: n` badge, a `Client: <email>` badge, `$x/period` and `n rpm` badges from `limits`; `policyCell` prints `unrestricted` only when `access.restricted` is false and no badge exists.
  `ApiKeyPolicyModal` gets the `KeyAccessControls.js` sections (restrict toggle + picker with provider wildcards, endpoint scope checkboxes, budget/RPM), and `ApiKeyCreateModal` gets the client email field.

## 3. Feature inventory

Paths: `B/` = `src/app/(dashboard)/dashboard/`, `SC/` = `src/shared/components/`, `W/` = `web/src/components/`. "Who": O owner (master), C client.

### 3.1 Login and shell

| Feature | Busbar path | Who / what | web/ | Rust API |
|---|---|---|---|---|
| Sign in with email + password | `src/app/login/page.js` | O,C. Email optional; password = master password or `sk-` key. Lockout countdown, reset hint. | `W/LoginView.svelte`: password, TOTP, first-run setup, SSO. **No email field, no `mode`.** | `POST /api/auth/login` (`busbar-server/src/pages.rs::login`): password only. **Needs** client mode (section 1.6). |
| Create client account (signup) | same, "Create Client Account" tab | Anyone holding the master password; shows the new key once. | missing | **missing** (`mode:"signup"`). |
| Role redirect (`/dashboard/providers` for client) | `login/page.js`, `Sidebar.js` | C | missing | `auth_status` lacks `role`, `clientEmail`, `apiKeyId`. |
| Forced password change on remote | `login/page.js` (`mustChangePassword`, then `PATCH /api/settings`) | O | present in another form: `newPassword` in the login body | present (`pages.rs::login`). Keep the Rust flow. |
| SSO buttons (OIDC, SAML) | `login/page.js`, `src/lib/auth/{oidc,saml}.js` | O | `W/LoginView.svelte`, `W/profile/SsoCard.svelte` | present (`/api/auth/{oidc,saml}/*`, `busbar-auth/src/sso`). |
| Client sidebar (5 entries), email chip | `SC/Sidebar.js` | C | missing; `W/Sidebar.svelte` + `lib/nav.ts` have no role | needs `role` in status. |
| Client route guard for pages | `src/dashboardGuard.js` | C | missing | `busbar-auth::require_dashboard_page` has no role branch. |
| Request-error toasts (poll `/api/usage/errors`) | `SC/layouts/DashboardLayout.js`, `src/shared/utils/requestErrorToast.js` | O (and C, unscoped in Busbar) | missing (`lib/notifications.ts` only local toasts) | **missing** `GET /api/usage/errors`. |
| Header: logout, language switcher, update modals, changelog, donate, 9Remote | `SC/Header.js`, `HeaderMenu.js`, `LanguageSwitcher.js`, `UpdateModals.js`, `ChangelogModal.js`, `DonateModal.js`, `NineRemote*.js` | O | `W/TopBar.svelte`, `W/ChangelogModal.svelte`, `W/UpdateModal.svelte`; language switcher dropped on purpose (TopBar comment) | `/api/version*`, `/api/system/restart` present; `/api/locale` not needed. Not diffed. |

### 3.2 Endpoint and keys (`B/endpoint/*`, `B/page.js`)

| Feature | Busbar path | Who / what | web/ | Rust API |
|---|---|---|---|---|
| Endpoint URL, ping, tunnel/Tailscale panel | `EndpointPageClient.js`, `endpointPing.js`, `components/EndpointRow.js` | O | `W/EndpointView.svelte`, `EndpointUrlRow.svelte`, `TunnelSection.svelte`, `tunnel/TunnelCloudflareTab.svelte` | `/api/tunnel/*` present. Not diffed. |
| Create key with client email | `EndpointPageClient.js` (`newClientEmail`) | O: makes a key that is a client account | `W/ApiKeyCreateModal.svelte`: name, quota, presets; **no email** | `POST /api/keys` (`keys.rs::create`) ignores `clientEmail`. **Gap.** |
| Per-key model/combo access (restrict toggle, picker with wildcards) | `components/KeyAccessControls.js`, `SC/ModelSelectModal.js` | O | `ApiKeyPolicyModal.svelte` "Model access" writes the Go table; picker exists (`ModelPickerModal`) | **Partial**, see section 2. |
| Per-key endpoint scopes (14) | `KeyAccessControls.js`, `constants/keyAccess.js` | O | missing | missing in `keys.rs`; enforced in engine (`refused_endpoint`). |
| Per-key USD budget + period + RPM | `KeyAccessControls.js` | O | `ApiKeyPolicyModal` has native `limitMicros`, `budgetPeriod`, `rateLimitRpm`; cannot show or clear `_limits` | **Partial**, see section 2. |
| Client badge on a key | `EndpointPageClient.js` line ~1096 | O | missing | `clientEmail` not returned. |
| Key list, reveal, copy, rotate, bulk delete, plans | `EndpointPageClient.js` | O | `W/keys/ApiKeysTable.svelte` (more than Busbar: rotate, bulk, plans, budgets) | present (`keys.rs`). |
| Security warning when exposed | `components/SecurityWarning.js`, `StatusAlert.js` | O | `W/security/SecurityPanel.svelte` (different scope) | not diffed. |

### 3.3 Providers (`B/providers/**`, `SC/*Modal.js`)

| Feature | Busbar path | Who / what | web/ | Rust API |
|---|---|---|---|---|
| Client's own connections (list, add key/cookie, toggle on/off, delete, test) | `providers/page.js`, `providers/[id]/page.js`, `components/ConnectionsCard.js` | C. New client connection starts `isActive:false`, `clientActive:true`; the owner approves by activating. | `W/connections/*` shows everything with no owner info | `GET /api/providers`, `/client`, `PUT|DELETE /api/providers/{id}`, `POST /api/providers/{id}/test`: present but **unscoped** (`busbar-api/src/providers/connections.rs`); `POST /api/providers` does not exist (Rust creates on `POST /api/connections`). **Missing client scope, stamping, `clientActive`.** |
| Owner sees which connections belong to a client | none beyond the `Client: email - name` name prefix | O | missing | `ownerEmail` not in `sanitize()` output. Add an `owner` field; Busbar has none. |
| `assignedModels` provider filtering for restricted client keys | `providers/page.js` `filterClientProviderEntries` | C | missing | `GET /api/providers` lacks `assignedModels`, `isClientSession`. |
| Provider filters: search, search-by-model, 13 category chips (oauth, ide, free, noauth, aggregators, apikey, custom, webcookie, search, fetch, audio, local), 7 media chips, display mode all/configured/compact (localStorage), URL-synced, grouped sections | `providers/providerFiltering.js`, `providers/page.js`, `components/ProviderDisplayModeControl.js` | O,C | `W/connections/ProvidersOverviewGrid.svelte`: text search + status filter (all/connected/error/disabled/not_connected), fixed sections oauth/free/apikey | no API needed except model search (`GET /api/v1/models`, `/api/models/custom` exist). **Page work only.** Pure helpers port from `providerFiltering.js` (no React in it). |
| Model visibility toolbar, hide/show, per-client scope | `providers/[id]/ModelVisibilityToolbar.js`, `ModelRow.js`, `api/models/disabled` | O (global), C (own scope) | `W/connections/ModelBatchBar.svelte`, `ProviderModelsSection.svelte` (disable/enable) | `GET /api/models/disabled`, `PUT /api/models/disabled/{provider}` (`providers/models.rs`, kv `disabledModels`). **Missing:** `POST`/`DELETE` shape, `?providerAlias=`, per-owner scope `disabledModels:<keyId>`; the engine does not read an owner scope. |
| Batch model test (cooldown 0-60 s, auto-hide classifications, stop after 3 rate limits, NDJSON progress, cancel) | `providers/[id]/useModelBatchTest.js`, `ModelBatchToolbar.js`, `api/models/test-batch`, `src/lib/modelTestBatch.js` | O | `W/connections/modelCheckAll.ts`, `ModelBatchBar.svelte`: client-side loop on `POST /api/models/test`, one verdict per model, no cooldown/auto-hide/classification | `POST /api/models/test` present (`media/tools_model_test.rs`). **Missing** `POST /api/models/test-batch` (NDJSON: `start`, `result`, `wait`, `done|cancelled|error`; one active run per connection, 409). |
| Capability probe and evidence (verify tool/vision/etc., provenance, probe version) | `src/lib/modelCapabilityProbe.js`, `modelCapabilityResolver.js`, `api/models/capabilities`, `SC/ModelCapabilityBadges.js`, `CapacityBadges.js` | O | `W/connections/ModelCapsEditorModal.svelte`, `W/models/ModelCapsBadges.svelte`: static and user-edited caps only | `GET /api/models/caps` (`providers/models.rs`) = static/custom. **Missing** evidence store, `GET /api/models/capabilities?provider&connectionId`, `verifyCapabilities` in the batch run. |
| Connection batch test by group (provider/oauth/free/apikey/compatible) | `api/providers/test-batch`, `providers/page.js` | O | per-card test only | **missing** `POST /api/providers/test-batch`. |
| Model availability badge | `components/ModelAvailabilityBadge.js`, `api/models/availability` | O | `W/settings/ModelHealthPanel.svelte`, `W/ModelBreakerView.svelte` (Go model breaker, different data) | **missing** `/api/models/availability`; `/api/models/health` (`system/model_health.rs`) is the Go equal. |
| Refresh models from live catalog | `api/providers/refresh-models`, `[id]/page.js` | O | `W/connections/ModelImportPreview.svelte`, `ImportProviderModal.svelte` | `/api/models/sync`, `/api/models/catalog-sync`, `/api/providers/{id}/models` present (`providers/models_sync.rs`, `models_list.rs`). `refresh-models` route missing, may be satisfied by `sync`. |
| Pricing editor (per model input/output/cached/reasoning/cache_creation, source badge, reset) | `SC/PricingModal.js`, `providers/[id]/useModelPricing.js`, `api/pricing` | O | **missing** (no `/api/pricing` caller anywhere in `web/src`) | **Present**: `GET/PATCH/DELETE /api/pricing` (`busbar-api/src/admin/pricing.rs::{read,update,reset}`). Page work only. |
| Custom models, aliases, passthrough models, overrides, compatible nodes | `providers/[id]/AddCustomModelModal.js`, `PassthroughModelsSection.js`, `CustomConfigCard.js`, `CompatibleModelsSection.js`, `EditCompatibleNodeModal.js` | O | `W/connections/AddCustomModelModal.svelte`, `CustomJsonFields.svelte`, `ProviderNodeLimitsField.svelte`, `EditCompatibleNodeModal.svelte` | `/api/models/alias`, `/api/models/custom/{*key}`, `/api/providers/{id}/overrides`, `/api/provider-nodes` present. Not diffed. |
| Auto-ping schedule modal, quota anchors | `providers/[id]/AutoPingScheduleModal.js` | O | `W/quota/AutoPingScheduleModal.svelte`, `quota/pingschedule.ts` | present. |
| Bulk import Codex / Grok CLI, Kiro/Cursor/Zed/GitLab/iFlow/MiMo auth modals, MiniMax lease, web-login | `providers/[id]/BulkImport*.js`, `SC/{Kiro*,Cursor*,Zed*,GitLab*,IFlow*,XiaomiMimo*}.js`, `providers/components/{MinimaxLeaseButton,WebLoginButton}.js` | O (C reaches the same OAuth APIs in Busbar, un-owned) | `W/connections/ProviderOAuthModal.svelte`, `oauth/KiroConnectPanel.svelte`, `FreePiConnectModal.svelte`, `AddConnectionModal.svelte` | `busbar-oauth` has import/bulk/social/lease flows under Go names. `/api/providers/web-login` and `/api/providers/kilo/free-models` **not found**. Not diffed per provider. |
| New provider wizard, compatible node add | `providers/new/page.js`, `components/AddCompatibleModal.js` | O | `W/connections/AddProviderFromLinkModal.svelte`, `AddCompatibleNodeModal.svelte` | present. |
| Provider detail: 141 new providers | `src/shared/constants/providers.js` | O | `web/public/providers/*.png` (202 icons) | phase 2 owns the registry rows; `GET /api/providers/catalog` serves the dashboard. |

### 3.4 Logs (`B/console-log/**`): four pages, none in Rust

Rust has `W/ConsoleLogStream.svelte` + `W/TerminalView.svelte` on `/api/translator/console-logs{,/stream,/tail,/export}` (equal to Busbar's `ConsoleLogClient.js` tab), and an audit API with no page.

| Feature | Busbar path | Who / what | web/ | Rust API |
|---|---|---|---|---|
| Console tab | `console-log/ConsoleLogClient.js`, `ConsoleLogRow.js` | O. Level filter, search, follow. | present: `W/ConsoleLogStream.svelte`, `lib/consoleLog.ts` | present (`busbar-api/src/system/console_log.rs`). |
| **Requests** list + detail drawer, observability switch (enabled, maxRecords 50-5000, maxJsonKB 4-1024), clear, per-row cost and TTFB, status filter, search | `console-log/requests/RequestLogClient.js`, `PayloadViewer.js`, `api/usage/request-log` (GET/POST/DELETE), `request-log/[id]` | O only (403 for C). Previews, token chips incl. cached, cost from pricing, tabbed payload viewer (messages, request, provider request/response, response), 8 MB cap per detail. Media requests (image, tts, stt, embedding, video, search, fetch, systemone) are logged too. | **missing page**. Partial neighbour: `W/analytics/RequestDetailsTab.svelte` (Usage > details: list + payload modal). | `GET /api/usage/request-details`, `/{id}` present (`usage/history.rs`). **Missing:** `GET|POST|DELETE /api/usage/request-log` shape (`items`, `pagination`, `observability`), `/request-log/{id}`, the `q`/`status` filters, `cost`, `ttftMs`, `hasPayload`, observability settings writer; payloads for media requests. |
| **Copy as cURL** | `console-log/requests/curlSnippet.js` (`buildCurlSnippet`, pure) | O. Rebuilds the call from `providerRequest` or `request`, `Authorization: Bearer $BUSBAR_API_KEY`. | **missing** (the word `curl` in web only appears in tunnel/CLI docs) | none needed beyond the detail payload; port the 25-line helper to `web/src/lib/` and call it from the detail view. Do not embed a real key. |
| **Timeline** swimlane, links bar -> request detail (`detailId`) | `console-log/timeline/RequestTimelineClient.js`, `timelineUtils.js`, `api/usage/request-timeline` | O. Rows from `usageHistory` (start = end - `meta.ms`, `ttft`) plus `request.error` activity rows, joined to `requestDetails` within 15 s; `sinceMs`, `limit` <= 2000. | **missing** | **missing** `GET /api/usage/request-timeline`. Needs `usageHistory.meta.{ms,ttft}` (the Rust writer's field names to confirm) and an error-event source. |
| **Activity** feed (keys, providers, combos, settings, proxy pools, auth, cooldowns, request errors), filters, clear | `console-log/activity/ActivityFeedClient.js`, `api/usage/activity` (GET with `limit`, `beforeId`, `type`; DELETE), `src/lib/activity.js` | O only. 23 `logActivity` call sites record who (master or client email) did what; secrets masked. | **missing page** | Closest: `GET /api/audit` (+`/export`, `/status`, `/verify`; `usage/analytics.rs::audit_list`), a hash-chained log of dashboard mutations (`admin/audit_record.rs`), **no web page** (`grep api/audit web/src` is empty). Different shape: no cooldown or request-error events, actor is a cookie hash. **Decide:** page over `/api/audit`, or add an `activityLog` table + `/api/usage/activity`. |
| **Proxy** log | `console-log/proxy/ProxyLogClient.js`, `api/usage/proxy-logs` (GET `limit`, `sinceId`; DELETE), `src/lib/proxyLogBuffer.js` | O only. In-memory ring of outbound proxy attempts. | **missing** | **missing** `/api/usage/proxy-logs` and the ring buffer fed by the executor's proxy path. |
| Usage "Details" tab for a client | `B/usage/components/RequestDetailsTab.js`, `api/usage/request-details` | C (own connections, bodies redacted) and O | `W/analytics/RequestDetailsTab.svelte` (payload modal over `/{id}`) | `GET /api/usage/request-details` (`usage/history.rs::request_details`) returns metadata rows only (no bodies) and takes `limit`, `offset`, `period`; Busbar's `page`, `pageSize`, `provider`, `model`, `connectionId`, `status`, `startDate`, `endDate` filters are **missing**, and there is no client filter. `GET /api/usage/request-details/{id}` returns the full stored payload: **must be master-only**. |
| Recent-requests live stream | `SC/RequestLogger.js`, `api/usage/stream` | O only | `W/analytics/AnalyticsView.svelte` streams `/api/usage/stream?key=<localStorage 9router_key>` | present (`usage/history.rs::usage_stream`). Needs client 403; a client session must not pass a key in the query string. |

### 3.5 Usage and quota (`B/usage/**`, `B/quota/page.js`)

| Feature | Busbar path | Who / what | web/ | Rust API |
|---|---|---|---|---|
| Usage overview (cards, provider and model charts, period today/24h/7d/30d/60d/all) | `usage/page.js`, `SC/UsageStats.js`, `usage/components/*` | O; C sees the same charts filtered to its own key, no recent-requests table | `W/analytics/AnalyticsView.svelte`, `UsageDashboard.svelte`, `SummaryKpiCards.svelte`, `UsageChart.svelte`, `ProviderTopologyCard.svelte` (richer than Busbar) | `/api/usage/{stats,chart,providers,api-keys,request-details}` present. **Missing the per-key filter** for a client: the read functions in `busbar-db/src/usage/read.rs` take no key. `usageHistory.apiKey` stores `row.key` (`busbar-chat/src/service.rs:384`), a hash sentinel for hashed keys, so filter by key id. `/api/usage/history`, `/api/usage/logs`, `/api/usage/request-logs` missing (Busbar legacy; only `RequestLogger` used `request-logs`). |
| Quota visibility (provider limit cards, quota table, progress bars, filters provider/account status/sort/page size, auto-refresh, depleted threshold) | `quota/page.js` -> `usage/components/ProviderLimits/*`, `api/providers/client`, `api/usage/{connectionId}` | O; C sees only own connections | `W/QuotaTrackerView.svelte` (1646 lines) + `quota/*.ts` (Rust is ahead: burn rate, plan badges, per-provider rules) | `GET /api/providers/client` (filters provider, `accountStatus` incl. extra `error`/`cooldown`, sort, pages) and `GET /api/usage/{connection_id}` present. **Missing client ownership check** on both; `claude-reset`/`codex-reset-credits` equal `reset-credits`, `claude-reset-credits` (present, `usage/reset_credits.rs`). |
| Claude/Codex reset credits | `ProviderLimits/index.js`, `api/usage/{id}/claude-reset`, `codex-reset-credits` | O,C (own) | `W/QuotaResetModals.svelte`, `lib/codexResetCredit.ts` | present under other names; needs owner check. |

### 3.6 Playground (`B/basic-chat/**`)

| Feature | Busbar path | Who / what | web/ | Rust API |
|---|---|---|---|---|
| Chat with sessions, attachments, tool-call cards, retry/edit, settings drawer | `BasicChatPageClient.js`, `components/*`, `playgroundUi.js` | O (C is blocked by the guard, 1.3) | `W/PlaygroundView.svelte`: one conversation, chat only, key chosen from `getApiKeys()` | `POST /api/playground/chat` (`busbar-api/src/system/playground.rs::chat`): takes `keyId` from the body, no session binding. |
| Modes image, speech (TTS), transcribe (STT), embeddings, video (with poll token) | `playgroundUi.js` `MODE_TABS`, `src/lib/playgroundGateway.js`, `src/lib/auth/playgroundVideoToken.js`, `api/dashboard/playground/[...operation]` | O | **missing** (chat only) | **missing** `/api/playground/{image,tts,stt,embedding,video,video/{job}}`. Gateway rules to keep: same-origin POST, 50 MB cap, one file for STT (20 MB, 10 files), model must be in `/v1/models` for that kind, video poll needs a 24 h token bound to (connection, job), response strips connection ids. |
| Client playground | none working | C | none | **Decide and build:** for a client session force `keyId = session.api_key_id` and reject any other; the client's connections and key rules apply through the key (`playground.rs` already passes the key into the chat router). Busbar uses an owner key, do not copy. |
| Conversation rail, settings drawer, confirm-before-billing for image/tts/video | `components/*` | O | partial | n/a |

### 3.7 Other pages (equal page exists; not diffed unless noted)

| Busbar | web/ | Rust API | Known Busbar delta (changelog 1.0.55-1.0.79) |
|---|---|---|---|
| Combos `B/combos/page.js`, `SC/ComboFormModal.js`, `SmartPolicyModal.js` | `W/combos/*` (SmartPolicyModal, presets) | `/api/combos*` present (`admin/combos*.rs`) | System One smart router, adaptive session stickiness, combo search box. Not diffed. |
| CLI Tools `B/cli-tools/**` (27 cards) | `W/CliToolsView.svelte`, `cli-tools/{HermesToolCard,PiModelsEditor,CliToolConfigForm}.svelte` | `/api/cli-tools/*` present (`media/tools*.rs`) | Pi, OMP, Crush, ForgeCode, Smelt, CodeWhale cards, Hermes profiles, Claude 1M toggle. Not diffed. |
| Media providers `B/media-providers/**` | `W/media/*` (7 kinds incl. System One, web) | `/api/media-providers/*` voices present | combo page `media-providers/combo/[id]`. Not diffed. |
| Proxy pools `B/proxy-pools/page.js` | `W/ProxyPoolsView.svelte` | `/api/proxy-pools*` incl. netlify/vercel/deno/cloudflare deploy present | status filter + shift-range select (1.0.7x). Not diffed. |
| Skills `B/skills/page.js` | `W/SkillsView.svelte` | `/api/skills/{search,featured}` | none known |
| Token saver `B/token-saver/**`, pxpipe (hidden in sidebar) | `W/TokenSaverView.svelte` + `token-saver/*` | `/api/headroom/*` present; `/api/pxpipe/*` not found (hidden in Busbar nav too) | **C may edit its own token-saver settings** (per-key `tokenSaverSettings`): engine merge in `chat.js:429` has no Rust counterpart (`tokenSaverSettings` is read only for `_limits`). **Engine gap for phase 3.** |
| Profile/settings `B/profile/**` | `W/SettingsView.svelte`, `ProfileSettingsView.svelte`, `profile/*Card.svelte` | `/api/settings*` present | none known |
| Translator `B/translator/page.js` (master, hidden unless `enableTranslator`) | none (only console logs) | `/api/translator/{load,save,send,translate}` **missing**, only console-log routes | low value; decide skip. |
| MITM `B/mitm/**`, Antigravity MITM card | `W/CliToolsView.svelte` (MITM card), `/api/cli-tools/antigravity-mitm` | present (`busbar-server/src/mitm`) | not diffed |
| Models hub (not a Busbar page) | `W/ModelsView.svelte`, `ModelHealthPanel`, `ChaosView`, `JailbreakView`, `SecurityPanel`, `PlansView` | Go-only features | keep, outside this gap. |

## 4. API gaps in one list

Present (reuse): `/api/pricing`, `/api/models/{caps,test,custom,alias,disabled,inventory,sync,catalog-sync,health}`, `/api/providers/{client,validate,suggested-models,{id}/models,{id}/overrides,{id}/test}`, `/api/usage/{stats,chart,providers,request-details,request-details/{id},stream,{id}}`, `/api/keys*`, `/api/audit*`, `/api/translator/console-logs*`.

Missing or wrong:

| # | Route / change | Busbar source | Rust home |
|---|---|---|---|
| 1 | `SessionClaims.role/api_key_id/client_email`, `Principal`, client allowlist, re-read of key row | `dashboardGuard.js`, `dashboardSession.js` | `busbar-auth/src/lib.rs`, `busbar-server/src/{middleware,routes}.rs` |
| 2 | `POST /api/auth/login` `mode` `signin/client/signup`, `role` in body; `GET /api/auth/status` role fields | `api/auth/{login,status}` | `busbar-server/src/pages.rs` |
| 3 | Client scoping of `/api/providers*`, `/api/connections*`, `/api/usage/*`; `isClientSession`, `assignedModels`, stamping on create, `clientActive` on update | `api/providers/**`, `api/usage/**` | `busbar-api/src/providers/connections.rs`, `usage/*.rs` |
| 4 | Key fields `access` (Busbar columns), `allowedEndpoints`, `clientEmail`, `limits` on `GET/POST/PUT /api/keys`, `GET /api/keys/{id}/models` | `api/keys/**`, `apiKeysRepo.js` | `busbar-api/src/admin/keys.rs` |
| 5 | `GET|POST|DELETE /api/usage/request-log`, `GET /api/usage/request-log/{id}` | `api/usage/request-log/**` | `busbar-api/src/usage/history.rs` |
| 6 | `GET /api/usage/request-timeline` | `api/usage/request-timeline` | `usage/history.rs` |
| 7 | `GET|DELETE /api/usage/activity`, activity writer at the 23 call sites (or page over `/api/audit`) | `api/usage/activity`, `lib/activity.js` | `usage/analytics.rs`, `admin/audit_record.rs` |
| 8 | `GET|DELETE /api/usage/proxy-logs` + ring buffer | `proxyLogBuffer.js` | `busbar-executor` proxy path + `usage/` |
| 9 | `GET /api/usage/errors` (`since`) | `api/usage/errors` | `usage/history.rs` |
| 10 | `POST /api/models/test-batch` (NDJSON), `GET /api/models/capabilities`, capability evidence table + probe, `POST /api/providers/test-batch`, `GET /api/models/availability` | `api/models/*`, `lib/modelTestBatch.js`, `modelCapabilityProbe.js` | `busbar-api/src/providers/`, `busbar-db` |
| 11 | `/api/models/disabled` POST/DELETE + owner scope, engine read of `disabledModels:<keyId>` | `disabledModelsRepo.js`, `modelVisibility.js` | `providers/models.rs`, `busbar-chat` |
| 12 | `/api/playground/{image,tts,stt,embedding,video,video/{job}}` and session-bound `keyId` | `playgroundGateway.js` | `busbar-api/src/system/playground.rs` |
| 13 | Per-key `tokenSaverSettings` engine merge; client `PATCH /api/settings` token-saver subset | `chat.js:429`, `api/settings` | `busbar-chat`, `admin/settings.rs` |
| 14 | `/api/providers/{web-login,kilo/free-models,refresh-models}`, `/api/translator/{load,save,send,translate}` | as named | decide per route; web-login and refresh-models likely covered by existing browser-login/sync routes |

## 5. Proposed order of slices

API first, security first inside it. Each slice ends in a state the HTTP tests prove before the next starts.

1. **S1 Session roles, fail closed.** `SessionClaims` role, `Principal`, a Busbar client cookie is never a master session, key-row revalidation on every request. No client route yet. (Closes the live hazard in 1.5.)
2. **S2 Client login API.** `mode` signin/client/signup on `POST /api/auth/login`, lockout shared, `role`/`clientEmail`/`apiKeyId`/`displayName` on `/api/auth/status`, audit actor with role.
3. **S3 Client route allowlist.** Deny-by-default table (1.6), page redirect list, 403 wording as Busbar. Everything not scoped yet answers 403 for a client.
4. **S4 Client-scoped providers.** `/api/providers*`, `/api/connections*` list/create/update/delete/test with ownership, stamping, `clientActive`, `assignedModels`, `isClientSession`; `/api/providers/client` page shape stays.
5. **S5 Client-scoped usage.** Per-key filter on stats/chart/history/providers/request-details/`{connectionId}`, body redaction, `recentRequests` removal; `/api/usage/errors` scoped; stream/request-log/timeline/activity/proxy-logs master-only.
6. **S6 Key access and limits API.** Section 2 server half: read `accessRestricted/accessAllow`, `allowedEndpoints`, `clientEmail`, `_limits`; write them with Busbar validators; `clientEmail` on create. Settings token-saver subset for a client and the engine merge.
7. **S7 Log APIs.** `request-log` (+detail, observability config), `request-timeline`, `activity` (decide audit vs new table), `proxy-logs`, media requests into request details.
8. **S8 Model tooling APIs.** `test-batch`, capability evidence + `capabilities`, `providers/test-batch`, `availability`, owner-scoped `models/disabled`.
9. **S9 Playground API.** Per-kind operations, video token, session-bound key.
10. **P1 Login page + shell.** Email field, signup tab, role in the nav store, client sidebar (providers, playground, usage, quota, token saver), page redirects, error toasts.
11. **P2 Key access and limits UI.** `APIKey` type, `policyBadges`/`policyCell` (the unrestricted bug), policy modal sections, create modal client email.
12. **P3 Providers client mode + filters.** Pending/active client connections, category/media/model/display-mode filters with URL sync.
13. **P4 Logs pages.** Requests (+cURL, payload viewer, observability switch), Timeline, Activity, Proxy; one `Logs` page with five tabs matching `/dashboard/console-log/*`.
14. **P5 Model tools UI.** Batch test panel (cooldown, auto-hide, NDJSON), capability evidence badges, connection group test, pricing editor (API exists, page only).
15. **P6 Playground modes + client playground; usage/quota client views.**

Not ported on purpose: Busbar's client access to global model/alias/custom writes, un-owned OAuth connections, `reset-password` from a client, plaintext key in the token, owner-key playground.
Not checked: per-card parity of the CLI tools, media providers, combos, proxy pools, skills, settings pages (3.7); the Rust writer field names behind `usageHistory.meta`.
