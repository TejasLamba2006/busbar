# Install rs-router

## Busbar 2 beta from npm

For Linux (glibc 2.34 or newer for the app window; the server runs on any), macOS and Windows x64:

```sh
npm install -g busbar-ai@beta
busbar start      # server in the background, http://localhost:20128
busbar --app      # dashboard in its own window, starts the server when needed
```

It uses the same data directory as Busbar 1.x (`~/.busbar`, on Windows `%APPDATA%\busbar`). Back that directory up and
read the [migration guide](MIGRATION.md) first. The app window needs WebKitGTK 4.1 on Linux and WebView2 on Windows;
without them the dashboard still works in a browser. Update with `npm install -g busbar-ai@beta` after `busbar stop`.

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

Built and tested with Rust 1.100 (edition 2024). From the repository root:

```sh
cargo build --release -p nr-server
./target/release/rs-router serve
```

Server defaults and data files are documented in the [README](../README.md).

## User-local install

Run the installer from a clone of this repository:

```sh
bash packaging/install.sh
```

It builds `nr-server` in release mode and installs `rs-router` to `~/.local/bin/rs-router`. Ensure `~/.local/bin` is in `PATH`.

## systemd user service

Install the binary first. This checked-in unit uses the same `rs-router.service` identity, `rs-router serve` command, restart policy, and binary-directory working directory as `rs-router service install`, with a loopback bind override for safety:

```sh
mkdir -p ~/.config/systemd/user
cp packaging/rs-router.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now rs-router.service
```

Inspect logs with `journalctl --user -u rs-router.service`. The unit starts `rs-router serve`, binds `127.0.0.1`, and uses `~/.9router` by default. `rs-router service install` generates this unit with `HOST=127.0.0.1` when `HOST` and `BIND_ADDR` are unset. To run after logout, enable lingering with `loginctl enable-linger "$USER"` where supported.

## Docker

Build from the repository root and run with a persistent data mount:

```sh
docker build -f packaging/Dockerfile -t rs-router .
docker run --rm -p 20130:20130 -v rs-router-data:/data -e DATA_DIR=/data rs-router
```

The image binds to all container interfaces by default. Keep the data volume for database and generated secrets. Set `INITIAL_PASSWORD` or change the default `123456` password locally before exposing the dashboard publicly; remote login with the unchanged default is blocked.
