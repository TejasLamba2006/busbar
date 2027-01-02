# Install Busbar

## Busbar 2 from npm

Packages exist for Linux (x64, arm64), macOS (Intel, Apple silicon) and Windows (x64). The Linux server is statically
linked (musl). The app window needs WebKitGTK 4.1 on Linux (the Linux window binary is built on Ubuntu 22.04, so it
needs that system's glibc or newer) or WebView2 on Windows; macOS uses the system WebKit. Where no web engine is found
on Linux or Windows, the dashboard opens in a Chromium-based browser window when one is installed.

```sh
npm install -g busbar-ai
busbar start      # server in the background, http://localhost:20128
busbar --app      # dashboard in its own window, starts the server when needed
```

Busbar 2 uses the Busbar 1.x data directory (`~/.busbar`, or `%APPDATA%\busbar` on Windows). Back it up and read the
[migration guide](MIGRATION.md) before the first start. Update with the "Update now"
button in the dashboard, or with `npm install -g busbar-ai@latest` and `busbar restart`. On Windows run `busbar stop`
first. "Automatic updates" in the settings installs new versions by itself on Linux and macOS.

The same steps update a gateway installed with `busbar service install`: `busbar restart` restarts the service.
The entry records the data directory and port of the install, so run `busbar service install` again after you change
either, and once if a beta created the entry.

`--port`, `--host` and `--save-port` are global options; put them before the command. `busbar --port 3000 start` works; `busbar start --port 3000` does not. `--save-port` persists selected port in `port.json`.

## Before others can reach the server

Set `INITIAL_PASSWORD`, or sign in on the machine itself and change the password, **before** you put the server behind
a tunnel or a reverse proxy. A server without a password lets the machine's own user claim it, and a proxy on the same
machine that hides where a request came from looks like that user. Have the proxy pass the real host and address:

```nginx
proxy_set_header Host $host;
proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
proxy_set_header X-Forwarded-Proto $scheme;
```

## Build from source

Use a current stable Rust, and Bun for the dashboard. From the repository root:

```sh
(cd web && bun install && bun run build)
cargo build --release -p busbar-server
./target/release/busbar serve
```

Server defaults and data files are documented in the [README](../README.md).

## User-local install

Run the installer from a clone of this repository:

```sh
bash packaging/install.sh
```

It builds `busbar-server` in release mode and installs `busbar` to `~/.local/bin/busbar`. Ensure `~/.local/bin` is in `PATH`.
Build the dashboard first (see above), or the installed server has none.

## systemd user service

Install the binary first. The checked-in unit uses the `busbar.service` identity, starts `busbar serve`, restarts
always, and binds to loopback for safety. `busbar service install` also installs a platform-appropriate autostart
service; its generated systemd unit sets `HOST=127.0.0.1`.

```sh
mkdir -p ~/.config/systemd/user
cp packaging/busbar.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now busbar.service
```

Inspect logs with `journalctl --user -u busbar.service`. The checked-in unit uses `~/.busbar`. To run after logout,
enable lingering with `loginctl enable-linger "$USER"` where supported.

## Docker

Build the dashboard first (see above), then build from the repository root and run with a persistent data mount:

```sh
docker build -f packaging/Dockerfile -t busbar .
docker run --rm -p 20128:20128 -v busbar-data:/data -e DATA_DIR=/data -e INITIAL_PASSWORD='choose-a-password' busbar
```

The image binds to all container interfaces by default. Keep the data volume for the database and generated secrets.
Replace `choose-a-password` with your own. Without `INITIAL_PASSWORD` the password is `123456`, and a container sees your browser as remote;
remote login with the unchanged default is blocked.
