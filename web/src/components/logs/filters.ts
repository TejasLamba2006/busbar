import type { ActivityEvent, Payload, ProxyEntry } from './types'

/**
 * A non-stream reply is stored as the upstream's whole JSON body in `content`; this gives the
 * message inside it (OpenAI `choices`, Anthropic `content`), else the payload as stored.
 */
export function replyOf(response: Payload): Payload {
  if (typeof response.content !== 'string' || !response.content.startsWith('{')) return response
  try {
    const body = JSON.parse(response.content) as { choices?: { message?: Payload & { reasoning_content?: string } }[] } & Payload
    const message = body.choices?.[0]?.message
    if (message) return { content: message.content, thinking: message.reasoning_content, tool_calls: message.tool_calls }
    return Array.isArray(body.content) ? { content: body.content } : response
  } catch {
    return response // cut at the size limit, or a reply that only looks like JSON
  }
}

export function formatMs(ms: number | null | undefined): string {
  if (ms == null) return '-'
  return ms < 1000 ? `${Math.round(ms)}ms` : `${(ms / 1000).toFixed(ms < 10000 ? 2 : 1)}s`
}

export function relTime(ts: number, now = Date.now()): string {
  const s = Math.max(0, Math.round((now - ts) / 1000))
  if (s < 60) return `${s}s ago`
  if (s < 3600) return `${Math.floor(s / 60)}m ago`
  if (s < 86400) return `${Math.floor(s / 3600)}h ago`
  return `${Math.floor(s / 86400)}d ago`
}

export function searchActivity(events: ActivityEvent[], query: string): ActivityEvent[] {
  const needle = query.trim().toLowerCase()
  if (!needle) return events
  return events.filter((e) => `${e.summary} ${e.target ?? ''} ${e.actor}`.toLowerCase().includes(needle))
}

/** Newest-first events split into calendar days, in order. */
export function groupByDay(events: ActivityEvent[], now = Date.now()) {
  const today = new Date(now).toDateString()
  const yesterday = new Date(now - 86_400_000).toDateString()
  const groups: { key: string; label: string; items: ActivityEvent[] }[] = []
  for (const event of events) {
    const date = new Date(event.ts)
    const key = date.toDateString()
    const last = groups[groups.length - 1]
    if (last?.key === key) last.items.push(event)
    else {
      const label = key === today ? 'Today' : key === yesterday ? 'Yesterday'
        : date.toLocaleDateString(undefined, { weekday: 'short', month: 'short', day: 'numeric', year: 'numeric' })
      groups.push({ key, label, items: [event] })
    }
  }
  return groups
}

export interface ProxyFilter {
  via: string
  status: 'all' | 'ok' | 'failed'
  proxy: string | null
  search: string
}

export function filterProxy(entries: ProxyEntry[], { via, status, proxy, search }: ProxyFilter): ProxyEntry[] {
  const needle = search.trim().toLowerCase()
  return entries.filter(
    (e) =>
      (via === 'all' || e.via === via) &&
      (status === 'all' || e.ok === (status === 'ok')) &&
      (!proxy || e.proxy === proxy) &&
      (!needle || `${e.proxy} ${e.host} ${e.error ?? ''}`.toLowerCase().includes(needle))
  )
}

export function proxySummary(entries: ProxyEntry[]) {
  const latency = entries.map((e) => e.latencyMs).sort((a, b) => a - b)
  const at = (p: number) => latency[Math.min(latency.length - 1, Math.floor(p * latency.length))] ?? 0
  const proxies = new Map<string, number>()
  for (const e of entries) proxies.set(e.proxy, (proxies.get(e.proxy) ?? 0) + 1)
  return {
    total: entries.length,
    rate: entries.length ? Math.round((entries.filter((e) => e.ok).length / entries.length) * 100) : 0,
    p50: at(0.5),
    p95: at(0.95),
    proxies: [...proxies].sort((a, b) => b[1] - a[1]),
  }
}

const TOKEN = /("(?:\\.|[^"\\])*")(\s*:)?|-?\b\d+(?:\.\d+)?(?:[eE][+-]?\d+)?\b|\b(?:true|false|null)\b/g
const escapeHtml = (text: string) => text.replace(/&/g, '&amp;').replace(/</g, '&lt;')

/** JSON text as HTML with coloured tokens. Every byte of the input is escaped: payloads are untrusted. */
export function highlightJson(text: string): string {
  let out = ''
  let last = 0
  for (const match of text.matchAll(TOKEN)) {
    const [whole, quoted, colon] = match
    const cls = quoted ? (colon ? 'text-sky-500' : 'text-green-600 dark:text-green-400')
      : /^[tfn]/.test(whole) ? 'text-purple-500' : 'text-amber-600 dark:text-amber-400'
    out += `${escapeHtml(text.slice(last, match.index))}<span class="${cls}">${escapeHtml(quoted ?? whole)}</span>${colon ?? ''}`
    last = match.index + whole.length
  }
  return out + escapeHtml(text.slice(last))
}

/** The Requests and Timeline filters; the same names in the page URL and in the API. */
export interface LogFilters {
  q: string
  provider: string
  status: string
  /** A caller key id, or `none` for requests made without a key. */
  apiKey: string
  minMs: number
  sort: '' | 'slowest'
}

export const MIN_DURATIONS = [1000, 5000, 10_000, 30_000, 60_000]

export function readFilters(search: string): LogFilters {
  const params = new URLSearchParams(search)
  const get = (name: string) => params.get(name) ?? ''
  return {
    q: get('q'),
    provider: get('provider'),
    status: get('status'),
    apiKey: get('apiKey'),
    minMs: Math.max(0, Math.floor(Number(get('minMs')) || 0)),
    sort: get('sort') === 'slowest' ? 'slowest' : '',
  }
}

/** `?name=value&...` of the filters that are set, else ''. */
export function filterQuery(filters: Partial<LogFilters>): string {
  const params = new URLSearchParams()
  for (const [name, value] of Object.entries(filters)) if (value) params.set(name, String(value))
  return params.size ? `?${params}` : ''
}

/** `text` cut into pieces, marking where any word of `query` occurs. */
export function highlightParts(text: string, query: string): { text: string; hit: boolean }[] {
  const words = query.split(/\s+/).filter(Boolean)
  if (!words.length) return [{ text, hit: false }]
  const pattern = words.map((w) => w.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|')
  // A capturing split puts the matches at the odd places.
  return text
    .split(new RegExp(`(${pattern})`, 'gi'))
    .map((part, i) => ({ text: part, hit: i % 2 === 1 }))
    .filter((part) => part.text)
}

/** How a duration stands out in the list. */
export function slowness(ms: number): 'danger' | 'warning' | null {
  return ms >= 30_000 ? 'danger' : ms >= 10_000 ? 'warning' : null
}
