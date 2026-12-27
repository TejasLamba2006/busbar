# Busbar 2 (beta)

A local gateway that puts many LLM providers behind one OpenAI, Anthropic and Gemini compatible endpoint. Version 2 is
a rewrite in Rust; this package installs a native binary for your system.

```sh
npm install -g busbar-ai@next
busbar start      # server in the background
busbar --app      # dashboard in its own window
busbar status
busbar stop
```

Dashboard: `http://localhost:20128`. API: `http://localhost:20128/v1`.

Version 2 opens the data of Busbar 1.x in place. Copy the data directory (`~/.busbar`, on Windows `%APPDATA%\busbar`)
before the first start, and read the
[migration guide](https://github.com/TejasLamba2006/busbar/blob/rust-rewrite/docs/MIGRATION.md).

Set a password before you put the server behind a tunnel or a reverse proxy:
[how](https://github.com/TejasLamba2006/busbar/blob/rust-rewrite/docs/INSTALL.md#before-others-can-reach-the-server).

To go back to version 1: `busbar stop`, then `npm install -g busbar-ai@latest`.

MIT licensed. Built on [9router-go](https://github.com/luqman-v1/9router-go) and
[9router](https://github.com/decolua/9router).
