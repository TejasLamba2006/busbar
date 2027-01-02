# Switching from Busbar / 9Router (Node) to Busbar 2

Busbar 2 opens the same SQLite database used by Busbar 1 (`<DATA_DIR>/db/data.sqlite`) and reads its related secrets.
Database structure is extended in place; nothing is exported or converted.

When `~/.busbar` does not yet contain a database, Busbar 2 automatically imports missing files from the legacy
`~/.9router` directory (Windows `%APPDATA%\9router`) on first start when using the default data directory. It does not modify the source; retain it
until the imported data has been verified. Stop the old server before first start so both processes do not write to one
SQLite database.
Dashboard password, API keys, providers, combos, settings and usage history carry over, and existing
dashboard sessions stay signed in. Busbar 2 uses `~/.busbar` by default. Back up this directory before migrating an existing Busbar install.
Busbar 2 also copies an existing database once, before it first opens it, to `db/pre-busbar-<timestamp>.sqlite`.

**Coming from Busbar, check these first.**

- Providers: Busbar's are served, except `qwen-web`, `muse-web` and `chatgpt-web` (they need a browser page), the
  `selfhosted-*` media providers, `snowflake` (its address needs an account name) and `utim`. The full list with reasons is
  printed by `node scripts/busbar_providers.mjs /path/to/Busbar-checkout`.
- SSO: a login at the identity provider is no longer enough. Fill in "Allowed emails or domains" (`ssoAllowedEmails`)
  under Settings, Single Sign-On; until then every SSO login is refused. The provider must mark the address as verified.
  In an SSO-only install the password works again until someone on the list has signed in with SSO.
- Bring the SQLite file, not a JSON backup. Busbar's JSON backup leaves out client accounts, budgets and request limits.
  If one is restored where the keys are unknown, the answer lists a warning per key, and keys that may belong to a
  client come back inactive.
- The global outbound proxy setting is honoured. When the proxy is down or its address is wrong, requests fail;
  Busbar 1 sends them direct unless `strictProxy` is set.
- Requests that Busbar 2 records do not count toward a key's budget in Busbar 1 if you go back.

Busbar 2 enforces Busbar's per-key rules, with one exception: a key with a budget of zero is refused with
`403 key_rule_refused`, because Busbar 2's native budget reads zero as "no limit". List the keys that will be refused:

```sh
sqlite3 -readonly ~/.busbar/db/data.sqlite "SELECT name FROM apiKeys
  WHERE json_extract(tokenSaverSettings, '$._limits.maxBudgetUsd') = 0"
```

No rows, or `no such column`, means there are none.

Busbar 2 enforces the endpoint list, budget, request limit, model access list and client account on a key. A key
with a model access list may call only the combos and models it names, matched on what the request resolves to (an
alias, a provider alias or another case of a listed model is the same target; a combo's member called by name is not).
Keys with a model access list or a client account reach only the routes that apply those rules; others, such as
`/v1/files`, `/v1/usage/*` and `/mcp`, answer `403 endpoint_not_allowed` when the key has a model
access list or client account. Independently of key rules, gateway-wide usage, files, Headroom, MCP, CLI
tool-status and model-catalog-sync routes reject all API keys, including unrestricted ones; dashboard sessions or the
CLI token are required. A key therefore cannot read shared usage or another caller's files.
With "Require API key" off (a stored `requireApiKey: false`), programs on the same machine are served without a key, as in
Busbar 1; a key that is valid keeps its limits. Requests from other machines, through a proxy or through a tunnel still need a
valid key. Busbar knows a proxy by the headers it adds or the host name it passes on, so leave the rule on behind one that
does neither, such as a plain TCP forward.
`/v1/batches` answers `501 batches_not_supported`: Busbar 2 does not run batches.
A client account's key uses the connections it owns (`ownerKeyId`, unless its owner switched them off with
`clientActive`). For a provider it has none of, it also uses the operator's connections, but only if the key has a model
access list. That list applies to the client's own connections too. A client without a list gets nothing of the operator's. The client's dashboard shows those
models under Usage only, never the operator's providers, credentials or addresses. The operator sees every connection a
client adds. It starts switched off for the operator's keys, and switching it on lets them use it. The client's own
disabled models apply. Differences from Busbar 1: a spent budget answers `402` instead of `429`, daily and monthly budgets reset at midnight in the server's
time zone instead of UTC, the request limit also counts calls such as `/v1/models`, a client's requests skip the
shared response caches, smart-strategy combos keep their stored order for a client key, and combos named in an
access list also work on the embeddings, rerank and systemone endpoints. A limit set in Busbar 2's own columns wins.

Busbar 2 reads `.env` from the data directory and from beside the executable, never from the directory you run it in. If
you kept settings in a working-directory `.env` (a beta did read it), move that file to the data directory.

What the first start changes in the database (safe to run again on every boot):

- missing columns are added with `ALTER TABLE ... ADD COLUMN` (for example `providerConnections.secretCiphertext`,
  `apiKeys.rateLimitRPM`, `combos.matchRules`);
- missing tables and indexes are created (`plans`, `teams`, `audit_log`, `thoughtSignatures`, ...).

No column is dropped, renamed or retyped. While it runs, Busbar 2 deletes expired Gemini thought signatures and old
request details, as Busbar 1 did. Busbar 1 ignores the extra columns and tables. The
credential sealing exception to rollback compatibility is described below.

## 1. Install Busbar 2

```sh
npm install -g busbar-ai@beta      # 2.0.0 itself will carry the tag `latest`
busbar --version
```

To build from source instead (requires a current stable Rust, and Bun for the dashboard):

```sh
(cd web && bun install && bun run build)
cargo build --release -p busbar-server        # produces target/release/busbar
./target/release/busbar --version
```

The CLI's `--port` is a global option and goes before the command: `busbar --port 3000 start` works; `busbar start --port 3000` does not. Set `PORT=3000` before launch to select another listener port; `--save-port` before the command also saves it to `port.json`.

## 2. Stop the old app

Stop the old Node app completely before starting Busbar 2. SQLite runs in WAL mode, and two writers on one file during
the switch will lose usage rows. Also stop Go-based 9Router before Busbar 2's first-start import.

```sh
# whichever way you started it, for example:
systemctl --user disable --now busbar.service  # if an old systemd unit exists
pkill -x busbar                                  # stop any remaining old process
ss -ltn | grep -E ':20128\b'                   # must print nothing
```

## 3. Back up

Back up the whole directory, not only the `.sqlite` file, so `-wal` / `-shm` sidecars, `jwt-secret` and `machine-id`
stay together. The first-start importer takes a consistent SQLite snapshot including WAL.
If `~/.busbar` exists, back it up before first start using a new backup name for every migration:

```sh
if [ -d ~/.busbar ]; then cp -a ~/.busbar ~/.busbar.bak-$(date +%Y%m%d-%H%M%S); fi
```

The first-start import copies the legacy directory without modifying it. After the old app has stopped cleanly, its WAL
is already folded into `data.sqlite`.

## 4. Start Busbar 2 with the migrated data

The default data directory is `~/.busbar` (Windows `%APPDATA%\busbar`). To use another directory, set `DATA_DIR`:

```sh
DATA_DIR=$HOME/.busbar busbar serve
```

or work on a copy first (recommended for the first run):

```sh
cp -a ~/.busbar ~/.busbar-migration-test
DATA_DIR=$HOME/.busbar-migration-test busbar serve
```

Settings (environment variables):

| Variable | Default | Note |
| --- | --- | --- |
| `DATA_DIR` | `~/.busbar` (Windows `%APPDATA%\busbar`) | Data directory; defaults to the Busbar 2 directory. |
| `HOST` | empty (all interfaces) | Use `127.0.0.1` unless you want LAN access; `BIND_ADDR` is used if `HOST` is empty. |
| `PORT` | `20128` | Default listener port. |
| `DATABASE_URL` / `DB_PATH` | `<DATA_DIR>/db/data.sqlite` | `DATABASE_URL` takes precedence; `DB_PATH` selects a SQLite file. PostgreSQL database access is not supported. |
| `ROUTER_MASTER_KEY` | unset | Enables credential sealing, see below. 32 bytes in base64 (`openssl rand -base64 32`); any other value leaves sealing off, with a warning in the log. |
| `INITIAL_PASSWORD` | unset | Used only while no dashboard password is stored. |
| `STRICT_SSL` | unset (checked) | A provider certificate that fails the check is an error. If your network replaces certificates, `false` or `0` makes Busbar try once more without the check; others on the network can then read your keys and prompts. |
| `JWT_SECRET` | `<DATA_DIR>/jwt-secret` | Leave unset to keep the existing secret and sessions. |

Credential sealing: with `ROUTER_MASTER_KEY` unset, provider credentials stay in plaintext in
`providerConnections.data`, exactly as before. With it set, the first start seals every plaintext credential into
the `*WrappedDEK` / `*Ciphertext` columns and removes it from `data`, after writing a backup next to the database
(`pre-vault-<timestamp>.sqlite`). Busbar 1 cannot read sealed credentials, so do not set the key if you want to keep
the option of going back without restoring the backup.

## 5. Verify

Start it and check, in this order (replace the port if you changed it). In these commands, substitute your configured port for `20128` if needed:

```sh
curl -s localhost:20128/api/health                       # {"status":"ok",...}

# dashboard login with the existing password (123456 if you never changed the default)
curl -s -c /tmp/busbar.cj -H 'content-type: application/json' \
     -d '{"password":"YOUR_PASSWORD"}' localhost:20128/api/auth/login

curl -s -b /tmp/busbar.cj localhost:20128/api/connections # your connections
curl -s -b /tmp/busbar.cj localhost:20128/api/keys         # your API keys
curl -s -b /tmp/busbar.cj localhost:20128/api/combos
curl -s -b /tmp/busbar.cj 'localhost:20128/api/usage/stats?period=all'

# an OpenAI-compatible call with one of your existing keys
curl -s localhost:20128/v1/chat/completions \
     -H 'Authorization: Bearer sk-YOUR-KEY' -H 'content-type: application/json' \
     -d '{"model":"YOUR_COMBO_OR_PROVIDER/MODEL","messages":[{"role":"user","content":"hi"}]}'
```

Then open the dashboard in a browser. A tab that was already signed in to Busbar keeps its session (the existing
`jwt-secret` is reused); changing the password signs every older session out.

Expected: the log shows no schema error, the row counts match what Busbar showed, and the chat call reaches the
provider and a new row appears in `usageHistory`.

## 6. Run it as a service (systemd --user)

`~/.config/systemd/user/busbar.service`:

```ini
[Unit]
Description=Busbar gateway
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=%h/.local/bin/busbar serve
Environment=DATA_DIR=%h/.busbar
Environment=HOST=127.0.0.1
Environment=PORT=20128
# Optional secrets, one KEY=value per line, chmod 600:
# EnvironmentFile=%h/.config/busbar.env
Restart=on-failure
RestartSec=3
# SIGTERM drains in-flight streams and flushes API key usage counters before exit.
KillSignal=SIGTERM
TimeoutStopSec=30

[Install]
WantedBy=default.target
```

```sh
systemctl --user daemon-reload
systemctl --user enable --now busbar.service
journalctl --user -u busbar.service -f
loginctl enable-linger "$USER"      # keep it running when you are logged out
```

## Rollback

1. `systemctl --user stop busbar.service` (or Ctrl-C the foreground process).
2. Install and start Busbar 1 again on the same `~/.busbar`. This works as long as `ROUTER_MASTER_KEY` was never set:
   the added columns and tables are ignored by Busbar 1, and rows written by Busbar 2 (usage, keys, combos) are in
   the schema Busbar 1 already uses.
3. If sealing was enabled, or you want the exact pre-switch state, restore the backup instead:

```sh
systemctl --user stop busbar.service
mv ~/.busbar ~/.busbar-busbar2-run
cp -a ~/.busbar.bak-YYYYMMDD-HHMMSS ~/.busbar
```

Anything recorded after the backup (usage, new keys) stays in `~/.busbar-busbar2-run`.
