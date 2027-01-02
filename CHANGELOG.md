# Changelog

Pending entries live in `.changes/` and are spliced in above the released history when the
dashboard serves this file.

## [Unreleased]

## [v2.0.0-beta.11] - 2027-01-02

The last beta before 2.0.0.

#### Before you update

- Busbar no longer reads a `.env` in the folder you run it from. Move it to the data directory.
- If a beta created your service entry, run `busbar service install` once more. It now keeps your data directory and port.
- A large database that is mostly free space is compacted at the first start. That start can take a few minutes.

#### New

- Cleaner pages for models, accounts, quota, combos and providers. Lists are tables or single lines, and rarely used actions moved into menus.
- The Quota page lists every account, also the ones with no quota left, with the reset time when it is known.
- Select all and the batch actions only touch rows you can see.
- The playground has a searchable model picker, grouped by provider.
- Jarvislabs usage shows in the Quota Tracker.
- SSO has a "Test connection" button, and a setup from Busbar 1 is kept.

#### Fixed

- Accounts stay signed in: a connection test, a cancelled request or an open usage page could put an old token back.
- A backup now holds plans, session limits and credentials sealed with `ROUTER_MASTER_KEY`. A file that is not a backup is refused.
- A plan's model list also applies to images, audio, video and live speech.
- Reasoning tokens are billed once. Gemini thinking tokens count as output tokens. Stored history keeps its cost.
- An answer that breaks off ends with an error instead of looking complete.
- Chat and Responses clients see the input and cached tokens of Claude models, and `stop` works with them.
- Claude Code shows one thinking block instead of many small ones.
- The token saver leaves JSON and indentation in tool output alone. With caveman input compression off, your messages are sent as written.
- Changing the routing of one provider no longer resets the others, and renaming a combo keeps its budget and settings.
- Windows no longer needs the Visual C++ Redistributable, and the Docker image includes CA certificates.
- `busbar stop`, `restart` and `status` handle a Busbar that runs as a service.

Downloads for each system are attached below. With npm: `npm install -g busbar-ai@beta`.

## [v2.0.0-beta.10] - 2027-01-01

### Busbar 2

Busbar is rewritten in Rust. It opens your Busbar 1 database, so providers, API keys, combos, settings and usage history carry over.

#### Before you update

- Back up the data directory (`~/.busbar`, on Windows `%APPDATA%\busbar`) and read the [migration guide](https://github.com/TejasLamba2006/busbar/blob/rust-rewrite/docs/MIGRATION.md).
- If you use SSO, fill in "Allowed emails or domains" under Settings, Single Sign-On. Until then SSO logins are refused.
- A key with a budget of zero is refused. The migration guide has a command that lists such keys.
- When the global outbound proxy is down, requests fail. Busbar 1 sent them direct unless `strictProxy` was set.
- `qwen-web`, `muse-web`, `chatgpt-web`, `snowflake` and the `selfhosted-*` media providers are not available.
- Provider certificates are checked. `STRICT_SSL=false` turns that off, for a network that replaces certificates.
- Requests without a key are only taken from programs on the same machine, and only when `requireApiKey` is off.
- `/v1/batches` answers 501. Busbar 2 does not run batches.
- `busbar update`, `busbar show`, `busbar xai video` and `-v` are gone. Each one prints what to use instead, where there is something.

To go back: `busbar stop`, then `npm install -g busbar-ai@1`. If you set `ROUTER_MASTER_KEY`, restore your backup as well.

#### New

- `busbar --app` opens the dashboard in its own window. With `--remote` it connects to a Busbar server elsewhere.
- Connect a free provider and a combo named `free` fills itself with its models. `promo` does the same for promos.
- The Logs page filters by key, provider, status and duration, and searches messages and replies.
- The Usage page breaks costs down by key, provider and model, and exports CSV.
- "Update now" installs a new version from the dashboard on Linux and macOS. Automatic updates are off by default.
- A client who signs in with their key can use the models you gave that key. They see the use under Usage, and never your providers, credentials or addresses. They can add a Claude or Codex account of their own by signing in. You see it, and it stays off for your own keys until you turn it on.
- An account can have a limit for requests at the same time, with a short queue.
- Soniox and Smallest AI are new for speech, and Sarvam speaks too. The speech pages have a voice picker and every option a provider takes.
- Live speech over WebSocket: stream audio in and get text back, or stream text in and get audio back, with your Busbar key. It works with Soniox, Smallest AI, Sarvam and ElevenLabs, and Deepgram for transcription (not tested). The addresses are `/v1/audio/transcriptions/stream` and `/v1/audio/speech/stream`. These streams count as requests, but their cost shows as 0.
- Adaption Labs, bypassed.sh and Jarvislabs are new providers. "Sync Models" on a provider page fetches its current model list.
- Provider cards show how many connections you have, coloured by their state.
- Wellflow: the free model is `deepseek-v4.1-flash-1017-free`, and its page lists the limits and what an account needs for it.

#### Fixed

- Claude Code and other Anthropic-format clients work with more providers, including tool calls on Gemini.
- New GPT models work on every provider: a setting the model refuses is left out and the request sent again. On AWS Bedrock they can use tools.
- When one OpenRouter model is full, your other OpenRouter models keep working.
- The first piece of a streamed Claude answer carries the right model name and id for OpenAI-format clients.
- A refused request says which upstream error caused it and when the next try is.
- The token saver needs about 27 MB less memory: it loads a filter when your tool output first needs it.

Downloads for each system are attached below. With npm: `npm install -g busbar-ai@beta`.

## [v0.1.0] - 2026-12-19

### feat: Rust port of the 9router-go gateway

- First tagged build of the Rust gateway (`rs-router`), serving the same HTTP surface and dashboard as the Go server.
