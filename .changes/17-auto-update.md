### feat: updates from the dashboard

- "Update now" installs the new version with npm and restarts Busbar into it, on Linux and macOS installations made with `npm install -g`.
- Add the "Automatic updates" switch in the settings, off by default. It checks npm every 6 hours and restarts when no chat request is running, after 10 minutes at the latest. `--auto-update` and `AUTO_UPDATE=true` do the same.
- A new version that does not start is replaced by the old one.
- The dashboard shows when npm has a newer version. A stable version is never moved to a beta.
- `busbar restart` and `busbar stop` find the running server again after `npm install -g` replaced its files.
