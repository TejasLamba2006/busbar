# Busbar 2 (beta)

A local gateway that puts many LLM providers behind one OpenAI, Anthropic and Gemini compatible endpoint. Version 2 is
a rewrite in Rust. The package installs the native server and app binaries for Linux (x64, arm64), macOS (Intel, Apple
silicon) and Windows (x64).

```sh
npm install -g busbar-ai@beta
busbar start      # server in the background
busbar --app      # dashboard in its own window
busbar --app --remote   # window for a Busbar server elsewhere, no local server
busbar --app --switch-server   # enter another server address and password
busbar status
busbar stop
```

The CLI's `--port` option is global and must come before the command: `busbar --port 3000 start` works;
`busbar start --port 3000` does not. `--host` and `--save-port` also go before the command. See the [install guide](https://github.com/TejasLamba2006/busbar/blob/rust-rewrite/docs/INSTALL.md#busbar-2-beta-from-npm) for platform requirements and install details.

Dashboard: `http://localhost:20128`. API: `http://localhost:20128/v1`.

Version 2 uses `~/.busbar` (on Windows `%APPDATA%\busbar`). Back up the data directory before first start and read
the [migration guide](https://github.com/TejasLamba2006/busbar/blob/rust-rewrite/docs/MIGRATION.md). Without Busbar data there, the first start copies an existing
`~/.9router` and leaves it unchanged. The app window needs WebKitGTK 4.1 on Linux or WebView2 on Windows; macOS has
what it needs. Without them, use the browser dashboard.

Set a password before you put the server behind a tunnel or a reverse proxy:
[how](https://github.com/TejasLamba2006/busbar/blob/rust-rewrite/docs/INSTALL.md#before-others-can-reach-the-server).

To go back to version 1: `busbar stop`, then `npm install -g busbar-ai@latest`.

MIT licensed. Based on [9router-go](https://github.com/luqman-v1/9router-go) and
[9router](https://github.com/decolua/9router), with thanks to their authors and contributors.
