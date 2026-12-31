---
name: busbar-stt
description: Speech-to-text via Busbar /v1/audio/transcriptions using OpenAI Whisper / Groq / Gemini / Deepgram / AssemblyAI / NVIDIA / HuggingFace models. Use when the user wants to transcribe audio, convert speech to text, or get subtitles from audio files.
---

# Busbar: speech to text

Requires `BUSBAR_URL` (and `BUSBAR_API_KEY` if auth enabled). See https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar/SKILL.md for setup.

## Discover

```bash
curl $BUSBAR_URL/v1/models/stt | jq '.data[].id'
```

`model` = STT model ID (e.g. `openai/whisper-1`, `groq/whisper-large-v3`, `deepgram/nova-3`, `gemini/gemini-2.5-flash`).

## Endpoint

`POST $BUSBAR_URL/v1/audio/transcriptions` (OpenAI Whisper compatible, `multipart/form-data`)

| Field | Required | Notes |
|---|---|---|
| `model` | yes | from `/v1/models/stt` |
| `file` | yes | audio file (mp3, wav, m4a, webm, ogg, flac) |
| `language` | no | ISO-639-1 (e.g. `en`, `vi`) |
| `prompt` | no | hint text to guide transcription |
| `response_format` | no | `json` (default) / `text` / `verbose_json` / `srt` / `vtt` |
| `temperature` | no | 0 to 1 |

## Examples

```bash
curl -X POST "$BUSBAR_URL/v1/audio/transcriptions" \
  -H "Authorization: Bearer $BUSBAR_API_KEY" \
  -F "model=openai/whisper-1" \
  -F "file=@audio.mp3" \
  -F "language=vi"
```

JS (Node):

```js
import { readFile } from "node:fs/promises";
const form = new FormData();
form.append("model", "groq/whisper-large-v3-turbo");
form.append("file", new Blob([await readFile("audio.mp3")]), "audio.mp3");
const r = await fetch(`${process.env.BUSBAR_URL}/v1/audio/transcriptions`, {
  method: "POST",
  headers: { "Authorization": `Bearer ${process.env.BUSBAR_API_KEY}` },
  body: form,
});
const { text } = await r.json();
console.log(text);
```

## Response shape

Default (`response_format=json`):
```json
{ "text": "Xin chào, đây là bản ghi âm." }
```

`verbose_json` adds `language`, `duration`, `segments[]` with timestamps.
`srt` / `vtt` return subtitle text.

## Provider quirks

| Provider | `model` format | Notes |
|---|---|---|
| `openai` | `whisper-1`, `gpt-4o-transcribe`, `gpt-4o-mini-transcribe` | Native OpenAI shape |
| `groq` | `whisper-large-v3`, `whisper-large-v3-turbo`, `distil-whisper-large-v3-en` | Fastest; OpenAI shape |
| `gemini` | `gemini-2.5-flash`, `gemini-2.5-pro`, `gemini-2.5-flash-lite` | Server converts to `generateContent` with audio inline |
| `deepgram` | `nova-3`, `nova-2`, `whisper-large` | Token auth; server adapts response |
| `assemblyai` | `universal-3-pro`, `universal-2` | Async upload+poll handled server-side |
| `nvidia` | `nvidia/parakeet-ctc-1.1b-asr` | NIM endpoint |
| `huggingface` | `openai/whisper-large-v3`, `openai/whisper-small` | HF Inference API |
| `elevenlabs` | `scribe_v1`, `scribe_v2` | Whisper-compatible shape; `xi-api-key` auth, not Bearer. Extra params: `timestamps_granularity` (`word`/`character`/`none`), `tag_audio_events`, and speaker labelling via **either** `diarize=true` **or** `num_speakers` (1 to 32), sending both makes the request invalid, so `diarize` wins and `num_speakers` is dropped. Blank `language` is omitted upstream for auto-detect. `srt`/`vtt` and `verbose_json` segments are served from Scribe's own `additional_formats` render, so `segments[]` is omitted when the upstream render is unavailable rather than synthesized. Does not accept `temperature` or `prompt`, those are not forwarded. |

## Live transcription (WebSocket)

`GET /v1/audio/transcriptions/stream?model=<provider>/<model>` transcribes audio as you send it. Messages are the provider's own, so partials, diarization, translation and endpointing work as its documentation says. Authenticate with `Authorization: Bearer <Busbar key>`, or `?key=<Busbar key>` in a browser. Never send a provider key.

Providers and models: `soniox/stt-rt-v6`, `smallest/pulse`, `sarvam/saaras:v4` (also `saaras:v3-realtime`, `saaras:v3`, `saarika:v2.5`, `dictate-v1`), `elevenlabs/scribe_v2_realtime`, `deepgram/nova-3` (not tested). The provider's query parameters (language, encoding, sample rate and so on) go in the same address.

```js
const ws = new WebSocket('ws://localhost:20128/v1/audio/transcriptions/stream?model=soniox/stt-rt-v6&key=YOUR_KEY')
ws.onopen = () => {
  ws.send(JSON.stringify({ audio_format: 'auto' }))
  // Then send audio as binary messages, and an empty text message at the end.
}
ws.onmessage = (event) => console.log(JSON.parse(event.data))
```
