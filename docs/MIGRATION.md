# Switching from Busbar / 9Router (Node) to rs-router

rs-router opens the same SQLite file the Node app uses (`<DATA_DIR>/db/data.sqlite`) and reads the same
`jwt-secret`, `machine-id` and `freebuff-device-key.json` next to it. Nothing is exported or converted.
Dashboard password, API keys, providers, combos, settings and usage history carry over, and existing
dashboard sessions stay signed in.

**Coming from Busbar, check these first.**

- Providers: Busbar's are served, except `qwen-web`, `muse-web` and `chatgpt-web` (they need a browser page), the
  `selfhosted-*` media providers, and eleven whose address names no chat endpoint in Busbar either. The full list with
  reasons is printed by `node scripts/busbar_providers.mjs`.
- Bring the SQLite file, not a JSON backup. Busbar's JSON backup leaves out client accounts, budgets and request limits.
  If one is restored where the keys are unknown, the answer lists a warning per key, and keys that may belong to a
  client come back inactive.
- The global outbound proxy setting is honoured. When the proxy is down or its address is wrong, requests fail;
  Busbar sends them direct unless `strictProxy` is set.
- Requests that rs-router records do not count toward a key's budget in Busbar if you go back.

Busbar's per-key rules are enforced, with one exception: a key with a budget of zero is refused with
`403 key_rule_refused`, because rs-router's own budget reads zero as "no limit". List the keys that will be refused:

```sh
sqlite3 -readonly ~/.busbar/db/data.sqlite "SELECT name FROM apiKeys
  WHERE json_extract(tokenSaverSettings, '$._limits.maxBudgetUsd') = 0"
```

No rows, or `no such column`, means there are none.

Busbar's endpoint list, budget, request limit, model access list and client account on a key are enforced. A key
with a model access list may call only the combos and models it names, matched on what the request resolves to (an
alias, a provider alias or another case of a listed model is the same target; a combo's member called by name is not).
Keys with a model access list or a client account reach only the routes that apply those rules; others, such as
`/v1/files`, `/v1/batches`, `/v1/usage/*` and `/mcp`, answer `403 endpoint_not_allowed`.
A client account's key uses only the connections it owns (`ownerKeyId`, unless its owner switched them off with
`clientActive`), the operator's keys never use those, and the client's own disabled models apply. Differences from
Busbar: a spent budget answers `402` instead of `429`, daily and monthly budgets reset at midnight in the server's
time zone instead of UTC, the request limit also counts calls such as `/v1/models`, a client's requests skip the
shared response caches, smart-strategy combos keep their stored order for a client key, and combos named in an
access list also work on the embeddings, rerank and systemone endpoints. A limit set in rs-router's own columns wins.

What the first start changes in the database (additive only, safe to run again on every boot):

- missing columns are added with `ALTER TABLE ... ADD COLUMN` (for example `providerConnections.secretCiphertext`,
  `apiKeys.rateLimitRPM`, `combos.matchRules`);
- missing tables and indexes are created (`plans`, `teams`, `audit_log`, `thoughtSignatures`, ...);
- legacy provider id `ollama-cloud` is rewritten to `ollama`, except in a database Busbar has opened, which still uses it.

No column is dropped, renamed or retyped and no row is deleted. Node ignores the extra columns and tables, so
the database stays usable by the old app (see Rollback for the one exception).

## 1. Build or install the binary

```sh
cargo build --release -p nr-server        # produces target/release/rs-router
install -Dm755 target/release/rs-router ~/.local/bin/rs-router
rs-router --version
```

## 2. Stop the old app

Stop Busbar / 9Router completely. SQLite runs in WAL mode, and two writers on one file during the switch will
lose usage rows.

```sh
# whichever way you started it, for example:
systemctl --user stop busbar.service      # or: pkill -f busbar
ss -ltn | grep -E ':(20128|20130)\b'       # must print nothing
```

## 3. Back up

```sh
cp -a ~/.busbar ~/.busbar.bak-$(date +%Y%m%d-%H%M%S)
```

Copy the whole directory, not only the `.sqlite` file: `-wal` / `-shm` sidecars, `jwt-secret` and `machine-id`
must stay together. After the old app has stopped cleanly the WAL is already folded into `data.sqlite`.

## 4. Point rs-router at the data

Either use the Busbar directory in place:

```sh
DATA_DIR=$HOME/.busbar rs-router serve
```

or work on a copy first (recommended for the first run):

```sh
cp -a ~/.busbar ~/.rs-router-data
DATA_DIR=$HOME/.rs-router-data rs-router serve
```

Settings (environment variables, same names as 9router-go):

| Variable | Default | Note |
| --- | --- | --- |
| `DATA_DIR` | `~/.9router` | Set it to `~/.busbar`; the default is not Busbar's directory. |
| `HOST` | empty (all interfaces) | Use `127.0.0.1` unless you want LAN access. |
| `PORT` | `20130` | Node 9Router listens on `20128`. Set `PORT=20128` if your clients still point there. |
| `DB_PATH` / `DATABASE_URL` | `<DATA_DIR>/db/data.sqlite` | Only set to move the database file. |
| `ROUTER_MASTER_KEY` | unset | Enables credential sealing, see below. |
| `INITIAL_PASSWORD` | unset | Used only while no dashboard password is stored. |
| `JWT_SECRET` | `<DATA_DIR>/jwt-secret` | Leave unset to keep the existing secret and sessions. |

Credential sealing: with `ROUTER_MASTER_KEY` unset (Busbar default) provider credentials stay in plaintext in
`providerConnections.data`, exactly as before. With it set, the first start seals every plaintext credential into
the `*WrappedDEK` / `*Ciphertext` columns and removes it from `data`, after writing a backup next to the database
(`pre-vault-<timestamp>.sqlite`). Node cannot read sealed credentials, so do not set the key if you want to keep
the option of going back without restoring the backup.

## 5. Verify

Start it and check, in this order (replace the port if you changed it):

```sh
curl -s localhost:20130/api/health                       # {"status":"ok",...}

# dashboard login with the existing password (123456 if you never set one)
curl -s -c /tmp/rs.cj -H 'content-type: application/json' \
     -d '{"password":"YOUR_PASSWORD"}' localhost:20130/api/auth/login

curl -s -b /tmp/rs.cj localhost:20130/api/connections    # your connections
curl -s -b /tmp/rs.cj localhost:20130/api/keys           # your API keys
curl -s -b /tmp/rs.cj localhost:20130/api/combos
curl -s -b /tmp/rs.cj 'localhost:20130/api/usage/stats?period=all'

# an OpenAI-compatible call with one of your existing keys
curl -s localhost:20130/v1/chat/completions \
     -H 'Authorization: Bearer sk-YOUR-KEY' -H 'content-type: application/json' \
     -d '{"model":"YOUR_COMBO_OR_PROVIDER/MODEL","messages":[{"role":"user","content":"hi"}]}'
```

Then open the dashboard in a browser. A tab that was already signed in to Busbar keeps its session (the existing
`jwt-secret` is reused); changing the password signs every older session out.

Expected: the log shows no schema error, the row counts match what Busbar showed, and the chat call reaches the
provider and a new row appears in `usageHistory`.

## 6. Run it as a service (systemd --user)

`~/.config/systemd/user/rs-router.service`:

```ini
[Unit]
Description=rs-router (9Router-compatible gateway)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=%h/.local/bin/rs-router serve
Environment=DATA_DIR=%h/.busbar
Environment=HOST=127.0.0.1
Environment=PORT=20128
# Optional secrets, one KEY=value per line, chmod 600:
# EnvironmentFile=%h/.config/rs-router.env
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
systemctl --user enable --now rs-router.service
journalctl --user -u rs-router.service -f
loginctl enable-linger "$USER"      # keep it running when you are logged out
```

Disable the old unit so both never start together: `systemctl --user disable --now busbar.service`.

## Rollback

1. `systemctl --user stop rs-router.service` (or Ctrl-C the foreground process).
2. Start Busbar again on the same `~/.busbar`. This works as long as `ROUTER_MASTER_KEY` was never set: the
   added columns and tables are ignored by Node, and rows written by rs-router (usage, keys, combos) are in the
   schema Node already uses.
3. If sealing was enabled, or you want the exact pre-switch state, restore the backup instead:

```sh
systemctl --user stop rs-router.service
mv ~/.busbar ~/.busbar.rs-router-run
cp -a ~/.busbar.bak-YYYYMMDD-HHMMSS ~/.busbar
```

Anything recorded after the backup (usage, new keys) stays in `~/.busbar.rs-router-run`.

Running as Busbar, rs-router marks a database as Busbar's (`_meta.backupSchemaVersion`), so its keys never act as
the owner even under another program name. An existing mark is kept; a database rs-router created gets `0`, so
Node takes its usual pre-upgrade backup when it first opens it.
