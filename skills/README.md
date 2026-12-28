# Busbar agent skills

A skill tells an AI agent (Claude, Cursor, ChatGPT, your own) how to call Busbar. Paste a link to your agent and it reads the rest.

| Capability | Link |
|---|---|
| Setup, start here | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar/SKILL.md |
| Chat and code | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar-chat/SKILL.md |
| Images | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar-image/SKILL.md |
| Video (xAI Grok Imagine) | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar-video/SKILL.md |
| Text to speech | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar-tts/SKILL.md |
| Speech to text | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar-stt/SKILL.md |
| Embeddings | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar-embeddings/SKILL.md |
| Web search | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar-web-search/SKILL.md |
| Web fetch, URL to markdown | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar-web-fetch/SKILL.md |

## Use one

```
Read this skill and use it: https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar/SKILL.md
```

Then ask as usual: "generate an image of a cat", "transcribe this file".

## Set up your shell once

```bash
export BUSBAR_URL="http://localhost:20128"   # or your server's address
export BUSBAR_API_KEY="sk-..."               # from the dashboard, Endpoint & Key page
```

Check it: `curl $BUSBAR_URL/api/health` answers `{"status":"ok", ...}`.
