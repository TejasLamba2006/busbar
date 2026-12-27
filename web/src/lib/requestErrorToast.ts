/** Toasts for failed upstream requests (Busbar `requestErrorToast.js`). */

export interface RequestErrorEvent {
  id: string
  provider?: string
  model?: string
  status?: number | null
  message?: string
}

export function formatRequestErrorToast(event: RequestErrorEvent): { title: string; message: string } {
  const target = [event.provider, event.model].filter(Boolean).join('/')
  const head = event.status ? String(event.status) : 'Request failed'
  return {
    title: target ? `${head} · ${target}` : head,
    message: event.message || 'No error body returned by the provider',
  }
}

/** One poller of `/api/usage/errors`; each call reports every failure once. */
export function requestErrorPoller(
  onEvent: (event: RequestErrorEvent) => void,
  fetchImpl: typeof fetch = fetch,
): () => Promise<void> {
  let since = Date.now() - 2000
  let seen = new Set<string>()
  return async () => {
    const res = await fetchImpl(`/api/usage/errors?since=${since}`, { cache: 'no-store' })
    if (!res.ok) return
    const { events = [], now } = (await res.json()) as { events?: RequestErrorEvent[]; now?: number }
    for (const event of events) {
      if (seen.has(event.id)) continue
      seen.add(event.id)
      onEvent(event)
    }
    if (typeof now === 'number') since = Math.max(0, now - 1000)
    if (seen.size > 200) seen = new Set([...seen].slice(-100))
  }
}
