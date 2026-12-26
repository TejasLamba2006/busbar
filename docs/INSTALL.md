# Install rs-router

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
