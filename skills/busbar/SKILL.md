---
name: busbar
description: Entry point for Busbar, a self-hosted AI gateway with OpenAI-compatible REST for chat, images, video, speech, embeddings, web search and web fetch. Use when the user mentions Busbar, BUSBAR_URL, or wants AI without writing provider boilerplate. This skill covers setup + indexes capability skills; fetch the relevant capability SKILL.md from the URLs below when needed.
---

# Busbar

A self-hosted AI gateway with an OpenAI-compatible API: one address and one key in front of your LLM providers, with fallback between accounts.

## Setup

```bash
export BUSBAR_URL="http://localhost:20128"      # or VPS / tunnel URL
export BUSBAR_API_KEY="sk-..."                      # from the dashboard, Endpoint & Key page (only if keys are required)
```

All requests: `${BUSBAR_URL}/v1/...` with header `Authorization: Bearer ${BUSBAR_API_KEY}` (omit if auth disabled).

Verify: `curl $BUSBAR_URL/api/health` answers `{"status":"ok", ...}`

## Discover models

```bash
curl $BUSBAR_URL/v1/models                  # chat/LLM (default)
curl $BUSBAR_URL/v1/models/image            # image-gen
curl $BUSBAR_URL/v1/models/tts              # text-to-speech
curl $BUSBAR_URL/v1/models/embedding        # embeddings
curl $BUSBAR_URL/v1/models/web              # web search + fetch (entries have `kind` field)
curl $BUSBAR_URL/v1/models/stt              # speech-to-text
curl $BUSBAR_URL/v1/models/video            # video
curl $BUSBAR_URL/v1/models/image-to-text    # vision
```

Use `data[].id` as `model` field in requests. Combos appear with `owned_by:"combo"`.

Response shape:
```json
{ "object": "list", "data": [
  { "id": "openai/gpt-5", "object": "model", "owned_by": "openai", "created": 1735000000 },
  { "id": "tavily/search", "object": "model", "kind": "webSearch", "owned_by": "tavily", "created": 1735000000 }
]}
```

## Capability skills

When the user needs a specific capability, fetch that skill's `SKILL.md` from its raw URL:

| Capability | Raw URL |
|---|---|
| Chat / code-gen | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar-chat/SKILL.md |
| Image generation | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar-image/SKILL.md |
| Video generation | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar-video/SKILL.md |
| Text-to-speech | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar-tts/SKILL.md |
| Speech-to-text | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar-stt/SKILL.md |
| Embeddings | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar-embeddings/SKILL.md |
| Web search | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar-web-search/SKILL.md |
| Web fetch (URL to markdown) | https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar-web-fetch/SKILL.md |

## Errors

- 401: set or refresh `BUSBAR_API_KEY` (dashboard, Endpoint & Key page)
- 400 `Invalid model format`: check `model` exists in `/v1/models/<kind>`
- 503 `All accounts unavailable`: wait `retry-after` or add another provider account
