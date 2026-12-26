# Parity with 9router-go

Reference: [9router-go](https://github.com/luqman-v1/9router-go). rs-router serves the same HTTP API, dashboard and SQLite
file. Where the two disagree, 9router-go is right and the difference is a bug, except for the items below.

Detailed ledgers: [`WIRING.md`](WIRING.md) (which code production reaches), [`ROUTE_DIFF.md`](ROUTE_DIFF.md) (both servers
answering the same requests), and `*_PORTED.md` in the crates (ported Go tests, file by file).

## Not included

The API answers these with an explicit error or "unavailable", never with a made-up success.

- PostgreSQL. A `postgres://` DSN stops the start with a message; only SQLite works.
- The system tray window. `rs-router` runs as a terminal program or a background service.
- Go's `net/http/pprof` endpoints; they expose Go's own runtime.

## Deliberate differences

- `/changelog` falls back to the notes built into the binary. Go downloads the notes of its own repository.
- The Codex quota probe leaves through the connection's proxy or relay. Go dials it directly.
- `rs-router update` and automatic updates do nothing until `UPDATE_REPO` names a repository, and only accept
  `rs-router` assets with a matching checksum. The binary can never replace itself with 9router-go.
- Replies are sent with `TCP_NODELAY`.
- Up to 4096 usage writes wait in memory (Go: 256), written in batches. Beyond that both drop rows and log a warning.
- A custom JSON or AutoClaw call is sent to the upstream once, whatever the transport does.
- A connection edit with an unreadable `data` value keeps the stored credentials.
- A Claude/Anthropic connection with an `sk-ant-oat…` token always uses the Messages wire and the Claude Code shaping,
  whatever the base URL (a gateway or a test host). Go converts a Chat or Responses body to Messages only on
  `https://api.anthropic.com/v1/messages`; elsewhere it sends the body as Chat Completions.
- The first-user-message build hash samples UTF-8 bytes as Go does. The JS CLI samples UTF-16 units, which differs only
  for non-ASCII text in the first 21 positions.
- A gateway fault (500) from the upstream files the dashboard cooldown badge but does not lock the account's model for
  five minutes. Go also writes that per-model lock (`recordModelCooldown`), which takes a provider with a single
  account offline for the model after one 500. A 502/503/504 or a 429 still locks the model as in Go.
- The Claude Code body is shaped and signed (`cch`) inside the executor, after every conversion, instead of in the
  chat layer. The signature covers the bytes that are sent.
- rs-router sends its own TLS handshake (rustls). Go reproduces the Claude Code handshake (`claude_code_wire.go`); this
  cannot be done with rustls and is not attempted. Anthropic can tell the two apart at the TLS layer.

## Known gaps

- `AdoptRequiredClaudeCodeVersion` (adopting a version from a `claude_code_version_too_old` 400) is not ported: Go has no
  production caller for it either.
- Antigravity admission runs before the project-id probe, in Go after it.
- Providers that need a browser session or a vendor CLI are tested against mock servers only: ChatGPT, DeepSeek, Gemini,
  Grok and Perplexity web, Cursor, Windsurf, Trae, Kiro, Qoder, CodeBuddy, WorkBuddy, OpenCode ACP, Antigravity ACP.
- Every Go test has a Rust counterpart or a stated reason in `docs/waivers/*.json` (live accounts, Windows, PostgreSQL, Go
  runtime internals). `python3 scripts/go_test_inventory.py` prints the count per crate; older ports are matched by name.
- A dashboard file request for several byte ranges gets the whole file; Go answers with a multipart body.
- Media requests retry the remaining accounts in the order chosen for the first try; Go selects again for every try.

## Background jobs

Always on: OAuth token refresh, retention, audit trail, stall recorder, model catalog sync, live catalog prewarm, CLI
version refresh (Claude Code and Codex), daily database backup (`autoBackupEnabled`, on by default as in Go; the files hold
credentials and are readable by the owner only).

Off until enabled in the settings: model health checks, Qoder and MiniMax check-ins, Claude and Codex auto-ping, jailbreak
list sync, Uptime Kuma heartbeat, webhooks, automatic updates. Gemini Web cookie rotation runs only while a Gemini Web
account is active, the tunnel watchdog only while a tunnel is enabled.
