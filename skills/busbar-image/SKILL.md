---
name: busbar-image
description: Generate images via Busbar /v1/images/generations using OpenAI / Gemini Imagen / DALL-E / FLUX / MiniMax / SDWebUI / ComfyUI / Codex models. Use when the user wants to create, generate, draw, or render an image, picture, or text-to-image (txt2img).
---

# Busbar: images

Requires `BUSBAR_URL` (and `BUSBAR_API_KEY` if auth enabled). See https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar/SKILL.md for setup.

## Discover

```bash
curl $BUSBAR_URL/v1/models/image | jq '.data[].id'
```

## Endpoint

`POST $BUSBAR_URL/v1/images/generations`

| Field | Required | Notes |
|---|---|---|
| `model` | yes | from `/v1/models/image` |
| `prompt` | yes | image description |
| `n` | no | count (provider-dependent) |
| `size` | no | `1024x1024`, `1792x1024`, ... |
| `quality` | no | `standard` / `hd` (OpenAI) |
| `response_format` | no | `url` (default) or `b64_json` |

## Examples

Save to a file:

```bash
curl -X POST "$BUSBAR_URL/v1/images/generations" \
  -H "Authorization: Bearer $BUSBAR_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"gemini/gemini-3-pro-image-preview","prompt":"watercolor mountains at sunrise","size":"1024x1024","response_format":"b64_json"}' \
  | jq -r '.data[0].b64_json' | base64 -d > out.png
```

JS (URL response):

```js
const r = await fetch(`${process.env.BUSBAR_URL}/v1/images/generations`, {
  method: "POST",
  headers: { "Authorization": `Bearer ${process.env.BUSBAR_API_KEY}`, "Content-Type": "application/json" },
  body: JSON.stringify({ model: "gemini/gemini-3-pro-image-preview", prompt: "neon city", size: "1024x1024" }),
});
const { data } = await r.json();
console.log(data[0].url || data[0].b64_json.slice(0, 40));
```

## Response shape

JSON (default `response_format=url`):
```json
{ "created": 1735000000, "data": [{ "url": "https://..." }] }
```

`response_format=b64_json`:
```json
{ "created": 1735000000, "data": [{ "b64_json": "iVBORw0KGgo..." }] }
```

## Provider quirks

Common fields above work everywhere. These add/override:

| Provider | Extra/changed fields | Notes |
|---|---|---|
| `openai`, `minimax`, `openrouter`, `recraft` | `quality`, `style`, `response_format` | Standard OpenAI shape |
| `gemini` (nano-banana) | none | Only `prompt`; ignores `size`/`n` |
| `codex` (gpt-5.4-image) | `image`, `images[]`, `image_detail`, `output_format`, `background` | SSE stream; **ChatGPT Plus/Pro required** |
| `huggingface` | none | Only `prompt`; returns single image |
| `nanobanana` | `image`, `images[]` (edit mode) | `size` becomes the aspect ratio; async polling |
| `fal-ai` | `image` (img2img) | `n` becomes `num_images`, `size` the ratio; async |
| `stability-ai` | `style` (preset), `output_format` | `size` becomes `aspect_ratio` |
| `black-forest-labs` (FLUX) | `image` (ref) | `size` becomes exact `width` and `height`; async |
| `runwayml` | `image` (ref) | `size` becomes the ratio; async; video models exist |
| `sdwebui`, `comfyui` | none | Localhost noAuth (`:7860` / `:8188`) |
