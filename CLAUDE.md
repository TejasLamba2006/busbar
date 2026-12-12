# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

Busbar (`busbar-app`) — a fork of [9Router](https://github.com/decolua/9router): a local AI routing gateway + Next.js dashboard. It exposes one OpenAI/Anthropic/Gemini-compatible endpoint (`/v1/*`) and routes traffic across ~290 upstream providers with format translation, model-combo fallback, multi-account fallback, OAuth/API-key credential management, token refresh, quota/usage tracking, and optional cloud sync.

Two published artifacts live in this one repo:
- The **dashboard + gateway** (root `package.json`, `busbar-app`) — the Next.js server that does the actual routing.
- The **CLI launcher** (`cli/`, published to npm as `busbar-ai`; bins `busbar`/`busbar-ai`) — a separate package that installs/starts the server and manages the tray. It has its own `package.json` and build (`cli/scripts/build-cli.js`). Its SQLite deps (`sql.js`, `better-sqlite3`) and `systray2` are not bundled: `cli/hooks/postinstall.js` installs them into `~/.9router/runtime/node_modules` (legacy path kept), and `cli.js` self-heals them at startup.

The code lives in `src/` (Next.js app + dashboard/compat APIs), `open-sse/` (the provider-agnostic routing/translation engine), `cli/` (the launcher package), and `tests/`. `gitbook/` is a separate Next.js docs site (own `package.json`); `skills/` holds upstream 9Router agent-skill markdown.

## Commands

Dashboard/gateway (run from repo root):
```bash
cp .env.example .env
npm install
PORT=20128 NEXT_PUBLIC_BASE_URL=http://localhost:20128 npm run dev   # dev; script pins --port 20127, pass `-- --port 20128` to override
npm run build && PORT=20128 HOSTNAME=0.0.0.0 npm run start           # production
```
- Bun variants: `npm run dev:bun` / `build:bun` / `start:bun`.
- Default runtime port is **20128** (dashboard at `/dashboard`, API at `/v1`).
- Lint: `npx eslint .` (config `eslint.config.mjs`, extends `eslint-config-next`).

CLI package (`cli/`):
```bash
npm run cli:pack       # build + npm pack from root
cd cli && npm run dev  # nodemon watch
```

Tests (vitest, in `tests/`, an **independent** ESM package — not wired into root `npm test`):
```bash
npm install                             # ROOT deps first — tests import from src/ which needs `open`, `undici`, etc.
cd tests && npm install                 # then tests' own deps (vitest) → tests/node_modules (allowed by tests/.gitignore)
npx vitest run                          # all tests; auto-discovers tests/vitest.config.js
npx vitest run unit/capabilities.test.js   # single file (path relative to tests/)
```
> `vitest.config.js` resolves the `open-sse`/`@/` aliases from the repo root regardless of where vitest lives.
>
> **The suite is NOT expected to be all-green on a plain checkout.** As of 2026-12-05: 6478 tests, ~6340 pass, ~37 fail, 101 skipped (Linux, Node 26, `better-sqlite3` install script blocked by npm, so its bindings tests fail). A few DB-backed tests flake with `database is locked` under full parallel runs; rerun the file alone before calling it a regression. Judge regressions with `tests/__baseline__/verify-no-regression.mjs`, not a raw run: `npx vitest run --reporter=json --outputFile=/tmp/r.json` then `node __baseline__/verify-no-regression.mjs /tmp/r.json`. Caveat: it keys tests by `name.split("/app/")[1]`, i.e. it assumes the repo is mounted at `/app` (Docker); on any other path every failure reads as a regression. Expected red:
> - 20 catalogued in `tests/__baseline__/known-fails.txt` (rtk, oauth-cursor-auto-import, translator-request-normalization, …).
> - `unit/embeddings.cloud.test.js` imports `cloud/src/handlers/embeddings.js` — the `cloud/` worker dir is **not in this repo**, so it always fails here.
> - `unit/mimo-free.live.test.js` makes a live call to MiMo and fails offline or when the endpoint changes.
> - `translator/real/*.real.test.js` make live provider calls — need credentials, skip otherwise.
- `tests/translator/AGENTS.md` documents the translator test layout (matrix, golden snapshots, `registerAll.js` side-effect imports).
- Regression baselines: `tests/__baseline__/verify-*.mjs` compare against committed snapshots (providers, aliases, OAuth URLs). Run these after touching provider registry / alias logic. Adding a provider legitimately changes `providers-baseline.json` and `alias-baseline.json`; refresh with `node tests/__baseline__/snapshot-providers.mjs` and `node tests/__baseline__/verify-alias.mjs --snapshot` (add new alias tokens to `ALIAS_TOKENS` first).
- **Baselines and golden snapshots are generated on Linux x64.** Claude-cloaked providers (e.g. agentrouter) emit `X-Stainless-Os`/`X-Stainless-Arch` from the host, so `verify-providers` and `translator/golden-url-header` diff on macOS/Windows/arm64. That's expected — don't re-snapshot from another OS.
- **Stubbing `fetch` in tests:** `open-sse/utils/proxyFetch.js` replaces `globalThis.fetch` on import and sends direct requests through `undici`'s own `fetch`, so `global.fetch = vi.fn()` alone never intercepts. Mock `undici`'s `fetch` to call your stub (see the `fetchStub` block in `tests/unit/token-refresh-generic.test.js`), or `vi.mock` `proxyFetch.js` directly. Direct requests also always carry a shared keep-alive `dispatcher`, so tell proxy vs direct apart by `dispatcher instanceof ProxyAgent`, not by whether a dispatcher is present.

## Architecture

Two authoritative docs already exist — read them before working in these areas rather than re-deriving:
- `docs/ARCHITECTURE.md` — full system: request lifecycle, combo/account fallback, OAuth + token refresh, cloud sync, data model.
- `open-sse/AGENTS.md` — the routing/translation engine's own conventions and "how to add a provider/executor/translator". **Read this before editing anything under `open-sse/`.**

### Request flow (the thing to understand first)
`src/app/api/v1/*` route (Next rewrite maps `/v1/*` → `/api/v1/*` in `next.config.mjs`)
→ `src/sse/handlers/chat.js` (parse, combo expansion, account-selection loop)
→ `open-sse/handlers/chatCore.js` (detect source format, translate request, dispatch to executor, retry/refresh, stream setup)
→ `open-sse/executors/*` (per-provider upstream call; `default.js` handles any OpenAI-compatible provider)
→ `open-sse/translator/*` (client format ↔ provider format)
→ SSE back to client.

`src/sse/` is the app-side entry glue; `open-sse/` is the provider-agnostic engine (also usable standalone). Cross that boundary consciously.

### Translator engine (`open-sse/translator/`)
- Pivots through **OpenAI as the intermediate format**. A translator registered on an exact `source:target` pair (e.g. `claude:kiro`) runs as a **direct route**, skipping the lossy double-hop. Prefer a direct route for fragile pairs (thinking blocks, tool ids, non-base64 images, `is_error`).
- Translators **self-register** via `register(from, to, reqFn, resFn)` as an import side effect — a new translator file MUST be imported in `open-sse/translator/index.js` or it never runs.
- Never hardcode role/block/model strings — use `open-sse/translator/schema/` and `open-sse/config/` constants. Config-driven and DRY is enforced by convention here.

### Provider registry (`open-sse/providers/registry/*`)
- One file per provider. `providers/registry/index.js` is a static import list: when adding a provider, append `import pN from "./<id>.js";` and `pN,` at the end (next free N). **Don't run `scripts/migrate-registry.mjs` / `injectDisplayToRegistry.mjs` for this** — they rewrite every registry file's schema/display block, not the index.
- Add a provider: copy `providers/REGISTRY_TEMPLATE.js`, put its models in the registry file's `models[]` (`config/providerModels.js` derives `PROVIDER_MODELS` from the registry). A model's wire id can differ from its public id via `upstreamModelId` (read by `getModelUpstreamId`). Only add an executor for non-OpenAI-compatible upstreams; OAuth flows live in `src/lib/oauth/providers/<id>.js` (+ `index.js`), refresh handlers in `open-sse/services/tokenRefresh/providers.js` + the `REFRESH_HANDLERS` map in `open-sse/services/tokenRefresh.js`.
- Many files are CRLF (e.g. `open-sse/executors/index.js`, `open-sse/config/providerModels.js`). Edit with tools that preserve line endings; a script that rewrites them turns a 3-line diff into a whole-file diff.

### Persistence — IMPORTANT (ARCHITECTURE.md is stale here)
State is **no longer `db.json`**. It's a SQLite layer under `src/lib/db/` with an adapter fallback chain (`driver.js`): `bun:sqlite` → `better-sqlite3` (optional native dep) → `node:sqlite` (Node ≥22.5) → `sql.js` (pure-JS fallback, always works). `better-sqlite3` is deliberately in `optionalDependencies` so install never fails without build tools.
- `src/lib/localDb.js` is a **backward-compat shim** re-exporting `src/lib/db/index.js`. New code should import from `@/lib/db/index.js`; per-entity logic lives in `src/lib/db/repos/*`. Schema/migrations in `src/lib/db/migrations/`.
- DB file is `<DATA_DIR>/db/data.sqlite` (`src/lib/db/paths.js`). `DATA_DIR` resolves in `src/lib/dataDir.js`: env `DATA_DIR`, else `~/.busbar` (`%APPDATA%\busbar` on Windows). A legacy `~/.9router` dir is copied over once on first start.
- `src/lib/usageDb.js` is also a shim — usage, request logs and request details live in the same SQLite DB; legacy `usage.json`/`db.json` are migration inputs only (`LEGACY_FILES` in `paths.js`).

### RTK token saver (`open-sse/rtk/`)
Pre-translate hooks that compress `tool_result` content in-place to cut tokens. **Fail-open**: any error returns null and leaves the body untouched — never throw out of them. Skips `is_error`/`status:"error"` results to preserve traces.

## Conventions & gotchas

- Plain JavaScript (ESM), no TypeScript. `@/*` path alias → `src/*` (`jsconfig.json`).
- `custom-server.js` wraps the Next standalone server to derive client IP from the TCP socket and strip attacker-controlled `X-Forwarded-For` — trusting forwarding headers only from a loopback reverse proxy. Preserve this when touching request/IP/rate-limit code.
- Security-sensitive env: `JWT_SECRET` (session cookie), `INITIAL_PASSWORD` (default `123456` — must override), `API_KEY_SECRET`, `MACHINE_ID_SALT`. Full env contract in `.env.example` and ARCHITECTURE.md's env matrix.
- Binary/protobuf upstreams (kiro EventStream, cursor protobuf, commandcode NDJSON) don't round-trip through OpenAI — they're handled inside their own executor, not the translator.
- **Security-first on PRs**: Security is the top priority when reviewing or creating PRs. Audit authentication, credential/token storage & leaks, header manipulation (`X-Forwarded-For`), and SSRF risks before functional logic. Always include explicit security warnings/notes when reporting PR reviews or changes to the user.
- Versioning: root and `cli/` are separate packages but bumped in lockstep (same version every release); changes are logged in `CHANGELOG.md`. Commit style is Conventional Commits (`fix(translator): …`, `feat(...)`).
