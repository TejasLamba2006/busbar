---
name: busbar-web-search
description: Web and X search via Busbar /v1/search using Tavily / Exa / Brave / Serper / SearXNG / Google PSE / Linkup / SearchAPI / You.com / Perplexity / Xquik. Use when the user wants to search the web, find articles, or search public X posts.
---

# Busbar: web search

Requires `BUSBAR_URL` (and `BUSBAR_API_KEY` if auth enabled). See https://raw.githubusercontent.com/TejasLamba2006/busbar/refs/heads/rust-rewrite/skills/busbar/SKILL.md for setup.

## Discover

```bash
curl $BUSBAR_URL/v1/models/web | jq '.data[] | select(.kind=="webSearch") | .id'
```

IDs end in `/search` (e.g. `tavily/search`). Combos (`owned_by:"combo"`) chain providers with auto-fallback.

## Endpoint

`POST $BUSBAR_URL/v1/search`

| Field | Required | Notes |
|---|---|---|
| `model` (or `provider`) | yes | from `/v1/models/web` (e.g. `tavily` or `brave`) |
| `query` | yes | search query |
| `max_results` | no | default 5 |
| `search_type` | no | `web` (default) / `news` / `x` for Xquik |
| `country`, `language`, `time_range`, `domain_filter` | no | provider-dependent |

## Examples

```bash
curl -X POST $BUSBAR_URL/v1/search \
  -H "Authorization: Bearer $BUSBAR_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"tavily","query":"Busbar open source","max_results":5}'
```

JS:

```js
const r = await fetch(`${process.env.BUSBAR_URL}/v1/search`, {
  method: "POST",
  headers: { "Authorization": `Bearer ${process.env.BUSBAR_API_KEY}`, "Content-Type": "application/json" },
  body: JSON.stringify({ model: "search-combo", query: "latest LLM benchmarks", max_results: 10 }),
});
console.log(await r.json());
```

X search with Xquik:

```bash
curl -X POST $BUSBAR_URL/v1/search \
  -H "Authorization: Bearer $BUSBAR_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"model":"xquik","query":"from:github release","max_results":10,"provider_options":{"queryType":"Latest"}}'
```

Add the Xquik API key in Busbar's provider settings. Xquik charges 1 credit per returned post. Continue a search by passing `pagination.next_cursor` as `provider_options.cursor`.

Xquik responses include provider pagination and credit usage:

```json
{
  "pagination": { "has_more": true, "next_cursor": "cursor-2" },
  "usage": { "queries_used": 1, "search_cost_usd": null, "provider_credits_used": 10 }
}
```

## Response shape

```json
{
  "provider": "tavily",
  "query": "Busbar open source",
  "results": [
    {
      "title": "...", "url": "https://...", "display_url": "github.com/...",
      "snippet": "...", "position": 1, "score": 0.92,
      "published_at": null, "favicon_url": null, "content": null,
      "metadata": { "author": null, "language": null, "source_type": null, "image_url": null },
      "citation": { "provider": "tavily", "retrieved_at": "2026-...", "rank": 1 }
    }
  ],
  "answer": null,
  "usage": { "queries_used": 1, "search_cost_usd": 0.008 },
  "metrics": { "response_time_ms": 850, "upstream_latency_ms": 700, "total_results_available": 12 },
  "errors": []
}
```

## Provider quirks

All accept `query` + `max_results`. Optional fields vary:

| Provider | Supports | Required extras |
|---|---|---|
| `tavily` | country, domain_filter, news topic | none |
| `exa` | domain_filter (incl/excl), news category | none |
| `brave-search` | country, language | none |
| `serper` | country, language, news endpoint | none |
| `perplexity` | country, language, domain_filter | none |
| `linkup` | domain_filter, time_range | `depth: fast/standard/deep` (option) |
| `google-pse` | country, language, time_range, offset | **`cx` required** (providerOptions) |
| `searchapi` | country, language, pagination | none |
| `youcom` | country, language, time_range, domain_filter, full_page | none |
| `searxng` | language, time_range | Self-hosted, **noAuth** |
| `jina-reader` | country, language, domain_filter (include only), news | needs a Jina key; each search spends Jina tokens |
| `xquik` | X/Twitter search operators, language, cursor pagination | `queryType: Latest/Top`, `cursor` (options) |

Provider IS the model, `"provider":"tavily" ≡ "model":"tavily"`.
