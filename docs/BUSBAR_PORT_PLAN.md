# Busbar 2 port plan

Status reflects the code in this repository, not the results of builds or releases.

Busbar 1.0.80 is the comparison baseline. Commit `e5e2ec5b` records it as ported; later Busbar versions are outside
the comparison. The Rust and Node histories do not share a merge base, so parity is recorded by source comparison.
See [BUSBAR_PARITY.md](BUSBAR_PARITY.md) for row-by-row evidence and remaining differences.

## Implementation status

Current code and open gaps are tracked in [BUSBAR_PARITY.md](BUSBAR_PARITY.md). This status table does not claim
unverified provider counts.

| Area | Status | Evidence |
|---|---|---|
| Restricted keys, client accounts, and key limits | Implemented; some semantics differ | `busbar-server/tests/busbar_keys.rs`, `busbar-server/tests/busbar_client_session.rs`; details in parity document |
| Providers and special executors | Ported for supported providers; browser-only providers remain unsupported | generated registry golden and explicit exclusion tests in `busbar-providers/tests/generated_providers.rs` |
| Speech and media accounting | `cc/transcribe`, Sarvam STT, ElevenLabs residency/output-format handling and media usage logging are implemented | `busbar-api/src/media/stt_claude.rs`, `busbar_audio_test.rs`, `meter.rs` |
| Routing and logs | Bare-model failover, `maxConcurrent`, client isolation, activity/request/proxy logs and cURL copy are implemented; parity differences remain | `busbar-chat/src/resolution.rs`, `busbar-chat/src/connections.rs`, `busbar-api/src/usage/logs.rs`, `busbar-executor/src/proxy_log.rs`, `web/src/components/logs/` |
| Models and dashboard | Capability/model tools, client pages, playground, provider filters and native app are implemented | `busbar-api/src/providers/model_tools.rs`, `web/src/components/`, commits `0df1de17` and `16673478` |
| npm packaging | Five platform packages, native launcher, platform smoke steps and publishing workflow are checked in | `.github/workflows/npm.yml`, `npm/launcher/cli.js` |

## Phase 0: access rules — implemented

Busbar 2 enforces imported Busbar key restrictions, client ownership and limits. Differences such as budget-zero
rejection, local-time budget boundaries and error codes remain documented in [BUSBAR_PARITY.md](BUSBAR_PARITY.md).

Implementation and route-level regression tests are in `busbar-api/src/admin/keys.rs` and
`crates/busbar-server/tests/busbar_keys.rs`.

## Phase 1: data — implemented

Busbar 2 reads the Busbar SQLite database in place; schema changes are additive, and startup reads/writes the shared
`~/.busbar` data directory. On first start with the default data directory and no existing database, it imports missing
files from `~/.9router` without modifying the source. Back up `~/.busbar` before the first Busbar 2 start. See
[MIGRATION.md](MIGRATION.md).

## Phase 2: providers — mostly done; gaps remain

The registry is generated from Busbar data and covered by provider golden tests. Protocol and OAuth providers, live
catalogs and quota trackers are present. `qwen-web`, `muse-web` and `chatgpt-web` remain excluded because they need a
browser page; see `BUSBAR_PARITY.md` for the specific remaining provider gaps. New Busbar releases still need a fresh
parity pass.

## Phase 3: routing and behavior — mostly done; gaps remain

Client isolation, bare-model failover, `maxConcurrent`, Claude extra usage, empty-turn handling, model visibility and
media request logs and thinking-signature recovery are implemented. The parity document records remaining differences,
including web interception and rate-limit parking. Changelog coverage is in [BUSBAR_PARITY.md](BUSBAR_PARITY.md).

## Phase 4: dashboard — core port implemented

Client login, key access and limits, logs, playground, batch model tools and provider filters are in the existing Vite
dashboard. Remaining product differences are listed in [BUSBAR_PARITY.md](BUSBAR_PARITY.md).

## Phase 5: npm packaging — workflow configured

- The package name is `busbar-ai`; the launcher invokes the `busbar` binary.
- One package per platform (`linux-x64`, `linux-arm64`, `darwin-x64`, `darwin-arm64`, `win32-x64`), defined in
  `.github/workflows/npm.yml` and `npm/build.mjs`, with the binary selected by `os`, `cpu` and `optionalDependencies`.
  `busbar-ai` holds the launcher. No download runs in `postinstall`, so it works with `--ignore-scripts`, offline mirrors and proxies.
- Linux server packages build for musl; desktop window targets build on glibc runners.
- The launcher passes arguments, signals and exit status through; it reports retired CLI flags and commands.
- `.github/workflows/npm.yml` defines five platform builds and smoke steps; publishing sends platform packages before launcher. A version with a prerelease part gets the npm tag `beta`, any other `latest`.
- `LICENSE` keeps the MIT notices of decolua, Luqmanul Hakim and contributors.
- `npm/launcher/package.json` holds the version, 2.0.0-beta.10, for every package.

## Remaining work

1. Review the gaps and differences in [BUSBAR_PARITY.md](BUSBAR_PARITY.md), in particular the three
   browser-only providers, `pxpipe*`, the settings without a switch in the dashboard and the behavior differences.
2. Re-run the Busbar changelog comparison when the source release advances beyond 1.0.80.
