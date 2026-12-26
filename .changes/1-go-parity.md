### fix: behaviour now matches 9router-go on every tested path

- Stream recovery, exclusive account leases, provider-level proxy pools, named tunnels and Claude Code's compact-model
  routing take effect; before, their settings were accepted and ignored.
- Streaming works for Kiro, Trae, Windsurf, Perplexity and both ACP lanes instead of arriving in one piece at the end.
- Image, video, search and embedding requests rotate accounts and respect cooldowns the way chat requests do.
- A MiniMax stream that recovers from an error is served instead of failing with a 502.
- CommandCode keeps images and the real finish reason, and an empty answer is retried.
- Backups import again, including older ZIP files, and restore only the sections you select.
- A switched-off jailbreak preset no longer hides the keyword rules of an active one.
- New command: `rs-router connect` points a coding tool at the gateway.
- A connection without a key is refused with a 401 instead of being called unauthenticated.
