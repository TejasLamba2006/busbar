<img src="docs/images/banner.png" alt="Busbar. One /v1 endpoint in front of your LLM providers. Self-hosted." width="100%">

Busbar is an LLM gateway you run yourself. Your apps talk to one address, and Busbar picks one of your provider accounts for each request. When an account fails or hits its limit, Busbar sends the same request to the next one.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/request-path-dark.svg">
  <img src="docs/images/request-path-light.svg" alt="A request goes from your app to Busbar. Account 1 is rate limited and returns 429, so Busbar sends the same request to account 2, which answers. Account 3 is not needed." width="720">
</picture>

## Install

You need Node.js 18 or newer. Coming from version 1? Read the [migration guide](docs/MIGRATION.md) first.

```sh
npm install -g busbar-ai
busbar start
```

Open [http://localhost:20128](http://localhost:20128). The first visit asks you to set a password. Then add a provider account and create an API key. Your apps use that key with `http://localhost:20128/v1`.

Busbar accepts connections from other machines by default. Set `HOST=127.0.0.1` to keep it on this one, and read [what to do before others can reach the server](docs/INSTALL.md#before-others-can-reach-the-server).

The npm packages cover Linux (x64, arm64), macOS (Intel, Apple silicon) and Windows (x64). Docker, systemd and other ways to install are in the [install guide](docs/INSTALL.md).

## What a failed account looks like

<img src="docs/images/failover.gif" alt="The Timeline page of the Busbar dashboard. Two requests to the account named main turn red. Right after each one, a request to the account named backup starts and turns green." width="720">

This is the Timeline page of the dashboard. The account `main` refuses two requests (red), and `backup` answers both (green). The next request goes straight to `backup`, because `main` is still cooling down. Both accounts are fake, and the recording repeats one 10-second run. It redraws more often than the live page, which updates about twice a second.

## Connect your tools

### Claude Code

```sh
export ANTHROPIC_BASE_URL=http://localhost:20128
export ANTHROPIC_AUTH_TOKEN='your-busbar-api-key'
claude
```

### Codex

This writes Busbar into `~/.codex/config.toml`:

```sh
busbar connect http://localhost:20128 --tools codex --api-key 'your-busbar-api-key' \
  --model '<provider/model-or-combo>' --allow-insecure
```

`--allow-insecure` permits plain HTTP, and only to this machine. Add `--dry-run` to see the changes without making them. `busbar connect --help` lists all options.

### OpenAI SDK

```python
from openai import OpenAI

client = OpenAI(base_url="http://localhost:20128/v1", api_key="your-busbar-api-key")
response = client.chat.completions.create(
    model="<provider/model-or-combo>",
    messages=[{"role": "user", "content": "Hello"}],
)
```

## What it does

- **API formats.** Clients can use OpenAI Chat Completions, OpenAI Responses, Anthropic Messages or Gemini `generateContent`. Busbar translates between the client's format and the provider's, including streams.
- **Combos.** A combo is a list of models under one name. By default Busbar tries them in order. It can also rotate through them, start with the cheapest, or start with the least used.
- **API keys.** Each key can have its own rate limits, budget and list of allowed models.
- **Usage.** The dashboard shows requests, tokens and cost by provider, model, account and key.
- **Token saving.** RTK shortens long tool results before they go to the provider. It is on by default. The Caveman, Ponytail and ADHD response styles are off by default.
- **Guardrails.** You write policies that block a request or mask parts of it. A separate prompt-injection check is on by default. It only writes a warning to the log.

## Everyday commands

| Command | What it does |
| --- | --- |
| `busbar` | Opens the interactive launcher. |
| `busbar start`, `stop`, `restart`, `status` | Control the server in the background. |
| `busbar logs` | Prints the end of the background log. |
| `busbar doctor` | Finds out why the server cannot be reached. |
| `busbar service install` | Starts Busbar when the machine starts. |
| `busbar --app` | Opens the dashboard in its own window. |
| `busbar --app --remote` | Opens a Busbar server elsewhere, without starting a local one. |
| `busbar --app --switch-server` | Asks for another server address and password. |

The app window uses WebKitGTK 4.1 on Linux, WebView2 on Windows and the system WebKit on macOS.

## Speed

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/speed-dark.svg">
  <img src="docs/images/speed-light.svg" alt="Bar chart of 9router-go 1.9.22 and Busbar with 100 parallel streams. Requests per second: 2,460 and 11,320. p99: 69.0 ms and 14.9 ms. CPU time per request: 1.08 ms and 0.81 ms. Memory when idle: 59 MB and 40 MB. With one request at a time, p50 is 7.45 ms for both." width="720">
</picture>

| 100 parallel streams | 9router-go 1.9.22 | Busbar |
| --- | ---: | ---: |
| Requests per second | 2,460 | 11,320 |
| p50 / p99 | 38.3 / 69.0 ms | 8.4 / 14.9 ms |
| CPU time per request | 1.08 ms | 0.81 ms |
| Memory when idle | 59 MB | 40 MB |
| Usage rows saved, of 20,000 requests | 10,046 | 20,000 |

With one request at a time the two are equal, at a p50 of 7.45 ms each. A real provider takes far longer to answer than either gateway adds, so you will notice the difference only with many requests at once.

Measured on 29 December 2026 on one laptop with 20 threads. A mock provider on the same laptop answered after 5 ms. The two took turns for 4 rounds with request details off, and the table shows medians. No request failed. Busbar is the Linux x64 build of the code that becomes 2.0.0-beta.9. An older run that includes 9Router (Node) is in [`docs/BENCHMARK.json`](docs/BENCHMARK.json).

## Configuration

Busbar reads environment variables first, then `DATA_DIR/.env`, then a `.env` beside the executable. Empty values count as unset. `DATA_DIR` itself comes from the environment or from the `.env` beside the executable. A `.env` in the directory you run `busbar` from is ignored, so a project's `PORT` or `DATABASE_URL` cannot change your gateway.

| Variable | Meaning | Default |
| --- | --- | --- |
| `PORT` | Server port. | `20128` |
| `HOST` | Bind address. `BIND_ADDR` is used when `HOST` is empty. | All interfaces |
| `DATA_DIR` | Application data directory. | `~/.busbar`, or `%APPDATA%\busbar` on Windows |
| `DB_PATH` | SQLite file or directory. | `DATA_DIR/db/data.sqlite` |
| `DATABASE_URL` | SQLite file path. Takes precedence over `DB_PATH`. PostgreSQL addresses are rejected. | Unset |
| `INITIAL_PASSWORD` | Initial dashboard password. | Unset |
| `JWT_SECRET` | Signs dashboard sessions. When unset, Busbar loads or creates `DATA_DIR/jwt-secret`. | Unset |
| `RTK_ENABLED` | Shorten long tool results. | `true` |
| `CAVEMAN_ENABLED` | Caveman response style. | `false` |
| `PONYTAIL_ENABLED` | Ponytail response style. | `false` |
| `ADHD_ENABLED` | Action-first response style. | `false` |
| `INJECTION_GUARD_DISABLED` | Turn off the prompt-injection warnings in the log. | `false` |
| `AUTO_UPDATE` | Install new versions by itself, on Linux and macOS with `npm install -g`. Same as the switch in the dashboard settings. | `false` |
| `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` | Outbound proxy. Lowercase names are also read. | Unset |
| `STRICT_SSL` | A provider certificate that fails the check is an error. With `false` or `0`, Busbar tries once more without the check, for networks that replace certificates; others on the network can then read your keys and prompts. | Unset (checked) |
| `FORCE_FALLBACK_ON_ALL_UNAVAILABLE` | With `true`, Busbar keeps using accounts that are cooling down when no other is left. | Unset |
| `MAX_JSON_BODY_SIZE_MB` | Largest JSON request body, from 1 to 1024 MiB. | `10` |
| `FETCH_CONNECT_TIMEOUT_MS` | How long to wait for a provider's response headers. | 2 minutes |
| `MINIMAX_CODE_RESPONSE_HEADERS_TIMEOUT_MS` | The same wait, for MiniMax Code only. | Same as `FETCH_CONNECT_TIMEOUT_MS` |
| `SEAT_ATTEMPT_BUDGET_MS` | Time limit for retries on one account. `0` means no limit. | `0` |

`--port <port>` and `--host <host>` override these for one run, and `--save-port` keeps the port for later starts. All three go before the command: `busbar --port 3000 start`.

## Data directory and migration

Busbar keeps its SQLite database and runtime files in `~/.busbar`, or `%APPDATA%\busbar` on Windows. Keep this directory private, because it contains your provider credentials.

Busbar 2 uses the same directory as version 1. Back it up and read the [migration guide](docs/MIGRATION.md) before the first start. If there is no Busbar data yet, the first start copies an existing `~/.9router` and leaves the original unchanged.

## Build from source

You need Rust and Bun. Build the dashboard first, then the server, from the repository root:

```sh
(cd web && bun install && bun run build)
cargo build --release -p busbar-server
./target/release/busbar serve
```

## License and credits

Busbar 2 is MIT licensed. It began as a fork of [9router-go](https://github.com/luqman-v1/9router-go) by Luqmanul Hakim, itself a port of [9router](https://github.com/decolua/9router) by decolua and contributors. Both projects are MIT licensed, and their credits remain in [LICENSE](LICENSE).
