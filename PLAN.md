# rs-router — Nine Router in Rust

Port of [`luqman-v1/9router-go`](https://github.com/luqman-v1/9router-go) (Go, ~332k LoC non-test, 1382 files,
~1185 route registrations, 150+ providers) to a Rust Cargo workspace. Reference clone lives at
`../9router-go-ref` (read-only; Go has no toolchain on this box, so it is read, never run).

## Ground rules

* **Wire/DB compatibility is the contract.** Same HTTP routes and JSON payloads, same SQLite file layout
  (`DATA_DIR/db/data.sqlite`, JSON `data` columns, camelCase columns) so the existing Svelte dashboard,
  CLI tools and upstream 9Router DBs keep working unchanged.
* **Dashboard is reused, not rewritten.** `web/` (Svelte 5) is copied from the reference and embedded with
  `rust-embed`. Only the Go API behind it is ported.
* **Port behaviour, not structure.** Go `http.ResponseWriter` executors become `async fn -> Response`
  with a byte-stream body; context-key plumbing becomes explicit structs; DI (Fx) becomes a plain `AppState`.
* **Parity tracked by tests.** Each crate ports the Go `_test.go` cases that pin behaviour (table-driven → `#[test]`).
* **Quality gate per slice:** `cargo check`, `cargo clippy -D warnings`, `cargo test -p <crate>`; no `unwrap()` on
  external input, no `unsafe` without a safety comment, no stubs/`todo!()` in finished crates.
* Blocking SQLite goes through a bounded pool and `spawn_blocking`; never block the tokio runtime.

## Stack

| Concern | Go | Rust |
|---|---|---|
| HTTP | chi | axum 0.8 + tower-http |
| Upstream client | net/http + bogdanfinn tls-client | reqwest (rustls), `wreq`/boring TLS-impersonation later (phase 5) |
| JSON | encoding/json/v2 | serde_json (`Value` on hot translate paths) |
| DB | modernc sqlite, pgx | rusqlite (bundled) + r2d2; tokio-postgres (phase 5) |
| DI / lifecycle | uber fx | `AppState` + tokio tasks + graceful shutdown |
| CLI | urfave/cli | clap |
| Auth | bcrypt, HS256 JWT, TOTP | bcrypt, jsonwebtoken, totp-rs |
| Metrics | prometheus | prometheus (crate) |

## Workspace layout (Go package → crate)

| Crate | Ports | Go LoC |
|---|---|---|
| `busbar-core` | config, constants, errors, SSE codec, usage | ~1k |
| `busbar-db` | `internal/db`, `dbmigrate` (schema, models, repos) | 26k |
| `busbar-providers` | `internal/providers` (catalog, models, caps, error classify) | 17k |
| `busbar-translator` | `internal/translator` (+ `thinking`, `jsonfence`, `fastjson`) | 23k |
| `busbar-tokensaver` | `tokensaver`, `headroom` (RTK compression) | 9k |
| `busbar-resilience` | `errclass`, `resilience`, `modelbreaker`, `modelhealth`, `connlimit`, `healthz`, `headerquota` | 5k |
| `busbar-policy` | `guardrails`, `budget`, `pricing`, `promptcache`, `semanticcache`, `policy`, `audit` | 9k |
| `busbar-executor` | `internal/proxy/executor` (+ `proxy`, `proxy/oauth`, `proxy/aws`) | 66k |
| `busbar-chat` | `handlers/chat`, `handlers/shared`, `combos`, `quota`, `usagetracker` | 45k |
| `busbar-auth` | `auth`, `middleware`, `vault`, `sso` | 6k |
| `busbar-oauth` | `handlers/oauth`, `browserlogin`, `browsercookies` | 15k |
| `busbar-api` | `handlers/dashboard`, `handlers/media`, `handlers/batches`, router composition, usage endpoints | 75k |
| `busbar-server` (bin `rs-router`) | `cmd/9router-go`, `app`, `daemon`, `service`, `updater`, `shutdown`, `tray`, `tunnel`, `mitm` | 15k |

## Phases

| # | Phase | Exit criterion |
|---|---|---|
| 0 | Workspace, `busbar-core`, plan | `cargo test -p busbar-core` green (done) |
| 1 | **Leaf libraries** (parallel): `busbar-db`, `busbar-providers`, `busbar-translator` (3 slices), `busbar-tokensaver`, `busbar-resilience`, `busbar-policy` | each crate: check + clippy + tests green, Go test cases ported |
| 2 | **Request path**: `busbar-executor` framework + OpenAI-compat/Claude/Gemini executors, `busbar-chat` (model resolve, combos, fallback, cooldown, usage record), `busbar-auth`, `busbar-server` skeleton with `/v1/chat/completions`, `/v1/messages`, `/v1/models`, `/health`, dashboard static serving | `curl` chat against a mock upstream passes (stream + non-stream, fallback, combo) |
| 3 | **Dashboard API** (`busbar-api`): providers/connections/nodes/pools/keys/combos/settings/usage/logs/auth/db export-import so the Svelte UI is fully functional | UI boots and every page loads against the Rust server |
| 4 | **OAuth + provider long tail**: OAuth flows & token refresh, Responses/Codex, Gemini CLI, Antigravity, Kiro, Cursor (protobuf), Bedrock (SigV4), DeepSeek-web, CodeBuddy, … media (`/v1/images`, `embeddings`, `audio`, `search`, `web/fetch`), batches/files | provider matrix in `docs/PARITY.md` all ✓ or consciously waived |
| 5 | **Ops**: daemon/service install, updater, tunnels, MITM, tray, PostgreSQL engine, TLS-fingerprint client, prometheus, pprof-equivalents, Docker, CI | `doctor`, `start/stop/status/restart`, `service install` work |

Parity ledger: `docs/PARITY.md` (created in phase 2) lists every Go package/route group with status
`todo / partial / done / waived` and the Rust crate that owns it. Anything not `done` is stated, never implied.

## Slice contracts (phase 1)

Slices own disjoint files/crates; shared crate `busbar-core` is edited only by the integrator (ask via report).
Translator conventions are in `crates/busbar-translator/src/lib.rs` (pure `Value → Value`, `StreamTranslator` trait).
Every slice ends with a report: what is ported, what is deliberately not, test counts, open questions.
