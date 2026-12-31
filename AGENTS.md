# AGENTS.md

Busbar 2 is a Rust port of 9router-go: a self-hosted LLM gateway with an embedded Svelte 5 dashboard. The binary is `busbar`; older docs and `PLAN.md` still call it `rs-router`. Development happens on branch `rust-rewrite`.

## Build and test

- Build the dashboard first: `(cd web && bun install && bun run build)`. `crates/busbar-server/src/pages.rs` embeds `web/dist` with rust-embed at compile time, and `web/dist` is not committed. A fresh checkout builds a server without the dashboard.
- Rust tests: `cargo test -p <crate>`. Single test: `cargo test -p <crate> --test <file> <name>`. Prefer per-crate runs; the workspace has 15 crates and hundreds of test binaries.
- CI gates: `cargo clippy --workspace --all-targets -- -D warnings`, then `cargo test --workspace --no-fail-fast`, plus the web job (`bun run build`, `bun test src`).
- Web: `bun test src` (unit), `bun run build` (tsc, vite, precompress), `bun run lint` (oxlint), `bun run check:svelte` and `bun run ratchet:svelte` (svelte-check debt ratchet). `bun run dev` proxies `/api`, `/v1`, `/usage`, `/translator`, `/debug`, `/admin` to `http://localhost:20130`.
- E2E (`bun run e2e` in `web/`) drives a real `target/debug/busbar` binary and Chromium: run `cargo build -p busbar-server` and `bunx playwright install chromium` first. `BUSBAR_BIN` overrides the binary path.
- `.cargo/config.toml` sets `jobs = 2`, lld, `TMPDIR=.tmp`, `DATA_DIR=.tmp/data`, and clears `XDG_CONFIG_HOME`. Tests stay away from the real `~/.busbar`; do not point `DATA_DIR` at real user data. CI sets `CARGO_BUILD_JOBS=4` and disables debug info for faster links.
- With other agents editing the same tree: `scripts/partial_test.py OUTDIR [crate...]` or `scripts/snapshot_test.sh OUTFILE CRATE... -- <cargo test args>` test an rsynced copy under a lock. `scripts/mem_guard.sh` kills a compiler when RAM is low.

## Layout

- `crates/busbar-server`: binary `busbar`, CLI (`cli.rs`), daemon/service, router composition, embedded dashboard. Default port is 20128.
- `crates/busbar-chat`: request path, combos, fallback, quota. `attempt.rs` calls `busbar-executor/src/registry.rs::executor_for` to pick an executor.
- `crates/busbar-executor`: per-provider executors. A provider id without an executor hits the `Unported` 501 stub, and `registry::tests::every_registry_provider_has_an_executor` fails.
- `crates/busbar-api`: dashboard, admin, media and batch HTTP API. `busbar-providers`: registry, model tables, capabilities. `busbar-translator`: wire conversion. `busbar-db`: SQLite schema and repos. `busbar-auth`, `busbar-policy`, `busbar-resilience`, `busbar-tokensaver`, `busbar-core`, `busbar-oauth`, `busbar-mem`, `busbar-app`.
- `web/`: Svelte 5, Vite, Tailwind dashboard. `skills/` holds user-facing API skills for Busbar clients, not developer instructions. The developer skill is `.claude/skills/add-provider/SKILL.md`.

## Repo contracts

- 9router-go parity is the contract: same HTTP routes and JSON shapes, same SQLite layout (`DATA_DIR/db/data.sqlite`, JSON `data` columns, camelCase). Do not rename or "fix" wire or DB fields. `docs/PARITY.md` lists deliberate differences, `docs/WIRING.md` maps Go features to Rust, and `docs/ROUTE_DIFF.md` records probe differences. Trust code and tests over prose when they conflict.
- Provider changes: follow `.claude/skills/add-provider/SKILL.md`. Never hand-edit generated `crates/busbar-providers/src/registry/busbar_data.rs` or `tests/fixtures/busbar_provider_golden.json`; regenerate with `scripts/busbar_providers.mjs`. Backend model tables key by canonical provider id; `web/src/lib/models.ts` keys `PROVIDER_MODELS` by published prefix. Regenerate the web catalog fixture with `UPDATE_FIXTURES=1 cargo test -p busbar-api --lib catalog_fixture` before provider web tests. `scripts/provider_check/run.sh <id> --expect-url ... --expect-key-header ...` checks against a local fake upstream; it is Linux-only with unprivileged user namespaces and needs no internet.
- Changelog: add `.changes/<pr-number>-<slug>.md` starting with a `###` heading (see `.changes/README.md`). Do not edit `CHANGELOG.md` directly.
- Windows CI runs unit tests and only selected core/db/auth integration suites because many integration tests rely on Unix signals, shell scripts and file modes.
