---
name: busbar-tts
description: Text-to-speech via Busbar /v1/audio/speech using OpenAI / ElevenLabs / Deepgram / Edge TTS / Google TTS / Hyperbolic / Inworld voices. Use when the user wants to convert text to speech, generate audio, voiceover, narrate, or read text aloud.
---

# Busbar: text to speech

Requires `BUSBAR_URL` (and `BUSBAR_API_KEY` if auth enabled). See https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar/SKILL.md for setup.

## Discover

```bash
# 1) List providers with a voice API
curl $BUSBAR_URL/v1/models/tts | jq '.data[].id'
# 2) List voices (elevenlabs, edge-tts, deepgram, inworld, local-device). Optional ?lang=vi
curl "$BUSBAR_URL/v1/audio/voices?provider=edge-tts&lang=vi" | jq '.data[].model'
```

`model` in `/v1/audio/speech` is `provider/voice` (e.g. `edge-tts/vi-VN-HoaiMyNeural`, `el/<voice_id>`, or `openai/tts-1` model+default voice).

## Endpoint

`POST $BUSBAR_URL/v1/audio/speech`

| Field | Required | Notes |
|---|---|---|
| `model` | yes | provider and voice, see the table below |
| `input` | yes | text to speak |

Query `?response_format=mp3` (default, raw bytes) or `?response_format=json` (`{audio: base64, format}`).

## Examples

Save MP3:

```bash
curl -X POST "$BUSBAR_URL/v1/audio/speech" \
  -H "Authorization: Bearer $BUSBAR_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"openai/tts-1","input":"Hello world"}' \
  --output speech.mp3
```

JS (save file):

```js
import { writeFile } from "node:fs/promises";
const r = await fetch(`${process.env.BUSBAR_URL}/v1/audio/speech`, {
  method: "POST",
  headers: { "Authorization": `Bearer ${process.env.BUSBAR_API_KEY}`, "Content-Type": "application/json" },
  body: JSON.stringify({ model: "el/eleven_multilingual_v2", input: "Xin chào" }),
});
await writeFile("speech.mp3", Buffer.from(await r.arrayBuffer()));
```

## Response shape

By default, raw audio bytes (Content-Type `audio/mp3`).

`?response_format=json`:
```json
{ "audio": "SUQzBAAAA...", "format": "mp3" }
```

## Provider quirks (model format)

| Provider | `model` format | Notes |
|---|---|---|
| `openai` | `tts-1/alloy` (model/voice) or just voice | Default model `gpt-4o-mini-tts` |
| `elevenlabs` | `<model_id>/<voice_id>` or `<voice_id>` | Default model `eleven_flash_v2_5`; list voices in Dashboard |
| `openrouter` | `openai/gpt-4o-mini-tts/alloy` | Streamed via chat-completions audio modality |
| `edge-tts` | voice id e.g. `vi-VN-HoaiMyNeural` | **noAuth**; default `vi-VN-HoaiMyNeural` |
| `google-tts` | language code e.g. `en`, `vi` | **noAuth** |
| `local-device` | OS voice name (`say -v ?` / SAPI) | **noAuth**; needs `ffmpeg` |
| `deepgram` | `aura-asteria-en` etc | Token auth |
| `nvidia`, `inworld`, `cartesia`, `playht` | `model/voice` | Provider-specific auth header |
| `coqui`, `tortoise` | speaker / voice id | Localhost noAuth |
| `hyperbolic` | model id | Body = `{text}` only |

## Live speech (WebSocket)

`GET /v1/audio/speech/stream?model=<provider>/<model>` speaks text as you send it. Messages are the provider's own, so its documentation applies. Authenticate with `Authorization: Bearer <Busbar key>`, or `?key=<Busbar key>` in a browser. Never send a provider key.

Providers: `soniox`, `smallest`, `sarvam`, `elevenlabs` (add `&voice=<voice id>`; `eleven_v3` and `eleven_v4` models name voices in the messages instead; `&multi=true` allows several contexts on one socket).

```js
const ws = new WebSocket('ws://localhost:20128/v1/audio/speech/stream?model=soniox/tts-rt-v2&key=YOUR_KEY')
ws.onopen = () => {
  ws.send(JSON.stringify({ stream_id: 's1', language: 'en', voice: 'Adrian', audio_format: 'pcm_s16le', sample_rate: 24000 }))
  ws.send(JSON.stringify({ stream_id: 's1', text: 'Hello!', text_end: true }))
}
ws.onmessage = (event) => console.log(event.data) // JSON with base64 audio
```

A `model` in any message is replaced with the one in the address. Errors before the stream opens are normal HTTP errors. A live stream does not go through an outbound proxy.
