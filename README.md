# rs-router

Rust port of [9router-go](https://github.com/luqman-v1/9router-go): a self-hosted AI API gateway intended as a drop-in 9Router replacement. It serves OpenAI-compatible chat and model APIs, routes provider credentials, and includes account management, streaming, token-saver tools, and a web dashboard. Compatibility remains in progress; see [parity notes](docs/PARITY.md) and [migration guide](docs/MIGRATION.md).

This branch becomes **Busbar 2**: the same program started as `busbar` uses Busbar's data directory, port `20128` and
behaviour. To try the beta, see [Busbar 2 beta from npm](docs/INSTALL.md#busbar-2-beta-from-npm).

## Features

- Multi-provider chat routing, streaming, model selection, fallback, and usage tracking.
- Dashboard and management APIs; API keys, authentication, provider settings, and usage tracking.
- RTK input compression, Caveman, Ponytail, and ADHD response styles; prompt-injection protection.
- SQLite storage. PostgreSQL (supported by 9router-go) is not available: a `postgres://` DSN is refused at startup.
- CLI for serving, daemon/service management, diagnostics, database export/import, load tests, and MITM proxy management.
- Outbound proxy support and auto-update commands.

## Quick start

Built and tested with Rust 1.100 (edition 2024). From the repository root:

```sh
cargo build --release -p nr-server
./target/release/rs-router serve
```

By default, the server listens on port `20130`, binds all interfaces when `HOST` and `BIND_ADDR` are unset, and stores state under `~/.9router`. The default dashboard password is `123456`; remote login with that default is blocked, but set `INITIAL_PASSWORD` or change the password locally before exposing the dashboard publicly. For local-only access, set `HOST=127.0.0.1`. Check readiness with:

```sh
curl http://127.0.0.1:20130/health
```

Run `./target/release/rs-router --help` for supported commands and options.

## Configuration

Non-empty process environment values take precedence over `.env`; missing values use defaults. `.env` is read from the working directory and beside the executable.

| Variable | Meaning | Default |
| --- | --- | --- |
| `HOST` | Bind address; empty binds all interfaces. `BIND_ADDR` is fallback. | all interfaces |
| `PORT` | Listen port; invalid or zero values use default. | `20130` |
| `DATA_DIR` | Application data directory. | `~/.9router` |
| `DB_PATH` | SQLite file or directory; directory resolves to a known DB file. | `DATA_DIR/db/data.sqlite` |
| `DATABASE_URL` | SQLite file path; overrides `DB_PATH`. PostgreSQL DSNs are refused. | unset |
| `INITIAL_PASSWORD` | Initial dashboard password. | unset |
| `JWT_SECRET` | JWT secret; generated and persisted if absent. | generated |
| `API_KEY_SECRET` | API-key signing secret. | built-in default |
| `MACHINE_ID_SALT` | Machine-ID derivation salt. | built-in default |
| `RTK_ENABLED` | Enable RTK input compression. | `true` |
| `CAVEMAN_ENABLED` | Enable Caveman response style. | `false` |
| `PONYTAIL_ENABLED` | Enable Ponytail response style. | `false` |
| `ADHD_ENABLED` | Enable action-first response style. | `false` |
| `AUTO_UPDATE` | Enable automatic updates. | `false` |
| `INJECTION_GUARD_DISABLED` | Disable prompt-injection detector. | `false` (guard enabled) |
| `ALLOW_PRIVATE_NETWORKING` | Allow connections to private/reserved network addresses. Other values disable this access. | enabled |
| `SEAT_ATTEMPT_BUDGET_MS` | Seat-attempt budget in milliseconds. | `0` |
| `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` | Proxy for outbound traffic; lowercase forms also supported. | unset |
| `STRICT_SSL` | HTTP-stack TLS setting. | unset |
| `FORCE_FALLBACK_ON_ALL_UNAVAILABLE` | HTTP-stack fallback setting. | unset |
| `MAX_JSON_BODY_SIZE_MB` | HTTP-stack JSON body limit. | unset |
| `FETCH_CONNECT_TIMEOUT_MS` | HTTP-stack fetch connect timeout. | unset |
| `MINIMAX_CODE_RESPONSE_HEADERS_TIMEOUT_MS` | Minimax Code response-header timeout. | unset |
| `LOG_FILE` | File destination for application logs. | stderr |

Proxy variables and the listed HTTP-stack settings are also read from `.env` and exported for outbound clients.

## Data directory

Default path: `~/.9router`. Set `DATA_DIR` to place it elsewhere. The application creates runtime files as needed:

- `db/data.sqlite` — default SQLite database.
- `jwt-secret`, `machine-id` — generated persistent secrets.
- `auth/cli-secret` — CLI authentication secret.
- `run/gateway.pid`, `run/gateway.log` — background daemon PID and log.

Keep this directory private and back it up before migration or replacement.

## Performance

One machine (20 threads, 16 GB, Linux 6.18), mock upstream that answers after 5 ms, 5 rounds with the routers taking
turns. Median of the rounds; every round and the ranges are in [`docs/BENCHMARK.json`](docs/BENCHMARK.json). No request
failed on any router.

| | 9Router 0.6.3 (Node) | 9router-go 1.9.20-exp.6 | rs-router |
| --- | --- | --- | --- |
| Start to first reply | 326 ms | 102 ms | 62 ms |
| Memory, idle after 30 s | 116 MiB | 63 MiB | 34 MiB |
| Memory, peak under load | 567 MiB | 116 MiB | 75 MiB |
| Requests/s, 100 parallel streams | 468 | 2,975 | 6,599 |
| p50 / p99, 100 parallel streams | 207 / 622 ms | 32 / 54 ms | 15 / 21 ms |
| p50 / p99, one request at a time | 8.6 / 20.5 ms | 7.2 / 8.3 ms | 7.7 / 8.5 ms |
| CPU per request, 100 parallel streams | 2.13 ms | 0.84 ms | 1.57 ms |
| Size on disk | 92.5 MiB | 53.9 MiB | 61.1 MiB |

9router-go is slightly faster for a single request and uses about half the CPU per request; rs-router uses less memory
and keeps latency lower under parallel load. With a real provider the model's own seconds dominate all of these.
At full speed all three drop part of the usage history (rows kept of 30,201: Node 21,254, Go 16,689, rs-router 20,202);
rs-router kept every row up to 4,100 requests/s.

## Install and run

See [installation options](docs/INSTALL.md) for a local installer, systemd user unit, and container build. See [migration guide](docs/MIGRATION.md) before switching an existing Busbar/9Router data directory.

## License and credits

MIT, see [LICENSE](LICENSE). rs-router is a Rust port of [9router-go](https://github.com/luqman-v1/9router-go) by Luqmanul Hakim, including its Svelte dashboard. 9router-go is itself a port of [9router](https://github.com/decolua/9router) by decolua and contributors. Both are MIT licensed and their copyright notices are kept in LICENSE.
