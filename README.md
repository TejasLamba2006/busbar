<img src="docs/images/banner.png" alt="Busbar" width="100%">

One /v1 endpoint in front of your LLM providers, on your own machine.

Busbar serves OpenAI-compatible chat and model APIs, picks the provider account for each request, and falls back to
the next one when an account fails. It includes account management, streaming, token-saver tools and a web dashboard.
It listens on port `20128` and keeps its data in `~/.busbar`.

This branch is Busbar 2, the Rust version. Read the [migration guide](docs/MIGRATION.md) when moving from an older release.

## What Busbar does

Busbar runs an AI gateway on your machine. It routes compatible requests to configured provider connections and exposes a dashboard for managing connections, API keys, settings, model combos, and usage.

- Supports OpenAI Chat Completions and Anthropic Messages requests, including streaming.
- Routes requests through provider accounts and records usage for the dashboard.
- Includes RTK input compression, optional Caveman, Ponytail, and ADHD response styles, and an enabled-by-default prompt-injection guard.
- Provides CLI commands for running and managing the server, checking status, diagnosing connection problems, and configuring Claude Code and Codex to use the gateway.
- Uses SQLite. Outbound HTTP proxy settings can be supplied through standard proxy environment variables.

## Install and start

Busbar 2 is published under the npm `beta` tag (a plain `npm install -g busbar-ai` installs version 1):

```sh
npm install -g busbar-ai@beta
```

Start Busbar with the interactive launcher or run it in the background:

```sh
busbar
busbar start
```

Open the dashboard at [http://localhost:20128](http://localhost:20128). The OpenAI-compatible API base URL is [http://localhost:20128/v1](http://localhost:20128/v1).

To open the dashboard in its own app window, run:

```sh
busbar --app
busbar --app --remote   # connect to a Busbar server elsewhere, without starting a local one
busbar --app --switch-server   # enter another server address and password
```

The npm packages cover Linux (x64, arm64), macOS (Intel, Apple silicon) and Windows (x64). The app window uses
WebKitGTK 4.1 on Linux, WebView2 on Windows and the system WebKit on macOS; see the [install guide](docs/INSTALL.md).
On a first start without Busbar data, an existing `~/.9router` is copied over and left unchanged.

## Use with Claude Code

Create or choose an API key in the dashboard, then set Claude Code to use Busbar:

```sh
export ANTHROPIC_BASE_URL=http://localhost:20128
export ANTHROPIC_AUTH_TOKEN='your-busbar-api-key'
claude
```

## Use with Codex and the OpenAI SDK

Configure Codex to use Busbar with its connection command:

```sh
busbar connect http://localhost:20128 --tools codex --api-key 'your-busbar-api-key'
```

The OpenAI SDK accepts the same base URL and key:

```python
from openai import OpenAI

client = OpenAI(base_url="http://localhost:20128/v1", api_key="your-busbar-api-key")
response = client.chat.completions.create(
    model="<provider/model-or-combo>",
    messages=[{"role": "user", "content": "Hello"}],
)
```

## Configuration

Busbar reads non-empty process environment variables before values from `.env` in the working directory. `DATA_DIR` is also read from a `.env` beside the executable.

| Variable | Meaning | Default |
| --- | --- | --- |
| `PORT` | Server port. | `20128` |
| `HOST` | Bind address. `BIND_ADDR` is used when `HOST` is empty. | All interfaces |
| `DATA_DIR` | Application data directory. | `~/.busbar`, or `%APPDATA%\busbar` on Windows |
| `DB_PATH` | SQLite file or directory. | `DATA_DIR/db/data.sqlite` |
| `DATABASE_URL` | SQLite file path. Takes precedence over `DB_PATH`; PostgreSQL DSNs are rejected. | Unset |
| `INITIAL_PASSWORD` | Initial dashboard password. | Unset |
| `MACHINE_ID_SALT` | Salt used to derive the machine ID. | Built-in default |
| `INJECTION_GUARD_DISABLED` | Disable the prompt-injection guard. | `false` |
| `SEAT_ATTEMPT_BUDGET_MS` | Seat-attempt budget in milliseconds. | `0` |
| `JWT_SECRET` | Dashboard session signing secret. When unset, Busbar loads or creates `DATA_DIR/jwt-secret`. | Unset |
| `API_KEY_SECRET` | Secret used to sign API keys. | Built-in default |
| `RTK_ENABLED` | Enable RTK input compression. | `true` |
| `CAVEMAN_ENABLED` | Enable Caveman response style. | `false` |
| `PONYTAIL_ENABLED` | Enable Ponytail response style. | `false` |
| `ADHD_ENABLED` | Enable action-first response style. | `false` |
| `AUTO_UPDATE` | Install new versions by itself, on Linux and macOS with `npm install -g`. Same as the switch in the dashboard settings. | `false` |
| `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` | Outbound proxy settings. Lowercase names are also read. | Unset |
| `STRICT_SSL`, `FORCE_FALLBACK_ON_ALL_UNAVAILABLE`, `MAX_JSON_BODY_SIZE_MB` | HTTP stack settings used by outbound requests. | Unset |
| `FETCH_CONNECT_TIMEOUT_MS`, `MINIMAX_CODE_RESPONSE_HEADERS_TIMEOUT_MS` | Outbound fetch timeout settings. | Unset |

The `--port <port>` and `--host <host>` options override configuration for a run. `--save-port` saves the selected port for later Busbar starts. All three go before the command: `busbar --port 3000 start`.

## Data directory

Busbar stores its SQLite database and runtime files in `~/.busbar` by default. On Windows it uses `%APPDATA%\busbar`. Set `DATA_DIR` to use another directory. The database defaults to `db/data.sqlite` inside that directory. Keep the directory private because it contains credentials and application state.

## Performance

One machine, 20 threads, 16 GB, Linux 6.18; mock upstream replied after 5 ms. Routers took turns for 5 rounds. Values are medians; all rounds and ranges are in [`docs/BENCHMARK.json`](docs/BENCHMARK.json). No request failed.

| Measurement | 9Router 0.6.3 (Node) | 9router-go 1.9.20-exp.6 | Busbar 2 beta |
| --- | ---: | ---: | ---: |
| Start to first reply | 326 ms | 102 ms | 62 ms |
| Memory, idle after 30 s | 116 MiB | 63 MiB | 34 MiB |
| Memory, peak under load | 567 MiB | 116 MiB | 75 MiB |
| Requests/s, 100 parallel streams | 468 | 2,975 | 6,599 |
| p50 / p99, 100 parallel streams | 207 / 622 ms | 32 / 54 ms | 15 / 21 ms |
| p50 / p99, one request at a time | 8.6 / 20.5 ms | 7.2 / 8.3 ms | 7.7 / 8.5 ms |
| CPU per request, 100 parallel streams | 2.13 ms | 0.84 ms | 1.57 ms |
| Size on disk | 92.5 MiB | 53.9 MiB | 61.1 MiB |

9router-go is slightly faster for a single request and uses about half the CPU per request; Busbar 2 beta uses less memory and keeps latency lower under parallel load. With a real provider the model's own response time dominates these measurements.

At full speed all three drop part of the usage history. Of 30,201 rows, 9Router kept 21,254, 9router-go kept 16,689, and Busbar 2 beta kept 20,202; Busbar 2 beta kept every row up to 4,100 requests/s.

## Build from source

Build the dashboard (needs Bun), then the server, from the repository root:

```sh
(cd web && bun install && bun run build)
cargo build --release -p busbar-server
./target/release/busbar serve
```

The release binary is `target/release/busbar`.

## Install and migration

- [Install Busbar 2](docs/INSTALL.md)
- [Move from Busbar 1.x or import data from 9Router](docs/MIGRATION.md)

## License and credits

Busbar 2 is MIT licensed. It began as a fork of [9router-go](https://github.com/luqman-v1/9router-go) by Luqmanul Hakim, itself a port of [9router](https://github.com/decolua/9router) by decolua and contributors. Both upstream projects are MIT licensed; credits remain in [LICENSE](LICENSE).

