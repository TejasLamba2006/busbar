# Busbar port and npm release plan

Starts after the 9router-go port passes its full gate and is committed.

Sources: Busbar `~/Desktop/Source-Codes/busbar` at `4d2a8484` (v1.0.79), compared with
`upstream/master` `17427458`. The two histories share no merge base, so the comparison is by tree:
683 files differ in `src`, `open-sse` and `cli`. The feature list is `CHANGELOG.md` 1.0.55 to 1.0.79 plus the
files only Busbar has. `.tmp/busbar_gap.py` prints the provider and keyword comparison.

## What the Rust server lacks today

Counts are keyword searches of the Rust sources, so each item is confirmed when its phase starts.

| Area | Busbar | Rust |
|---|---|---|
| Restricted keys (`accessRestricted`, `accessAllow`, `allowedEndpoints`) | enforced per request | columns unknown; Go has its own allowlist table |
| Client accounts (`clientEmail`, `ownerKeyId`, `clientActive`) | a client key uses only its own connections | unknown |
| Key limits (`maxBudgetUsd`, `budgetResetPeriod`, `maxRequestsPerMinute`) | in the key record | Go's own columns (`limitMicros`, `budgetPeriod`, `rateLimitRPM`) |
| Providers | 159 that upstream lacks | 18 of them present, 141 missing |
| Special executors | perch, qwen-web, utim, freebuff, freepi | freebuff, freepi present |
| Speech | Sarvam STT, `cc/transcribe`, ElevenLabs residency | missing |
| Routing | bare-model failover, `maxConcurrent`, web search intercept, Claude extra usage, model visibility | missing or unconfirmed |
| Logs | activity feed, request timeline, proxy log, cURL copy | missing or unconfirmed |
| Models | capability probe and evidence, batch test, refresh models | missing |
| Dashboard | Next.js, about 10k lines added in `src/app/(dashboard)` | Go's Vite/React dashboard |

## Phase 0: do not lose access rules (blocks the VPS switch)

A Busbar or 9Router database opened by the Rust server today ignores the restriction columns, so a restricted key
becomes an unrestricted one and a client's key can reach the owner's connections.

1. On start, if a key has `accessRestricted = 1`, `allowedEndpoints`, `clientEmail` or limits that the server does
   not support, refuse that key with a clear error and log it. Fail closed.
2. Port the enforcement, then remove the refusal for each rule that is enforced.
3. Tests: one per rule, from a database written by Busbar itself, through the HTTP route.

## Phase 1: data

Open a copy of a Busbar database (schema version 5), map keys, limits, connections, combos, settings, disabled
models, aliases, pricing and usage history. A round trip check like `scripts/node_migration_check.py`, against Busbar.
Default data directory: use `~/.busbar` when the product ships under that name; never convert in place without a backup.

## Phase 2: providers

1. A generator reads Busbar's `open-sse/providers/registry/*.js` and writes the Rust registry rows, so 141 providers
   are not typed by hand and later Busbar releases can be pulled the same way.
2. Most are OpenAI-compatible data. `agentrouter` (Responses), `kimi-coding-apikey`, `lumosel`, `tabitoken` (Claude)
   use formats that exist already.
3. By hand: perch (OAuth, surface header), qwen-web (cookie), utim, Sarvam STT, live catalogs and quota trackers.
4. Test: a golden request (URL, headers, body) for each provider, generated from Busbar's own code.

## Phase 3: routing and behaviour

Client isolation end to end, bare-model failover, `maxConcurrent`, web search and fetch intercept, Claude extra usage,
empty-turn handling, thinking-signature recovery, model visibility per client, request logs for media.
For every changelog line from 1.0.55 on: present, ported, or not applicable with the reason.
Where Busbar and Go disagree, Busbar wins, because it is what runs in production.

## Phase 4: dashboard

Port pages into the existing Vite dashboard: client login, key access and limits, logs (requests, timeline, activity,
proxy), playground, batch model tools, provider filters. No second dashboard.

## Phase 5: npm

- `busbar-ai` stays the package name (1.0.79 is on the registry, owner account `visa2code`); the Rust version is 2.0.0.
- One package per platform (`linux-x64`, `linux-arm64`, `darwin-x64`, `darwin-arm64`, `win32-x64`) with the binary,
  selected with `os`, `cpu` and `optionalDependencies`. `busbar-ai` holds only a small launcher.
  No download in `postinstall`, so it works with `--ignore-scripts`, offline mirrors and proxies.
- Linux binaries link musl statically, otherwise they fail on older distributions and Alpine.
- Launcher passes arguments, signals and the exit code through; the commands and flags of today's CLI keep working or
  print what replaced them.
- Size today: 64 MB binary, 27 MB gzipped. The Node package is 70 MB unpacked before its runtime dependencies.
- CI builds the five targets, runs smoke tests on each, publishes platform packages first and the launcher last,
  with npm provenance. `release.yml` builds only linux-amd64 today.
- Windows and macOS have never been built or run. 38 production source lines use `std::os::unix`.
- `LICENSE` keeps the MIT notices of decolua, Luqmanul Hakim and contributors.
- Order: `2.0.0-beta.N` under the `next` tag, the owner's VPS for a week, then `latest`.

## Order

Phase 0 and 1, then 2 and 3 in parallel, then 4. The build matrix of phase 5 starts together with phase 2, because
platform problems surface late otherwise; publishing comes last.
